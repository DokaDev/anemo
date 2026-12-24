use std::cell::RefCell;
use std::os::unix::fs::MetadataExt as _;
use std::process::{Command as Process, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};

use anemo_core::curve::Preset;
use anemo_core::smc::fake::FakeSmc;
use anemo_core::smc::{Key, KeyInfo};

use super::remote::client;
use super::*;
use crate::config::{Curves, FanCurve};
use crate::settings::Rpm;
use crate::tests::Folder;

/// A folder that stands for the whole Mac, and goes when this is dropped.
struct Scratch(Folder);

impl Scratch {
    fn new() -> Scratch {
        let top = Folder::new();
        fs::create_dir_all(top.join("Support")).unwrap();
        Scratch(top)
    }

    /// With curves for these fans, all to be followed.
    fn following(fans: &[u8]) -> Scratch {
        let s = Scratch::new();
        s.write(fans, true);
        s
    }

    /// As a Mac on which only 0.4 ran: there are no settings yet, and they are made from these curves.
    fn write(&self, fans: &[u8], follow: bool) {
        let fan = FanCurve { follow, ..FanCurve::default() };
        let curves = Curves { fans: fans.iter().map(|i| (*i, fan.clone())).collect() };
        setup(&self.0).curves.write(&curves).unwrap();
        let _ = fs::remove_file(setup(&self.0).settings.path());
    }

    /// The settings as they are written.
    fn written(&self) -> Settings {
        setup(&self.0).settings.read().unwrap().unwrap()
    }

    fn run_dir(&self, file: &str) -> PathBuf {
        self.0.join("run").join(file)
    }

    fn acquire(&self) -> Result<Lease, Refused> {
        let setup = setup(&self.0);
        Lease::acquire(&setup.lease_dir, setup.owner, setup.boot)
    }

    /// Runs the daemon until `done` holds of its log so far, then tells it to end. The exit
    /// status, and what it logged. Panics when that takes too long.
    fn run<S: SmcIo + Send + 'static>(
        &self,
        open: impl Fn() -> Result<S, SmcError>,
        done: impl FnMut(&str) -> bool,
    ) -> (u8, String) {
        self.run_as(setup(&self.0), false, open, done)
    }

    /// The same as set up, and with `skips`, on a clock that skips to whatever is waited for next.
    fn run_as<S: SmcIo + Send + 'static>(
        &self,
        setup: Setup,
        skips: bool,
        open: impl Fn() -> Result<S, SmcError>,
        mut done: impl FnMut(&str) -> bool,
    ) -> (u8, String) {
        let said = RefCell::new(String::new());
        let mut log = Log::new(|line| {
            let mut said = said.borrow_mut();
            said.push_str(line);
            said.push('\n');
        });
        let stop = async {
            let until = Instant::now() + NEVER;
            while !done(&said.borrow()) {
                assert!(Instant::now() < until, "it never came: {}", said.borrow());
                tokio::time::sleep(if skips { Duration::from_millis(500) } else { Duration::from_millis(5) }).await;
            }
            "SIGTERM"
        };
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().start_paused(skips).build().unwrap();
        let status = runtime.block_on(run(&setup, open, &mut log, stop));
        drop(log);
        (status, said.into_inner())
    }

    /// Runs the daemon for as long as `script` goes on, which asks things of it. The exit status, and
    /// what it logged.
    fn scripted<S: SmcIo + Send + 'static>(
        &self,
        setup: Setup,
        skips: bool,
        open: impl Fn() -> Result<S, SmcError>,
        script: impl AsyncFnOnce(&Remote),
    ) -> (u8, String) {
        let remote = Remote { dir: setup.lease_dir.clone(), owner: setup.owner, said: RefCell::default() };
        let mut log = Log::new(|line| {
            let mut said = remote.said.borrow_mut();
            said.push_str(line);
            said.push('\n');
        });
        let stop = async {
            script(&remote).await;
            "SIGTERM"
        };
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().start_paused(skips).build().unwrap();
        let status = runtime.block_on(run(&setup, open, &mut log, stop));
        drop(log);
        (status, remote.said.into_inner())
    }
}

/// What asks the daemon of a script for things over its socket, and sees its log.
struct Remote {
    dir: PathBuf,
    owner: u32,
    said: RefCell<String>,
}

impl Remote {
    fn said(&self, words: &str) -> usize {
        self.said.borrow().matches(words).count()
    }

    async fn until(&self, what: &str, mut done: impl FnMut() -> bool) {
        let until = Instant::now() + NEVER;
        while !done() {
            assert!(Instant::now() < until, "never: {what}: {}", self.said.borrow());
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    async fn says(&self, words: &str, times: usize) {
        self.until(words, || self.said(words) >= times).await;
    }

    /// Asks, without waiting for the answer.
    fn send(&self, request: wire::Request) -> std_mpsc::Receiver<wire::Answer> {
        let (answer, answers) = std_mpsc::channel();
        let (dir, owner) = (self.dir.clone(), self.owner);
        thread::spawn(move || {
            let until = Instant::now() + NEVER;
            let answered = loop {
                match client::request(&dir, owner, request.clone(), NEVER) {
                    // It may only just start. And each request here is a window of its own, whose place
                    // is taken a while longer: none was free, and nothing was done.
                    Err(client::Apart::NoDaemon | client::Apart::TooMany) if Instant::now() < until => {
                        thread::sleep(Duration::from_millis(5));
                    }
                    answered => break answered,
                }
            };
            let _ = answer.send(answered.expect("an answer"));
        });
        answers
    }

    async fn asks(&self, request: wire::Request) -> wire::Answer {
        let answers = self.send(request);
        let mut got = None;
        self.until("an answer", || {
            got = answers.try_recv().ok();
            got.is_some()
        })
        .await;
        got.unwrap()
    }
}

fn set(fan: u8, setting: Setting) -> wire::Request {
    wire::Request::Set { fan, setting, edit: None }
}

fn fixed(rpm: f64) -> Setting {
    Setting::Fixed(Rpm::new(rpm).unwrap())
}

const SENSORS: [&str; 7] = ["Tp0a", "Tp0b", "Tp0c", "Te05", "Te0H", "Tg0U", "Tg0V"];

fn all_read(smc: &FakeSmc, celsius: f32) {
    SENSORS.iter().for_each(|key| smc.set_flt(key, celsius));
}

fn setup(top: &Path) -> Setup {
    let owner = fs::metadata(top).unwrap().uid();
    Setup {
        lease_dir: top.join("run"),
        owner,
        boot: Some("boot".into()),
        settings: SettingsFile::below(top, owner),
        curves: Place::below(top, owner),
        lock_every: Duration::from_millis(20),
        retry_first: Duration::from_millis(20),
        soon: Duration::from_millis(20),
        interval: Duration::from_millis(20),
        user: Arc::new(|| None),
        user_every: windows::USER_EVERY,
        pulse: Arc::default(),
    }
}

fn modes(smc: &FakeSmc) -> [Option<u8>; 3] {
    ["F0Md", "F1Md", "Ftst"].map(|key| smc.u8_of(key))
}

const BACK: [Option<u8>; 3] = [Some(0); 3];
const BOTH: [Option<u8>; 3] = [Some(1), Some(1), Some(0)];

/// The fans as a killed anemo leaves them, its marker too.
fn killed(s: &Scratch) -> Arc<FakeSmc> {
    s.acquire().unwrap().mark().unwrap();
    let smc = FakeSmc::m3_pro();
    for key in ["F0Md", "F1Md", "Ftst"] {
        smc.set_u8(key, 1);
    }
    Arc::new(smc)
}

#[test]
fn it_follows_the_curves_and_hands_the_fans_back_as_it_ends() {
    let s = Scratch::following(&[0, 1]);
    let smc = Arc::new(FakeSmc::m3_pro());
    let mut status = String::new();
    let (code, log) = s.run(
        || Ok(smc.clone()),
        |log| {
            status = fs::read_to_string(s.run_dir("status.toml")).unwrap_or_default();
            log.matches("following its curve").count() == 2 && status.matches("following").count() == 2
        },
    );
    assert!(smc.writes().contains(&("F0Md".into(), vec![1])) && smc.writes().contains(&("F1Md".into(), vec![1])));
    assert!(status.contains("state = \"running\"") && status.contains(&format!("pid = {}", std::process::id())));
    assert_eq!((code, modes(&smc)), (0, BACK), "{log}");
    assert!(log.contains("SIGTERM: handing the fans back") && log.contains("no fan is held"), "{log}");
    for file in ["owned", "status.toml", "starts"] {
        assert!(!s.run_dir(file).exists(), "{file} is left");
    }
}

#[test]
fn fans_an_anemo_handed_back_just_now_are_taken_once_the_system_has_them_again() {
    let s = Scratch::following(&[0, 1]);
    let smc = Arc::new(FakeSmc::m3_pro());
    smc.lock_manual(0);
    smc.reclaim_late();
    for key in ["F0Md", "F1Md"] {
        smc.set_u8(key, 0);
    }
    let (code, log) = s.run(
        || Ok(smc.clone()),
        |log| {
            if log.matches("being taken").count() == 2 {
                smc.reclaim();
            }
            log.matches("following its curve").count() == 2
        },
    );
    assert_eq!((code, modes(&smc)), (0, BACK), "{log}");
    assert!(!log.contains("refused"), "no fan is left for a minute: {log}");
}

/// A Mac whose fans the firmware holds, with only fan 0's curve to be followed: the other's is `other`.
fn one_followed(other: Preset) -> (Scratch, Arc<FakeSmc>) {
    let s = Scratch::new();
    let mut curves = Curves::default();
    curves.fan_mut(0).follow = true;
    curves.fan_mut(1).curve = other.curve();
    setup(&s.0).curves.write(&curves).unwrap();
    let smc = FakeSmc::m3_pro();
    smc.lock_manual(1);
    (s, Arc::new(smc))
}

/// Every fan with the firmware again.
const LOCKED: [Option<u8>; 3] = [Some(3), Some(3), Some(0)];
const ALONG: &str = "fan 1: following its curve, along with fan 0";

#[test]
fn with_one_curve_to_follow_the_other_fan_goes_along_on_its_own_and_back_with_it() {
    let mut targets = Vec::new();
    for other in [Preset::Quiet, Preset::Cool] {
        let (s, smc) = one_followed(other);
        let file = fs::read(setup(&s.0).curves.file()).unwrap();
        let mut status = String::new();
        let (code, log) = s.run(
            || Ok(smc.clone()),
            |log| {
                status = fs::read_to_string(s.run_dir("status.toml")).unwrap_or_default();
                let both = log.contains(ALONG) && log.contains("fan 0: following its curve\n");
                if both {
                    targets.push(smc.flt_of("F1Tg").unwrap());
                }
                both && status.contains("along with fan 0")
            },
        );
        assert_eq!((code, modes(&smc)), (0, LOCKED), "{log}");
        assert!(!log.contains("fan 1: at its minimum\n") && !s.run_dir("owned").exists(), "{log}");
        assert_eq!(fs::read(setup(&s.0).curves.file()).unwrap(), file, "nothing of it is saved");
        let status: Status = toml::from_str(&status).unwrap();
        assert_eq!(status.has(), Daemons { follows: vec![0, 1], ..Daemons::default() });
    }
    assert!(targets[0] < *targets.last().unwrap(), "each on the curve in the file: {targets:?}");
}

#[test]
fn it_steps_aside_with_a_fan_that_goes_along_and_a_killed_anemos_is_handed_back() {
    let (s, smc) = one_followed(Preset::Balanced);
    let mut anemo = None;
    let mut done = false;
    let (code, log) = s.run(
        || Ok(smc.clone()),
        |log| {
            if anemo.is_none() && log.contains(ALONG) {
                let (smc, top) = (smc.clone(), s.0.to_path_buf());
                anemo = Some(an_anemo(&s, move |held| {
                    assert_eq!(modes(&smc), LOCKED, "handed back by the time it answers");
                    let setup = setup(&top);
                    let mut lease = Lease::acquire(&setup.lease_dir, setup.owner, setup.boot).unwrap();
                    // It takes both the same way, and is killed: its mark stays.
                    lease.mark().unwrap();
                    for key in ["F0Md", "F1Md", "Ftst"] {
                        smc.set_u8(key, 1);
                    }
                    drop(lease);
                    drop(held);
                }));
            }
            done |= anemo.as_ref().is_some_and(JoinHandle::is_finished);
            done && log.matches(ALONG).count() == 2
        },
    );
    anemo.unwrap().join().unwrap();
    assert!(log.contains("a killed anemo left its mark: handing the fans back first"), "{log}");
    assert_eq!((code, modes(&smc)), (0, LOCKED), "{log}");
}

#[test]
fn a_fan_nobody_runs_is_not_said_to_be_with_the_mac_nor_the_daemons() {
    let (s, smc) = one_followed(Preset::Balanced);
    smc.set_u8("F1Md", 0);
    smc.refuse("F1Md", 0x86);
    let mut status = String::new();
    let (code, log) = s.run(
        || Ok(smc.clone()),
        |log| {
            status = fs::read_to_string(s.run_dir("status.toml")).unwrap_or_default();
            log.contains("fan 0: following") && status.contains("at its minimum")
        },
    );
    assert_eq!(code, 0, "{log}");
    assert!(log.contains("fan 1: at its minimum, while another is held: the SMC refused (SMC result 0x86)"), "{log}");
    assert_eq!(toml::from_str::<Status>(&status).unwrap().has().follows, [0]);
}

#[test]
fn only_a_curve_that_is_to_be_followed_is() {
    let s = Scratch::following(&[1]);
    let smc = Arc::new(FakeSmc::m3_pro());
    let (code, _) = s.run(|| Ok(smc.clone()), |log| log.contains("fan 1: following"));
    assert_eq!(code, 0);
    assert!(smc.writes().iter().all(|(key, _)| !key.starts_with("F0")));
}

#[test]
fn with_no_curve_to_follow_no_fan_is_touched_and_the_lease_is_free() {
    type Write = fn(&Scratch);
    let writers: [(&str, Write); 4] = [
        ("there is no ", |_| {}),
        ("is to be followed", |s| s.write(&[0, 1], false)),
        ("does not hold valid curves", |s| {
            s.write(&[0], true);
            fs::write(setup(&s.0).curves.file(), "broken [").unwrap();
        }),
        ("can be written by others", |s| {
            use std::os::unix::fs::PermissionsExt as _;
            s.write(&[0], true);
            fs::set_permissions(setup(&s.0).curves.file(), fs::Permissions::from_mode(0o666)).unwrap();
        }),
    ];
    for (why, write) in writers {
        let s = Scratch::new();
        write(&s);
        let smc = Arc::new(FakeSmc::m3_pro());
        // The lease is free for an anemo with a screen.
        let (code, log) = s.run(|| Ok(smc.clone()), |log| log.contains("stay with the Mac") && s.acquire().is_ok());
        assert_eq!(code, 0);
        assert!(log.contains(why), "{log}");
        assert!(smc.writes().is_empty());
    }
}

#[test]
fn what_a_killed_anemo_held_is_handed_back_even_with_no_curve_to_follow() {
    let s = Scratch::new();
    let smc = killed(&s);
    let (code, log) = s.run(|| Ok(smc.clone()), |log| log.contains("there is no "));
    assert_eq!((code, modes(&smc)), (0, BACK), "{log}");
    assert!(log.contains("left its mark"));
    assert!(!s.run_dir("owned").exists());
}

#[test]
fn a_stuck_fan_is_tried_on_with_no_curve_to_follow_and_then_it_idles() {
    let s = Scratch::new();
    let smc = killed(&s);
    smc.refuse("F0Md", 0x86);
    let mut allowed = false;
    let (code, log) = s.run(
        || Ok(smc.clone()),
        |log| {
            if log.contains("fan 0: did not go back") && !allowed {
                assert_eq!(smc.flt_of("F0Tg"), Some(5349.0));
                smc.allow("F0Md");
                allowed = true;
            }
            allowed && s.acquire().is_ok()
        },
    );
    assert_eq!((code, modes(&smc)), (0, BACK), "{log}");
}

#[test]
fn while_another_anemo_has_the_lease_it_waits_and_says_so_once() {
    let s = Scratch::following(&[0, 1]);
    let smc = Arc::new(FakeSmc::m3_pro());
    let mut other = Some(s.acquire().unwrap());
    let began = Instant::now();
    let (code, log) = s.run(
        || Ok(smc.clone()),
        |log| {
            if began.elapsed() > Duration::from_millis(300) && other.is_some() {
                assert!(smc.writes().is_empty());
                other = None;
            }
            log.contains("fan 0: following")
        },
    );
    assert_eq!((code, modes(&smc)), (0, BACK));
    assert_eq!(log.matches("waiting until it ends").count(), 1, "{log}");
    // And ends at once when told to while it waits.
    let _other = s.acquire().unwrap();
    let (code, _) = s.run(|| Ok(smc.clone()), |log| log.contains("waiting until it ends"));
    assert_eq!(code, 0);
}

#[test]
fn a_mac_without_fans_ends_it_well_so_it_is_not_started_again() {
    let s = Scratch::following(&[0]);
    let smc = FakeSmc::new();
    smc.set_u8("FNum", 0);
    let smc = Arc::new(smc);
    let (code, log) = s.run(|| Ok(smc.clone()), |_| false);
    assert_eq!(code, 0);
    assert!(log.contains("no fans"));
}

#[test]
fn what_cannot_start_is_tried_again_ever_later() {
    // The SMC does not open; then no temperature reads.
    let s = Scratch::following(&[0]);
    let closed = || -> Result<Arc<FakeSmc>, SmcError> { Err(SmcError::NoService) };
    let (code, log) = s.run(closed, |log| log.matches("trying again").count() == 4);
    assert_eq!(code, 0, "{log}");
    // Not so well when a killed anemo's fans are still to be handed back.
    s.acquire().unwrap().mark().unwrap();
    let (code, _) = s.run(closed, |log| log.contains("trying again"));
    assert_eq!(code, 1);
    s.acquire().unwrap().clear().unwrap();
    let blind = Arc::new(FakeSmc::m3_pro());
    for key in ["Tp0a", "Tp0b", "Tp0c", "Te05", "Te0H", "Tg0U", "Tg0V"] {
        blind.remove(key);
    }
    let (code, log) = s.run(|| Ok(blind.clone()), |log| log.contains("trying again"));
    assert_eq!(code, 0);
    assert!(log.contains("no CPU temperature reads"), "{log}");
    assert!(blind.writes().is_empty());
}

#[test]
fn when_no_temperature_reads_any_more_the_fans_go_back_to_the_mac() {
    let s = Scratch::following(&[0, 1]);
    let smc = Arc::new(FakeSmc::m3_pro());
    let mut blind = false;
    let (code, log) = s.run(
        || Ok(smc.clone()),
        |log| {
            if !blind && log.matches("following its curve").count() == 2 {
                for key in ["Tp0a", "Tp0b", "Tp0c", "Te05", "Te0H", "Tg0U", "Tg0V"] {
                    smc.set_flt(key, -3.1);
                }
                blind = true;
            }
            blind && log.matches("with the Mac: no ").count() == 2 && modes(&smc) == BACK
        },
    );
    assert_eq!(code, 0, "{log}");
    assert!(!smc.writes().contains(&("F0Tg".into(), 5349f32.to_le_bytes().to_vec())), "not to its maximum first");
}

#[test]
fn a_fan_another_app_holds_is_left_alone() {
    let s = Scratch::following(&[0, 1]);
    let smc = Arc::new(FakeSmc::m3_pro());
    smc.set_u8("F0Md", 1);
    let (code, log) = s.run(|| Ok(smc.clone()), |log| log.contains("fan 1: following"));
    assert_eq!((code, modes(&smc)), (0, [Some(1), Some(0), Some(0)]));
    assert!(log.contains("fan 0: held elsewhere, left alone"), "{log}");
    assert!(smc.writes().iter().all(|(key, _)| !key.starts_with("F0")));
}

#[test]
fn starts_that_end_badly_too_often_leave_the_fans_to_the_mac() {
    let s = Scratch::following(&[0]);
    let smc = killed(&s);
    let recent = format!("{}\n", unix_now() - 5).repeat(MAX_CRASHES);
    fs::write(s.run_dir("starts"), &recent).unwrap();
    let mut status = String::new();
    let (code, log) = s.run(
        || Ok(smc.clone()),
        |log| {
            status = fs::read_to_string(s.run_dir("status.toml")).unwrap_or_default();
            log.ends_with("idle\n")
        },
    );
    assert!(log.contains("ended badly too often") && status.contains("state = \"crashed\""), "{status}");
    assert_eq!((code, modes(&smc)), (0, BACK), "what the last one held is handed back still: {log}");
    assert!(!log.contains("following its curve"));
    // Ended by hand: it starts afresh.
    assert!(!s.run_dir("starts").exists());
    let (_, log) = s.run(|| Ok(smc.clone()), |log| log.contains("fan 0: following"));
    assert!(!log.contains("too often"));
}

#[test]
fn only_starts_lately_count_and_none_from_a_clock_since_set_back() {
    let s = Scratch::new();
    fs::create_dir(s.0.join("run")).unwrap();
    let mut log = Log::new(|line| panic!("{line}"));
    let now = 1_000_000;
    for (then, crashing) in [(now - 1, true), (now - CRASH_WINDOW, false), (now + 1, false)] {
        fs::write(s.run_dir("starts"), format!("{then}\n").repeat(MAX_CRASHES)).unwrap();
        let mut files = Files::new(&s.0.join("run"));
        assert_eq!(files.crashing(now, &mut log), crashing, "{then}");
        assert_eq!(files.crashing(now, &mut log), crashing, "counted once");
        let kept = fs::read_to_string(s.run_dir("starts")).unwrap();
        assert_eq!(kept.lines().count(), if crashing { MAX_CRASHES + 1 } else { 1 });
        files.end(false);
        assert!(s.run_dir("starts").exists(), "one that ends badly stays counted");
        files.end(true);
        assert!(!s.run_dir("starts").exists());
    }
}

/// How long anything may take that is not itself about time: only a daemon that never gets there
/// takes so long, however slow the machine.
const NEVER: Duration = Duration::from_secs(60);

/// Whether it was done in time when launchd told it to end, however slow the machine that ran it
/// was. What takes long is the 50 ms between two tries to hand a key back, which a busy Mac can
/// stretch: they are to be few enough that each may take 200 ms.
#[track_caller]
fn assert_done_in_time(smc: &FakeSmc) {
    let tries: usize = ["F0Md", "F1Md", "Ftst"].iter().map(|key| smc.refused_writes(key)).sum();
    let slow = Duration::from_millis(200) * tries as u32;
    assert!(tries > 0 && slow < Duration::from_secs(install::EXIT_TIMEOUT.into()), "{tries} tries: {slow:?}");
}

#[test]
fn told_to_end_while_every_fan_refuses_it_is_done_long_before_launchd_kills_it() {
    let s = Scratch::following(&[0, 1]);
    let smc = Arc::new(FakeSmc::m3_pro());
    let (code, log) = s.run(
        || Ok(smc.clone()),
        |log| {
            let follows = log.matches("following its curve").count() == 2;
            if follows {
                smc.refuse("F0Md", 0x86);
                smc.refuse("F1Md", 0x86);
            }
            follows
        },
    );
    assert_eq!(code, 1, "launchd starts it again, to go on");
    assert_done_in_time(&smc);
    assert!(log.contains("not every fan went back"));
    assert!(s.run_dir("owned").exists() && s.run_dir("starts").exists() && !s.run_dir("status.toml").exists());
    assert_eq!((smc.flt_of("F0Tg"), smc.flt_of("F1Tg")), (Some(5349.0), Some(5777.0)), "left fast");
}

#[test]
fn told_to_end_while_it_recovers_and_every_key_refuses_it_is_done_in_time_too() {
    let s = Scratch::following(&[0, 1]);
    let smc = killed(&s);
    for key in ["F0Md", "F1Md", "Ftst"] {
        smc.refuse(key, 0x86);
    }
    let (code, log) = s.run(|| Ok(smc.clone()), |_| true);
    assert_eq!(code, 1, "{log}");
    assert_done_in_time(&smc);
    assert!(s.run_dir("owned").exists());
}

/// An SMC that panics when its keys are read, once told to.
struct Panicking(Arc<FakeSmc>, Arc<AtomicBool>);

impl SmcIo for Panicking {
    fn key_count(&self) -> Result<u32, SmcError> {
        self.0.key_count()
    }

    fn key_at(&self, index: u32) -> Result<Key, SmcError> {
        self.0.key_at(index)
    }

    fn key_info(&self, key: Key) -> Result<KeyInfo, SmcError> {
        self.0.key_info(key)
    }

    fn read_with(&self, key: Key, info: KeyInfo) -> Result<Vec<u8>, SmcError> {
        assert!(!self.1.swap(false, Ordering::Relaxed), "told to panic");
        self.0.read_with(key, info)
    }

    fn write_with(&self, key: Key, info: KeyInfo, bytes: &[u8]) -> Result<(), SmcError> {
        self.0.write_with(key, info, bytes)
    }
}

#[test]
fn a_panic_of_the_device_thread_hands_the_fans_back_and_has_it_started_anew() {
    let s = Scratch::following(&[0, 1]);
    let (smc, panics) = (Arc::new(FakeSmc::m3_pro()), Arc::new(AtomicBool::new(false)));
    let (code, log) = s.run(
        || Ok(Panicking(smc.clone(), panics.clone())),
        |log| {
            if modes(&smc) == BOTH && log.matches("following its curve").count() == 2 {
                panics.store(true, Ordering::Relaxed);
            }
            false
        },
    );
    assert_eq!((code, modes(&smc)), (1, BACK), "{log}");
    assert!(s.run_dir("starts").exists(), "it counts as a bad end");
}

/// Set for the daemon in a process of its own: the folder it runs in.
const CHILD: &str = "ANEMO_TEST_DAEMON_IN";
/// Set to have its SMC hang once both fans follow.
const HANGS: &str = "ANEMO_TEST_DAEMON_HANGS";
/// Set to have it told to end as it opens the SMC, before anything else.
const ENDS: &str = "ANEMO_TEST_DAEMON_ENDS";

/// Not a test of itself: the daemon as it is served, on a fake SMC, for the tests that need a
/// process. It ends with 40 more than its status, so nothing else is taken for it.
#[test]
fn the_daemon_in_a_process() {
    let Some(top) = std::env::var_os(CHILD).map(PathBuf::from) else { return };
    let smc = Arc::new(FakeSmc::m3_pro());
    let reads = Arc::new(Gate::default());
    if std::env::var_os(HANGS).is_some() {
        let (top, reads) = (top.clone(), reads.clone());
        thread::spawn(move || {
            while !follows(&top) {
                thread::sleep(Duration::from_millis(5));
            }
            reads.set(true);
        });
    }
    let open = {
        let smc = smc.clone();
        // The watchdog's own connection, any after the first, does not hang.
        let opened = Arc::new(AtomicBool::new(false));
        move || {
            let again = opened.swap(true, Ordering::SeqCst);
            if !again && std::env::var_os(ENDS).is_some() {
                signal(std::process::id(), "TERM");
            }
            let gate = if again { Arc::default() } else { reads.clone() };
            Ok(Hanging { smc: smc.clone(), writes: Arc::default(), reads: gate })
        }
    };
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    let code = runtime.block_on(serve(setup(&top), open));
    assert_eq!(modes(&smc), BACK);
    std::process::exit(40 + i32::from(code));
}

/// Whether the daemon that runs in `top` has both fans follow.
fn follows(top: &Path) -> bool {
    fs::read_to_string(top.join("run/status.toml")).is_ok_and(|t| t.matches("following").count() == 2)
}

/// A process that does not outlive the test.
struct Child(std::process::Child);

impl Drop for Child {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn signal(pid: u32, name: &str) {
    let done = Process::new("/bin/kill").args([format!("-{name}"), pid.to_string()]).status();
    assert!(done.unwrap().success());
}

impl Child {
    /// The daemon in `s`, with `what` set for it.
    fn spawn(s: &Scratch, what: Option<&str>) -> Child {
        let mut process = Process::new(std::env::current_exe().unwrap());
        process.args(["--exact", "daemon::tests::the_daemon_in_a_process", "--nocapture"]).env(CHILD, s.0.as_os_str());
        process.envs(what.map(|what| (what, "1")));
        Child(process.stdout(Stdio::null()).stderr(Stdio::piped()).spawn().unwrap())
    }

    /// The daemon in `s`, both fans following.
    fn start(s: &Scratch, hangs: bool) -> Child {
        let child = Child::spawn(s, hangs.then_some(HANGS));
        let until = Instant::now() + NEVER;
        while !follows(&s.0) {
            assert!(Instant::now() < until, "it does not follow");
            thread::sleep(Duration::from_millis(5));
        }
        child
    }

    fn signal(&self, name: &str) {
        signal(self.0.id(), name);
    }

    /// Waits for its end: its exit status, and its log.
    fn end(mut self) -> (Option<i32>, String) {
        let until = Instant::now() + NEVER;
        let code = loop {
            if let Some(status) = self.0.try_wait().unwrap() {
                break status.code();
            }
            assert!(Instant::now() < until, "it does not end");
            thread::sleep(Duration::from_millis(5));
        };
        let mut log = String::new();
        io::Read::read_to_string(&mut self.0.stderr.take().unwrap(), &mut log).unwrap();
        (code, log)
    }
}

#[test]
fn every_signal_that_ends_it_hands_the_fans_back() {
    for signal in ["TERM", "INT", "HUP", "QUIT"] {
        let s = Scratch::following(&[0, 1]);
        let child = Child::start(&s, false);
        assert!(s.run_dir("owned").exists());
        child.signal(signal);
        let (code, log) = child.end();
        assert_eq!(code, Some(40), "SIG{signal}: {log}");
        assert!(log.contains(&format!("Z anemo daemon: SIG{signal}: handing the fans back")), "{log}");
        assert!(!s.run_dir("owned").exists() && !s.run_dir("status.toml").exists());
    }
}

#[test]
fn a_signal_that_comes_before_it_took_any_fan_ends_it_well_too() {
    let s = Scratch::following(&[0, 1]);
    let (code, log) = Child::spawn(&s, Some(ENDS)).end();
    assert_eq!(code, Some(40), "{log}");
    assert!(log.contains("SIGTERM: ") && !s.run_dir("owned").exists(), "{log}");
}

#[test]
fn a_daemon_that_hangs_ends_itself_for_launchd_to_start_anew() {
    let s = Scratch::following(&[0, 1]);
    let (code, log) = Child::start(&s, true).end();
    assert_eq!(code, Some(STUCK), "{log}");
    assert!(log.contains("it hung, and every fan was handed back"), "{log}");
    assert!(s.run_dir("owned").exists() && s.run_dir("starts").exists());
    assert!(!s.run_dir("hangs").exists(), "a fan was held: nothing may hold up the next");
}

#[test]
fn a_daemon_that_was_stopped_for_long_is_not_taken_for_one_that_hangs() {
    let s = Scratch::following(&[0, 1]);
    let child = Child::start(&s, false);
    child.signal("STOP");
    // Longer than the watchdog lets a hang go on: only its own looks may count.
    thread::sleep(watchdog::LOOK_EVERY * 6 + Duration::from_secs(1));
    child.signal("CONT");
    thread::sleep(Duration::from_secs(3));
    child.signal("TERM");
    let (code, log) = child.end();
    assert_eq!(code, Some(40), "{log}");
    assert!(!log.contains("it hung"), "{log}");
}

#[test]
fn the_log_says_a_line_once_in_a_row_and_when() {
    let mut lines = Vec::new();
    let mut log = Log::new(|line| lines.push(line.to_owned()));
    for line in ["a", "a", "b", "a"] {
        log.say(line);
    }
    drop(log);
    assert_eq!(lines, ["a", "b", "a"]);
    for (secs, date) in [
        (0, "1970-01-01T00:00:00Z"),
        (951_782_399, "2000-02-28T23:59:59Z"),
        (951_782_400, "2000-02-29T00:00:00Z"),
        (1_798_761_599, "2026-12-31T23:59:59Z"),
        (1_798_761_600, "2027-01-01T00:00:00Z"),
        (4_107_542_400, "2100-03-01T00:00:00Z"),
    ] {
        assert_eq!(utc(secs), date);
    }
}

/// As the daemon is set up on a Mac, but in the scratch folder.
fn as_shipped(top: &Path) -> Setup {
    let test = setup(top);
    let Setup { lease_dir, owner, settings, curves, boot, user, .. } = test;
    Setup { lease_dir, owner, settings, curves, user, ..Setup::system(boot) }
}

#[test]
fn while_a_killed_anemos_fans_may_be_held_it_tries_every_few_seconds() {
    let s = Scratch::following(&[0, 1]);
    let smc = killed(&s);
    let opens = std::cell::Cell::new(0);
    let began = std::cell::Cell::new(None);
    let open = || {
        began.set(began.get().or_else(|| Some(tokio::time::Instant::now())));
        opens.set(opens.get() + 1);
        // Failing in two ways by turns.
        match opens.get() {
            n if n > 100 => Ok(smc.clone()),
            n if n % 2 == 0 => Err(SmcError::NoService),
            _ => Err(SmcError::Open(1)),
        }
    };
    let mut took = None;
    let (code, log) = s.run_as(as_shipped(&s.0), true, open, |log| {
        if opens.get() > 100 && took.is_none() {
            took = began.get().map(|began: tokio::time::Instant| began.elapsed());
        }
        log.contains("fan 0: following")
    });
    assert_eq!((code, modes(&smc)), (0, BACK), "{log}");
    let took = took.unwrap();
    assert!(took >= SOON * 100 && took < SOON * 102, "a hundred tries in {took:?}");
    assert_eq!(log.matches("trying again").count(), 2, "each said once: {log}");
}

#[test]
fn with_no_fan_held_it_tries_ever_later() {
    let s = Scratch::following(&[0, 1]);
    let times = RefCell::new(Vec::new());
    let open = || -> Result<Arc<FakeSmc>, SmcError> {
        times.borrow_mut().push(tokio::time::Instant::now());
        Err(SmcError::NoService)
    };
    let (code, log) = s.run_as(as_shipped(&s.0), true, open, |_| times.borrow().len() == 8);
    assert_eq!(code, 0);
    let waits: Vec<u64> = times.borrow().windows(2).map(|t| (t[1] - t[0]).as_secs()).collect();
    assert_eq!(waits, [60, 120, 240, 480, 960, 1800, 1800]);
    assert!(log.contains("trying again in 60 s") && log.contains("trying again in 1800 s"));
}

#[test]
fn a_mark_is_looked_into_even_when_no_fan_is_counted() {
    let s = Scratch::following(&[0]);
    let smc = killed(&s);
    smc.set_u8("FNum", 0);
    let (code, log) = s.run(|| Ok(smc.clone()), |_| false);
    assert_eq!((code, modes(&smc)), (0, BACK), "{log}");
    assert!(!s.run_dir("owned").exists() && log.contains("no fans"));
}

#[test]
fn a_fan_that_does_not_read_as_it_starts_is_tried_again() {
    for missing in [&["F0Ac"][..], &["F0Ac", "F1Ac"], &["F0Mx"]] {
        let s = Scratch::following(&[0, 1]);
        let smc = Arc::new(FakeSmc::m3_pro());
        for key in missing {
            smc.remove(key);
        }
        let opens = std::cell::Cell::new(0);
        let open = || {
            opens.set(opens.get() + 1);
            if opens.get() == 3 {
                missing.iter().for_each(|key| smc.set_flt(key, 5000.0));
            }
            Ok(smc.clone())
        };
        let (code, log) = s.run(open, |log| log.matches("following its curve").count() == 2);
        assert_eq!((code, modes(&smc)), (0, BACK), "{log}");
        assert!(log.contains("fan 0") && log.contains("did not read"), "{log}");
    }
}

#[test]
fn a_fan_that_never_reads_does_not_keep_the_other_waiting_and_alone_is_tried_ever_later() {
    let s = Scratch::following(&[0, 1]);
    let smc = Arc::new(FakeSmc::m3_pro());
    smc.remove("F0Ac");
    let (code, log) = s.run(|| Ok(smc.clone()), |log| log.contains("fan 1: following"));
    assert_eq!(code, 0);
    assert!(log.contains("fan 0 did not read: only the others follow"), "{log}");
    s.write(&[0], true);
    let (code, log) =
        s.run_as(as_shipped(&s.0), true, || Ok(smc.clone()), |log| log.contains("trying again in 1800 s"));
    assert_eq!(code, 0);
    assert!(!log.contains("idle"), "{log}");
}

#[test]
fn a_fan_this_mac_does_not_have_is_not_waited_for() {
    let s = Scratch::following(&[7]);
    let smc = Arc::new(FakeSmc::m3_pro());
    let (code, log) = s.run(|| Ok(smc.clone()), |log| log.contains("idle") && s.acquire().is_ok());
    assert_eq!(code, 0);
    assert!(log.contains("this Mac has no fan 7"), "{log}");
}

#[test]
fn while_idle_it_hands_back_what_an_anemo_killed_meanwhile_held_and_idles_on() {
    let s = Scratch::new();
    let smc = Arc::new(FakeSmc::m3_pro());
    let mut app = None;
    let mut since = Instant::now();
    let mut killed = false;
    let (code, log) = s.run(
        || Ok(smc.clone()),
        |log| {
            if app.is_none() && !killed && log.contains("idle") {
                // An anemo with a screen starts: the lease is free. It holds both fans.
                let mut lease = s.acquire().unwrap();
                lease.mark().unwrap();
                smc.set_u8("F0Md", 1);
                smc.set_u8("F1Md", 1);
                app = Some(lease);
                since = Instant::now();
                // Curves written since are not followed: it was idle.
                s.write(&[0, 1], true);
            } else if app.is_some() && since.elapsed() > Duration::from_millis(300) {
                assert!(smc.writes().is_empty(), "a live one is left alone");
                app = None;
                killed = true;
            }
            killed && log.matches("\nidle\n").count() == 2 && s.acquire().is_ok()
        },
    );
    assert_eq!((code, modes(&smc)), (0, BACK), "{log}");
    assert!(!s.run_dir("owned").exists() && log.contains("left its mark") && !log.contains("following its"), "{log}");
}

#[test]
fn without_a_mark_the_lock_is_not_even_tried_for() {
    let s = Scratch::new();
    assert!(!left_behind(&setup(&s.0)));
    assert!(!s.0.join("run").exists());
    let mut app = s.acquire().unwrap();
    app.mark().unwrap();
    assert!(!left_behind(&setup(&s.0)), "a live anemo's");
    drop(app);
    assert!(left_behind(&setup(&s.0)));
    assert!(s.acquire().is_ok(), "and the lock is let go at once");
}

#[test]
fn told_to_end_while_a_mark_is_left_it_does_not_end_well() {
    let s = Scratch::new();
    let smc = Arc::new(FakeSmc::m3_pro());
    let setup = Setup { soon: Duration::from_secs(60), ..setup(&s.0) };
    let (code, _) = s.run_as(
        setup,
        false,
        || Ok(smc.clone()),
        |log| {
            let idles = log.contains("\nidle\n");
            if idles {
                s.acquire().unwrap().mark().unwrap();
            }
            idles
        },
    );
    assert_eq!(code, 1, "launchd starts it again, and it hands the fans back");
}

#[test]
fn an_anemo_killed_during_a_long_wait_is_not_left_until_it_is_over() {
    let s = Scratch::following(&[0, 1]);
    let smc = Arc::new(FakeSmc::m3_pro());
    let opens = std::cell::Cell::new(0);
    let left = std::cell::Cell::new(None);
    let open = || {
        opens.set(opens.get() + 1);
        if opens.get() <= 6 { Err(SmcError::NoService) } else { Ok(smc.clone()) }
    };
    let mut took = None;
    let (code, log) = s.run_as(as_shipped(&s.0), true, open, |log| {
        if log.contains("trying again in 1800 s") && left.get().is_none() {
            s.acquire().unwrap().mark().unwrap();
            smc.set_u8("F0Md", 1);
            left.set(Some(tokio::time::Instant::now()));
        }
        if opens.get() > 6 && took.is_none() {
            took = left.get().map(|left: tokio::time::Instant| left.elapsed());
        }
        log.contains("fan 0: following")
    });
    assert_eq!((code, modes(&smc)), (0, BACK), "{log}");
    assert!(took.is_some_and(|took| took <= SOON * 2), "{took:?}");
}

#[test]
fn a_fan_that_did_not_read_while_another_was_stuck_is_not_forgotten() {
    let s = Scratch::following(&[0, 1]);
    let smc = killed(&s);
    smc.refuse("F0Md", 0x86);
    smc.remove("F1Ac");
    let mut freed = false;
    let mut there = None;
    let (code, log) = s.run_as(
        as_shipped(&s.0),
        true,
        || Ok(smc.clone()),
        |log| {
            if !freed && log.contains("fan 0: did not go back") {
                smc.allow("F0Md");
                smc.set_flt("F1Ac", 1500.0);
                freed = true;
            }
            // Gone through anew: both are there, and wait their minute.
            if freed && log.contains("fan 1: with the Mac") {
                let there = *there.get_or_insert_with(Instant::now);
                // Long enough to have been asked for and taken.
                return there.elapsed() > Duration::from_millis(2500);
            }
            false
        },
    );
    assert_eq!((code, modes(&smc)), (0, BACK), "{log}");
    assert!(log.contains("fan 1 did not read: looked at again once every fan went back"), "{log}");
    assert!(!log.contains("following its curve"), "not at once: {log}");
}

/// A gate that calls wait at while it is shut.
#[derive(Default)]
pub struct Gate {
    shut: Mutex<bool>,
    moved: Condvar,
}

impl Gate {
    pub fn set(&self, shut: bool) {
        *self.shut.lock().unwrap() = shut;
        self.moved.notify_all();
    }

    pub fn pass(&self) {
        let shut = self.shut.lock().unwrap();
        drop(self.moved.wait_while(shut, |shut| *shut).unwrap());
    }
}

/// An SMC on which a mode write that takes a fan, or every read, waits while the gate is shut.
/// The write lands once it is let through: as one under way in the kernel would.
struct Hanging {
    smc: Arc<FakeSmc>,
    writes: Arc<Gate>,
    reads: Arc<Gate>,
}

impl SmcIo for Hanging {
    fn key_count(&self) -> Result<u32, SmcError> {
        self.smc.key_count()
    }

    fn key_at(&self, index: u32) -> Result<Key, SmcError> {
        self.smc.key_at(index)
    }

    fn key_info(&self, key: Key) -> Result<KeyInfo, SmcError> {
        self.smc.key_info(key)
    }

    fn read_with(&self, key: Key, info: KeyInfo) -> Result<Vec<u8>, SmcError> {
        self.reads.pass();
        self.smc.read_with(key, info)
    }

    fn write_with(&self, key: Key, info: KeyInfo, bytes: &[u8]) -> Result<(), SmcError> {
        if bytes == [1] {
            self.writes.pass();
        }
        self.smc.write_with(key, info, bytes)
    }
}

/// How often the watchdog of these tests looks: five looks are far longer than the daemon ever
/// goes without a call, and far shorter than it takes to hand back a fan that refuses.
const LOOK: Duration = Duration::from_millis(300);

#[test]
fn a_hang_while_it_follows_has_the_fans_handed_back_and_the_marker_stay() {
    for hangs_on_write in [false, true] {
        let s = Scratch::following(&[0, 1]);
        let smc = Arc::new(FakeSmc::m3_pro());
        let (writes, reads) = (Arc::new(Gate::default()), Arc::new(Gate::default()));
        let setup = setup(&s.0);
        let (pulse, owner) = (setup.pulse.clone(), setup.owner);
        let rescued = Arc::new(AtomicBool::new(false));
        let stuck = {
            let (pulse, dir, theirs, rescued) = (pulse.clone(), setup.lease_dir.clone(), smc.clone(), rescued.clone());
            let (smc, writes, reads) = (smc.clone(), writes.clone(), reads.clone());
            move || {
                let (rescue, _lock) = watchdog::rescue(&pulse, (&dir, owner, None), move || Ok(theirs), NEVER);
                assert_eq!(rescue, Rescue::Back, "the lease is the daemon's own");
                // The daemon hangs still, and its fans are back. The process would end here.
                assert_eq!(modes(&smc), BACK);
                rescued.store(true, Ordering::SeqCst);
                writes.set(false);
                reads.set(false);
            }
        };
        watchdog::watch(pulse.clone(), LOOK, stuck).unwrap();
        let open = {
            let (smc, writes, reads, pulse) = (smc.clone(), writes.clone(), reads.clone(), pulse.clone());
            move || {
                let (smc, writes, reads) = (smc.clone(), writes.clone(), reads.clone());
                let again = move || Ok(Hanging { smc: smc.clone(), writes: writes.clone(), reads: reads.clone() });
                Link::open(again, pulse.clone(), watchdog::REOPEN_AFTER, |_| {})
            }
        };
        if hangs_on_write {
            writes.set(true);
        }
        let mut shut = false;
        let (code, log) = s.run_as(setup, false, open, |log| {
            if !hangs_on_write && !shut && log.matches("following its curve").count() == 2 {
                reads.set(true);
                shut = true;
            }
            rescued.load(Ordering::SeqCst)
        });
        if hangs_on_write {
            // The write under way landed after all, and nothing here may hand it back: the next does.
            assert_eq!((code, smc.u8_of("F0Md")), (1, Some(1)), "{log}");
            assert!(s.run_dir("owned").exists());
            let setup = self::setup(&s.0);
            let taken = Lease::take(&smc, &setup.lease_dir, setup.owner, setup.boot, |_| {}).unwrap();
            assert!(taken.stuck.is_empty());
        }
        assert_eq!(modes(&smc), BACK, "{log}");
    }
}

#[test]
fn fans_that_refuse_for_seconds_are_not_taken_for_a_hang() {
    let s = Scratch::following(&[0, 1]);
    let smc = Arc::new(FakeSmc::m3_pro());
    let setup = setup(&s.0);
    let pulse = setup.pulse.clone();
    let fired = Arc::new(AtomicBool::new(false));
    let theirs = fired.clone();
    watchdog::watch(pulse.clone(), LOOK, move || theirs.store(true, Ordering::SeqCst)).unwrap();
    let open = {
        let smc = smc.clone();
        move || {
            let smc = smc.clone();
            Link::open(move || Ok(smc.clone()), pulse.clone(), watchdog::REOPEN_AFTER, |_| {})
        }
    };
    let began = Instant::now();
    let (code, _) = s.run_as(setup, false, open, |log| {
        let follows = log.matches("following its curve").count() == 2;
        if follows {
            smc.refuse("F0Md", 0x86);
            smc.refuse("F1Md", 0x86);
        }
        follows
    });
    assert_eq!(code, 1);
    assert!(began.elapsed() > LOOK * 10, "handing back took many looks");
    assert!(!fired.load(Ordering::SeqCst));
}

#[test]
fn the_watchdog_knows_of_a_session_for_as_long_as_it_runs() {
    // What is stuck is handed back in a session, and idle comes after.
    let s = Scratch::new();
    let smc = killed(&s);
    smc.refuse("F0Md", 0x86);
    let setup = setup(&s.0);
    let pulse = setup.pulse.clone();
    let mut seen = false;
    let (code, _) = s.run_as(
        setup,
        false,
        || Ok(smc.clone()),
        |log| {
            if log.contains("fan 0: did not go back") && !seen {
                assert!(pulse.in_session());
                seen = true;
                smc.allow("F0Md");
            }
            let idles = log.contains("\nidle\n");
            assert!(!idles || !pulse.in_session(), "idle makes no calls");
            idles
        },
    );
    assert_eq!(code, 0);
}

#[test]
fn after_it_hung_with_no_fan_held_it_waits_ever_longer_and_with_one_not_at_all() {
    let s = Scratch::following(&[0, 1]);
    fs::create_dir(s.0.join("run")).unwrap();
    let files = Files::new(&s.0.join("run"));
    let smc = Arc::new(FakeSmc::m3_pro());
    // How long until it opens the SMC.
    let waits = |log_has: &str| {
        let began = std::cell::Cell::new(None);
        let opened = std::cell::Cell::new(None);
        let open = || {
            opened.set(began.get().map(|began: tokio::time::Instant| began.elapsed().as_secs()));
            Err::<Arc<FakeSmc>, _>(SmcError::NoService)
        };
        let (_, log) = s.run_as(as_shipped(&s.0), true, open, |log| {
            began.set(began.get().or_else(|| Some(tokio::time::Instant::now())));
            log.contains("trying again")
        });
        assert!(log.contains(log_has), "{log}");
        opened.get().unwrap_or(0)
    };
    for (rescue, wait) in [
        (Rescue::NoneHeld, 60),
        (Rescue::Others, 120),
        (Rescue::NoneHeld, 240),
        // With a fan held it tries again at once: not counted.
        (Rescue::Back, 240),
        (Rescue::NotBack, 240),
        (Rescue::Silent, 240),
    ] {
        files.hung(rescue);
        let hangs = files.hangs();
        assert!(waits("in a row with no fan held").abs_diff(wait) <= 1, "{rescue:?}");
        // Ending well forgets them, which is not what is looked at here.
        fs::write(s.run_dir("hangs"), hangs.to_string()).unwrap();
    }
    fs::write(s.run_dir("hangs"), "4000000000").unwrap();
    assert!(waits("waiting 1800 s first").abs_diff(1800) <= 1);
    // A killed anemo's fans do not wait for that.
    fs::write(s.run_dir("hangs"), "9").unwrap();
    s.acquire().unwrap().mark().unwrap();
    assert_eq!(waits("trying again"), 0);
    s.acquire().unwrap().clear().unwrap();
    // Once the SMC answers it is over.
    fs::write(s.run_dir("hangs"), "1").unwrap();
    let (_, log) = s.run_as(
        as_shipped(&s.0),
        true,
        || Ok(smc.clone()),
        |log| {
            let follows = log.contains("fan 0: following");
            assert!(!follows || !s.run_dir("hangs").exists());
            follows
        },
    );
    assert!(log.contains("waiting 60 s first"), "{log}");
}

/// An SMC that is only written while the daemon knows that it has the lease.
struct Leased(Arc<FakeSmc>, Arc<Pulse>);

impl SmcIo for Leased {
    fn key_count(&self) -> Result<u32, SmcError> {
        self.0.key_count()
    }

    fn key_at(&self, index: u32) -> Result<Key, SmcError> {
        self.0.key_at(index)
    }

    fn key_info(&self, key: Key) -> Result<KeyInfo, SmcError> {
        self.0.key_info(key)
    }

    fn read_with(&self, key: Key, info: KeyInfo) -> Result<Vec<u8>, SmcError> {
        self.0.read_with(key, info)
    }

    fn write_with(&self, key: Key, info: KeyInfo, bytes: &[u8]) -> Result<(), SmcError> {
        assert!(self.1.has_lease(), "{key} is written");
        self.0.write_with(key, info, bytes)
    }
}

#[test]
fn whenever_it_writes_the_watchdog_knows_that_the_lease_is_its_own() {
    // As it recovers and as it follows.
    let s = Scratch::following(&[0, 1]);
    let smc = killed(&s);
    let setup = setup(&s.0);
    let pulse = setup.pulse.clone();
    let open = || Ok(Leased(smc.clone(), pulse.clone()));
    let (code, log) = s.run_as(setup, false, open, |log| log.matches("following its curve").count() == 2);
    assert_eq!((code, modes(&smc)), (0, BACK), "{log}");
    assert!(!pulse.has_lease());
    // And idle it has none.
    s.write(&[0, 1], false);
    let setup = self::setup(&s.0);
    let pulse = setup.pulse.clone();
    let idles = |log: &str| log.contains("\nidle\n") && !pulse.has_lease();
    assert_eq!(s.run_as(setup, false, || Ok(smc.clone()), idles).0, 0);
}

/// An anemo with a screen, on a thread of its own: it asks the daemon in `s` to step aside, then
/// does `with` what it got.
fn an_anemo<T: Send + 'static>(s: &Scratch, with: impl FnOnce(aside::Held) -> T + Send + 'static) -> JoinHandle<T> {
    let setup = setup(&s.0);
    thread::spawn(move || {
        // The daemon may only just start.
        let until = Instant::now() + NEVER;
        while !aside::runs(&setup.lease_dir, setup.owner) {
            assert!(Instant::now() < until, "no daemon listens");
            thread::sleep(Duration::from_millis(5));
        }
        match aside::ask(&setup.lease_dir, setup.owner, NEVER, || {}) {
            aside::Asked::Aside(held) => with(held),
            other => panic!("{other:?}"),
        }
    })
}

#[test]
fn it_steps_aside_for_an_anemo_and_goes_on_with_what_was_set_meanwhile() {
    let s = Scratch::following(&[0, 1]);
    let smc = Arc::new(FakeSmc::m3_pro());
    let mut written = 0;
    let (code, log) = s.scripted(
        setup(&s.0),
        false,
        || Ok(smc.clone()),
        async |remote| {
            remote.says("following its curve", 2).await;
            let (there, top) = (smc.clone(), s.0.to_path_buf());
            let (go, may_go) = std_mpsc::channel();
            let anemo = an_anemo(&s, move |held| {
                let setup = setup(&top);
                assert_eq!(modes(&there), BACK, "handed back by the time it answers");
                let taken = Lease::take(&there, &setup.lease_dir, setup.owner, setup.boot, |_| panic!("no mark"));
                let lease = taken.unwrap().lease;
                assert!(fs::read_to_string(top.join("run/status.toml")).unwrap().contains("state = \"aside\""));
                // What a 0.4 app leaves in its file is not taken over.
                let mut curves = Curves::default();
                curves.fan_mut(0).follow = true;
                setup.curves.write(&curves).unwrap();
                let written = there.writes().len();
                may_go.recv().unwrap();
                thread::sleep(Duration::from_millis(300));
                assert_eq!(there.writes().len(), written, "and nothing is written while it is aside");
                drop(lease);
                drop(held);
                written
            });
            remote.says("standing aside", 1).await;
            // Fan 0 is the Mac's from now on.
            assert_eq!(remote.asks(set(0, Setting::Mac)).await, Ok(2));
            go.send(()).unwrap();
            remote.until("it goes", || anemo.is_finished()).await;
            written = anemo.join().unwrap();
            remote.says("fan 1: following", 2).await;
        },
    );
    assert_eq!((code, modes(&smc)), (0, BACK), "{log}");
    assert!(smc.writes()[written..].iter().all(|(key, _)| !key.starts_with("F0")), "taken off its curve: {log}");
    assert!(log.contains("it ended: going on"));
}

#[test]
fn whatever_it_does_it_steps_aside_and_afterwards_goes_by_what_was_set_meanwhile() {
    // Idle; waiting for another's lease; waiting to try again.
    for state in ["idle", "waits", "retries"] {
        let s = Scratch::new();
        let smc = Arc::new(FakeSmc::m3_pro());
        let mut lease = (state == "waits").then(|| s.acquire().unwrap());
        let broken = AtomicBool::new(state == "retries");
        let setup = Setup { retry_first: Duration::from_secs(600), ..setup(&s.0) };
        let open = || if broken.load(Ordering::SeqCst) { Err(SmcError::NoService) } else { Ok(smc.clone()) };
        let (code, log) = s.scripted(setup, false, open, async |remote| {
            let there = ["\nidle\n", "waiting until it ends", "trying again"];
            remote.until("it waits", || there.iter().any(|words| remote.said(words) > 0)).await;
            lease = None;
            broken.store(false, Ordering::SeqCst);
            let (go, may_go) = std_mpsc::channel();
            let anemo = an_anemo(&s, move |held| {
                may_go.recv().unwrap();
                drop(held);
            });
            remote.says("standing aside", 1).await;
            assert_eq!(remote.asks(set(0, Setting::Custom)).await, Ok(1));
            go.send(()).unwrap();
            remote.says("fan 0: following", 1).await;
            anemo.join().unwrap();
        });
        assert_eq!((code, modes(&smc)), (0, BACK), "{state}: {log}");
    }
}

#[test]
fn an_anemo_killed_while_it_is_aside_has_its_fans_handed_back() {
    let s = Scratch::following(&[1]);
    let smc = Arc::new(FakeSmc::m3_pro());
    let mut anemo = None;
    let (code, log) = s.run(
        || Ok(smc.clone()),
        |log| {
            if anemo.is_none() && log.contains("fan 1: following") {
                let (smc, top) = (smc.clone(), s.0.to_path_buf());
                anemo = Some(an_anemo(&s, move |held| {
                    let setup = setup(&top);
                    let mut lease = Lease::acquire(&setup.lease_dir, setup.owner, setup.boot).unwrap();
                    lease.mark().unwrap();
                    smc.set_u8("F0Md", 1);
                    // Killed: the kernel closes both, in whatever order, and the mark stays.
                    drop(held);
                    thread::sleep(Duration::from_millis(50));
                    drop(lease);
                }));
            }
            log.matches("fan 1: following").count() == 2
        },
    );
    anemo.unwrap().join().unwrap();
    assert_eq!((code, modes(&smc)), (0, BACK), "{log}");
    assert!(log.contains("left its mark"), "{log}");
}

#[test]
fn a_fan_that_refuses_is_left_to_the_anemo_it_steps_aside_for() {
    let s = Scratch::following(&[0]);
    let smc = Arc::new(FakeSmc::m3_pro());
    let mut anemo = None;
    let (code, log) = s.run(
        || Ok(smc.clone()),
        |log| {
            if anemo.is_none() && log.contains("fan 0: following") {
                smc.refuse("F0Md", 0x86);
                let (smc, top) = (smc.clone(), s.0.to_path_buf());
                anemo = Some(an_anemo(&s, move |held| {
                    let setup = setup(&top);
                    let taken = Lease::take(&smc, &setup.lease_dir, setup.owner, setup.boot, |_| {}).unwrap();
                    let stuck = taken.stuck.len();
                    smc.allow("F0Md");
                    drop((taken, held));
                    stuck
                }));
            }
            anemo.as_ref().is_some_and(JoinHandle::is_finished) && log.matches("fan 0: following").count() == 2
        },
    );
    assert_eq!(anemo.unwrap().join().unwrap(), 1, "it finds the mark, and the fan");
    assert_eq!((code, modes(&smc)), (0, BACK), "{log}");
}

#[test]
fn it_goes_on_only_when_the_last_anemo_is_gone_and_ends_when_told_to_meanwhile() {
    let s = Scratch::following(&[0]);
    let smc = Arc::new(FakeSmc::m3_pro());
    let mut anemos: Option<JoinHandle<Instant>> = None;
    let (code, log) = s.run(
        || Ok(smc.clone()),
        |log| {
            if anemos.is_none() && log.contains("fan 0: following") {
                let top = s.0.to_path_buf();
                anemos = Some(an_anemo(&s, move |first| {
                    let setup = setup(&top);
                    let second = aside::ask(&setup.lease_dir, setup.owner, NEVER, || {});
                    assert!(matches!(second, aside::Asked::Aside(_)), "{second:?}");
                    drop(first);
                    thread::sleep(Duration::from_millis(300));
                    assert!(!fs::read_to_string(top.join("run/status.toml")).unwrap().contains("running"));
                    drop(second);
                    Instant::now()
                }));
            }
            log.matches("fan 0: following").count() == 2
        },
    );
    anemos.unwrap().join().unwrap();
    assert_eq!(code, 0, "{log}");
    assert_eq!(log.matches("going on").count(), 1, "{log}");
    // Told to end while it is aside.
    let mut anemo = None;
    let (code, log) = s.run(
        || Ok(smc.clone()),
        |log| {
            if anemo.is_none() && log.contains("fan 0: following") {
                anemo = Some(an_anemo(&s, |held| held));
            }
            anemo.as_ref().is_some_and(JoinHandle::is_finished)
        },
    );
    assert_eq!((code, modes(&smc)), (0, BACK), "{log}");
    assert!(!s.run_dir("control.sock").exists() && !s.run_dir("status.toml").exists());
}

#[test]
fn a_second_daemon_ends_and_leaves_the_first_its_socket() {
    let s = Scratch::following(&[0]);
    let smc = Arc::new(FakeSmc::m3_pro());
    let mut second = None;
    let (code, _) = s.run(
        || Ok(smc.clone()),
        |log| {
            if second.is_none() && log.contains("fan 0: following") {
                let (smc, top) = (smc.clone(), s.0.to_path_buf());
                second = Some(thread::spawn(move || {
                    let mut said = String::new();
                    let mut log = Log::new(|line| said.push_str(line));
                    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
                    let never = std::future::pending();
                    let code = runtime.block_on(run(&setup(&top), || Ok(smc.clone()), &mut log, never));
                    drop(log);
                    (code, said)
                }));
            }
            second.as_ref().is_some_and(JoinHandle::is_finished)
        },
    );
    let (second, said) = second.unwrap().join().unwrap();
    assert_eq!((code, second), (0, 1));
    assert!(said.contains("another daemon runs"), "{said}");
}

/// Set for an anemo in a process of its own: the folder of the daemon it asks.
const ANEMO: &str = "ANEMO_TEST_ASKS_IN";

/// Not a test of itself: an anemo that has the daemon step aside, takes the lease and a fan, and
/// hangs, for the test that kills it.
#[test]
fn an_anemo_in_a_process() {
    let Some(top) = std::env::var_os(ANEMO).map(PathBuf::from) else { return };
    let setup = setup(&top);
    let _held = aside::ask(&setup.lease_dir, setup.owner, NEVER, || {});
    Lease::acquire(&setup.lease_dir, setup.owner, setup.boot)
        .map(|mut lease| {
            lease.mark().unwrap();
            fs::write(top.join("aside"), "").unwrap();
            thread::sleep(NEVER * 10);
        })
        .unwrap();
}

#[test]
fn killing_the_anemo_has_the_daemon_go_on() {
    let s = Scratch::following(&[0, 1]);
    let daemon = Child::start(&s, false);
    let mut process = Process::new(std::env::current_exe().unwrap());
    process.args(["--exact", "daemon::tests::an_anemo_in_a_process"]).env(ANEMO, s.0.as_os_str()).stdout(Stdio::null());
    let anemo = Child(process.stderr(Stdio::null()).spawn().unwrap());
    let until = Instant::now() + NEVER;
    let wait_for = |what: &dyn Fn() -> bool| {
        while !what() {
            assert!(Instant::now() < until);
            thread::sleep(Duration::from_millis(5));
        }
    };
    wait_for(&|| s.0.join("aside").exists());
    assert!(!follows(&s.0));
    anemo.signal("KILL");
    wait_for(&|| follows(&s.0));
    daemon.signal("TERM");
    let (code, log) = daemon.end();
    assert_eq!(code, Some(40), "{log}");
    assert!(log.contains("left its mark") && log.contains("it ended: going on"), "{log}");
}

#[test]
fn a_lock_held_a_moment_longer_is_not_that_of_an_anemo_that_lives() {
    let s = Scratch::new();
    let setup = setup(&s.0);
    assert!(none_left(&setup), "no mark");
    let mut lease = s.acquire().unwrap();
    lease.mark().unwrap();
    assert!(none_left(&setup), "one that lives hands its fans back itself");
    let child = thread::spawn(move || {
        thread::sleep(lease::LOOK_EVERY / 2);
        drop(lease);
    });
    assert!(!none_left(&setup));
    child.join().unwrap();
}

/// Whether fan 0 is held at that speed.
fn held_at(smc: &FakeSmc, rpm: f32) -> bool {
    smc.u8_of("F0Md") == Some(1) && smc.flt_of("F0Tg") == Some(rpm)
}

#[test]
fn a_request_wakes_it_from_its_rest_and_all_mac_brings_it_back_to_that() {
    let s = Scratch::new();
    let smc = Arc::new(FakeSmc::m3_pro());
    let (code, log) = s.scripted(
        setup(&s.0),
        false,
        || Ok(smc.clone()),
        async |remote| {
            remote.says("\nidle\n", 1).await;
            for round in 1..=2 {
                let revision = remote.asks(set(0, fixed(3000.0))).await.unwrap();
                assert_eq!((s.written().fan(0).setting, s.written().revision()), (fixed(3000.0), revision));
                remote.until("held", || held_at(&smc, 3000.0)).await;
                remote.says("fan 0: held at its speed", round).await;
                assert!(matches!(s.acquire(), Err(Refused::Busy)));
                // One on its curve besides, without a new start.
                remote.asks(set(1, Setting::Custom)).await.unwrap();
                remote.says("fan 1: following its curve", round).await;
                remote.asks(wire::Request::AllMac).await.unwrap();
                remote.says("\nidle\n", round + 1).await;
                assert_eq!(modes(&smc), BACK);
                assert!(s.acquire().is_ok() && !s.run_dir("owned").exists(), "the lock is let go");
                assert!(!s.written().fans().any(|(_, fan)| fan.setting != Setting::Mac));
            }
            // What changes nothing, or takes no fan, does not wake it.
            remote.asks(wire::Request::AllMac).await.unwrap();
            assert_eq!(remote.asks(set(2, Setting::Custom)).await, Err(wire::Refusal::NoSuchFan));
            assert_eq!(remote.said("\nidle\n"), 3);
        },
    );
    assert_eq!((code, modes(&smc)), (0, BACK), "{log}");
}

#[test]
fn a_fixed_speed_is_taken_again_after_a_restart_and_a_kill() {
    let s = Scratch::new();
    let smc = Arc::new(FakeSmc::m3_pro());
    s.scripted(
        setup(&s.0),
        false,
        || Ok(smc.clone()),
        async |remote| {
            remote.asks(set(0, fixed(2500.0))).await.unwrap();
            remote.until("held", || held_at(&smc, 2500.0)).await;
        },
    );
    assert_eq!(modes(&smc), BACK);
    let (code, _) = s.run(|| Ok(smc.clone()), |_| held_at(&smc, 2500.0));
    assert_eq!((code, modes(&smc)), (0, BACK));
    let smc = killed(&s);
    let (code, log) = s.run(|| Ok(smc.clone()), |log| log.contains("fan 0: held") && held_at(&smc, 2500.0));
    assert_eq!((code, modes(&smc)), (0, BACK), "{log}");
    assert!(log.contains("left its mark"));
}

#[test]
fn a_fixed_speed_waits_for_a_temperature_and_is_kept_until_then() {
    let s = Scratch::new();
    let smc = Arc::new(FakeSmc::m3_pro());
    all_read(&smc, -3.1);
    let (code, log) = s.scripted(
        setup(&s.0),
        false,
        || Ok(smc.clone()),
        async |remote| {
            remote.asks(set(0, fixed(2500.0))).await.unwrap();
            remote.says("no CPU temperature reads", 2).await;
            assert!(smc.writes().is_empty());
            assert_eq!(s.written().fan(0).setting, fixed(2500.0));
            all_read(&smc, 60.0);
            remote.until("held", || held_at(&smc, 2500.0)).await;
            all_read(&smc, -3.1);
            remote.says("with the Mac: no ", 1).await;
            assert_eq!(modes(&smc), BACK);
            // Asked for blind, it is not taken either.
            remote.asks(set(1, fixed(2500.0))).await.unwrap();
            tokio::time::sleep(Duration::from_millis(200)).await;
            assert_eq!(modes(&smc), BACK);
        },
    );
    assert_eq!((code, s.written().fan(0).setting), (0, fixed(2500.0)), "{log}");
}

#[test]
fn what_cannot_be_written_leaves_the_fans_as_they_are_and_says_so() {
    use std::os::unix::fs::PermissionsExt as _;
    let s = Scratch::new();
    let smc = Arc::new(FakeSmc::m3_pro());
    let dir = setup(&s.0).settings.path().parent().unwrap().to_path_buf();
    let may_write = |may: bool| fs::set_permissions(&dir, fs::Permissions::from_mode(if may { 0o755 } else { 0o555 }));
    let (code, log) = s.scripted(
        setup(&s.0),
        false,
        || Ok(smc.clone()),
        async |remote| {
            let revision = remote.asks(set(0, fixed(2500.0))).await;
            remote.until("held", || held_at(&smc, 2500.0)).await;
            may_write(false).unwrap();
            for request in [set(0, Setting::Custom), set(1, Setting::Custom)] {
                assert_eq!(remote.asks(request).await, Err(wire::Refusal::NotSaved));
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
            assert!(held_at(&smc, 2500.0) && smc.u8_of("F1Md") == Some(0));
            may_write(true).unwrap();
            assert_eq!(remote.asks(set(0, fixed(2500.0))).await, revision, "nothing was changed");
            remote.asks(wire::Request::AllMac).await.unwrap();
            remote.until("back", || modes(&smc) == BACK).await;
        },
    );
    assert_eq!(code, 0, "{log}");
    assert!(log.contains("the settings stay as they were"), "{log}");
}

#[test]
fn a_dragged_speed_is_followed_at_once_and_written_once_it_rests() {
    let s = Scratch::new();
    let smc = Arc::new(FakeSmc::m3_pro());
    let targets = || smc.writes().iter().filter(|(key, _)| key == "F0Tg").count();
    let (code, _) = s.scripted(
        setup(&s.0),
        false,
        || Ok(smc.clone()),
        async |remote| {
            remote.asks(set(0, fixed(2000.0))).await.unwrap();
            remote.until("held", || held_at(&smc, 2000.0)).await;
            let before = targets();
            let began = Instant::now();
            let mut last = Ok(0);
            let mut written = vec![s.written().revision()];
            for rpm in 1..=60 {
                last = remote.asks(set(0, fixed(2000.0 + 10.0 * f64::from(rpm)))).await;
                written.push(s.written().revision());
            }
            // Each step is followed, but written only once the speed rests, or now and then.
            written.dedup();
            assert!(written.len() as u64 <= 2 + began.elapsed().as_secs(), "{written:?}");
            remote.until("the last one", || held_at(&smc, 2600.0)).await;
            let most = 2 + began.elapsed().as_millis() / DRAG_EVERY.as_millis();
            assert!((targets() - before) as u128 <= most, "{} of 60", targets() - before);
            remote.until("written", || s.written().fan(0).setting == fixed(2600.0)).await;
            assert_eq!(Ok(s.written().revision()), last);
            // Told to end before it rests, it is written all the same.
            remote.asks(set(0, fixed(3000.0))).await.unwrap();
        },
    );
    assert_eq!((code, s.written().fan(0).setting), (0, fixed(3000.0)));
}

#[test]
fn what_is_written_at_once_is_so_only_so_often() {
    let s = Scratch::new();
    let smc = Arc::new(FakeSmc::m3_pro());
    s.scripted(
        setup(&s.0),
        false,
        || Ok(smc.clone()),
        async |remote| {
            remote.asks(set(0, fixed(2000.0))).await.unwrap();
            let began = Instant::now();
            for _ in 0..3 {
                remote.asks(set(0, Setting::Custom)).await.unwrap();
                remote.asks(set(0, fixed(2000.0))).await.unwrap();
            }
            assert!(began.elapsed() >= Duration::from_millis(1100), "{:?}", began.elapsed());
            assert_eq!(remote.said("too often"), 0, "a fan that is held is not taken anew");
        },
    );
}

#[test]
fn fans_taken_too_often_are_the_macs_for_a_while_and_then_run_as_they_are_set() {
    let s = Scratch::new();
    let smc = Arc::new(FakeSmc::m3_pro());
    let takes = || smc.writes().iter().filter(|(key, value)| key == "F0Md" && value == &[1]).count();
    let (code, log) = s.scripted(
        setup(&s.0),
        false,
        || Ok(smc.clone()),
        async |remote| {
            for _ in 0..keep::MAX_TAKES {
                remote.asks(set(0, fixed(2500.0))).await.unwrap();
                remote.until("held", || smc.u8_of("F0Md") == Some(1)).await;
                remote.asks(set(0, Setting::Mac)).await.unwrap();
                remote.until("back", || smc.u8_of("F0Md") == Some(0)).await;
            }
            let before = takes();
            let began = tokio::time::Instant::now();
            assert_eq!(remote.asks(set(0, fixed(2500.0))).await, Err(wire::Refusal::NotYet));
            remote.says("taken too often", 1).await;
            // Asked for on and on, it stays so, and what is set is kept.
            for rpm in [2600.0, 2700.0] {
                remote.asks(set(0, Setting::Mac)).await.unwrap();
                assert_eq!(remote.asks(set(0, fixed(rpm))).await, Err(wire::Refusal::NotYet));
            }
            assert_eq!((takes(), modes(&smc)), (before, BACK));
            // From here on the clock skips.
            tokio::time::pause();
            remote.until("held again", || held_at(&smc, 2700.0)).await;
            assert!(began.elapsed() >= keep::TAKES_WITHIN, "{:?}", began.elapsed());
        },
    );
    assert_eq!((code, modes(&smc)), (0, BACK), "{log}");
}

#[test]
fn a_fan_that_is_held_stays_so_when_another_was_taken_too_often_and_only_that_waits() {
    let s = Scratch::following(&[1]);
    let smc = Arc::new(FakeSmc::m3_pro());
    let (code, log) = s.scripted(
        setup(&s.0),
        false,
        || Ok(smc.clone()),
        async |remote| {
            let window = Window::open(&s);
            remote.says("fan 1: following", 1).await;
            for _ in 0..keep::MAX_TAKES {
                remote.asks(set(0, fixed(2500.0))).await.unwrap();
                remote.asks(set(0, Setting::Mac)).await.unwrap();
            }
            let takes = || smc.writes().iter().filter(|(key, value)| key.ends_with("Md") && value == &[1]).count();
            let before = takes();
            let asked = unix_now();
            for _ in 0..3 {
                assert_eq!(remote.asks(set(0, fixed(2500.0))).await, Err(wire::Refusal::NotYet));
            }
            let waits = |state: &wire::State| {
                let [first, second] = &state.fans[..] else { return false };
                first.now == wire::Now::TakenTooOften && second.now == wire::Now::Held && state.overruled.is_none()
            };
            remote.until("why", || window.sees(waits)).await;
            let again = window.state().unwrap().fans[0].again.unwrap();
            assert!((asked + 599..=unix_now() + 601).contains(&again), "{again}");
            tokio::time::sleep(Duration::from_millis(300)).await;
            assert_eq!((takes(), modes(&smc)), (before, [Some(0), Some(1), Some(0)]));
            // Handed back, it waits as well: none goes back and forth.
            remote.asks(set(1, Setting::Mac)).await.unwrap();
            assert_eq!(remote.asks(set(1, Setting::Custom)).await, Err(wire::Refusal::NotYet));
            remote.says("\nidle\n", 1).await;
            remote.until("none", || window.sees(overruled(Overruled::TakenTooOften))).await;
            assert_eq!((takes(), modes(&smc)), (before, BACK));
        },
    );
    assert_eq!(code, 0, "{log}");
}

#[test]
fn a_fan_that_fails_again_and_again_costs_the_other_nothing() {
    let s = Scratch::following(&[0]);
    let smc = Arc::new(FakeSmc::m3_pro());
    smc.refuse("F1Md", 0x86);
    let (code, log) = s.scripted(
        setup(&s.0),
        false,
        || Ok(smc.clone()),
        async |remote| {
            remote.says("fan 0: following", 1).await;
            remote.asks(set(1, fixed(2500.0))).await.unwrap();
            // Each of these tries for it, once it is known to have failed again, until that was too often.
            let mut answers = 0;
            while remote.asks(set(1, fixed(2500.0))).await.is_ok() {
                answers += 1;
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            assert!(answers >= keep::MAX_TAKES - 1, "{answers}");
            let tries = smc.refused_writes("F1Md");
            for _ in 0..3 {
                tokio::time::sleep(Duration::from_millis(50)).await;
                let _ = remote.asks(set(1, fixed(2500.0))).await;
            }
            assert_eq!(smc.refused_writes("F1Md"), tries, "not tried for any more");
            assert_eq!(modes(&smc), [Some(1), Some(0), Some(0)]);
            assert!(!remote.said.borrow().contains("fan 0: with the Mac\nfan 0"));
        },
    );
    assert_eq!((code, modes(&smc)), (0, BACK), "{log}");
}

#[test]
fn when_who_may_is_never_found_out_root_still_can() {
    let s = Scratch::following(&[0]);
    let smc = Arc::new(FakeSmc::m3_pro());
    let gate = Arc::new(Gate::default());
    gate.set(true);
    let shut = gate.clone();
    let user = move || {
        shut.pass();
        None
    };
    let setup = Setup { user: Arc::new(user), ..setup(&s.0) };
    let (code, log) = s.scripted(
        setup,
        false,
        || Ok(smc.clone()),
        async |remote| {
            remote.says("fan 0: following", 1).await;
            remote.asks(set(0, fixed(2500.0))).await.unwrap();
            remote.until("held", || held_at(&smc, 2500.0)).await;
        },
    );
    gate.set(false);
    assert_eq!((code, modes(&smc)), (0, BACK), "{log}");
}

#[test]
fn one_that_ended_badly_too_often_takes_no_fixed_fan_either_not_even_when_asked() {
    let s = Scratch::new();
    let smc = Arc::new(FakeSmc::m3_pro());
    s.scripted(
        setup(&s.0),
        false,
        || Ok(smc.clone()),
        async |remote| {
            remote.asks(set(0, fixed(2500.0))).await.unwrap();
            remote.until("held", || held_at(&smc, 2500.0)).await;
        },
    );
    let written = smc.writes().len();
    fs::write(s.run_dir("starts"), format!("{}\n", unix_now() - 5).repeat(MAX_CRASHES)).unwrap();
    let (_, log) = s.scripted(
        setup(&s.0),
        false,
        || Ok(smc.clone()),
        async |remote| {
            remote.says("\nidle\n", 1).await;
            remote.asks(set(1, fixed(3000.0))).await.unwrap();
            tokio::time::sleep(Duration::from_millis(300)).await;
        },
    );
    assert!(log.contains("ended badly too often"), "{log}");
    assert_eq!((smc.writes().len(), s.written().fan(1).setting), (written, fixed(3000.0)));
}

#[test]
fn a_fan_kept_at_its_maximum_stays_there_when_it_is_let_go_and_asked_for_again() {
    let s = Scratch::new();
    let smc = Arc::new(FakeSmc::m3_pro());
    all_read(&smc, 60.0);
    // The clock of the controller is the real one: what is noted is what counts.
    fs::create_dir(s.0.join("run")).unwrap();
    let status = |kept_at_max, fixed| ControlStatus { kept_at_max, fixed, ..ControlStatus::default() };
    let mut log = Log::new(|_| {});
    let mut files = Files::new(&s.0.join("run"));
    files.keep_at_max(&status(true, vec![(0, 1400.0)]), &mut log);
    files.keep_at_max(&status(false, vec![]), &mut log);
    assert!(files.at_max && Files::new(&s.0.join("run")).at_max, "while no such fan is held nothing is known");
    let (code, log) = s.scripted(
        setup(&s.0),
        false,
        || Ok(smc.clone()),
        async |remote| {
            for _ in 0..2 {
                remote.asks(set(0, fixed(1400.0))).await.unwrap();
                remote.until("at its maximum", || held_at(&smc, 5349.0)).await;
                remote.asks(wire::Request::AllMac).await.unwrap();
                remote.until("back", || modes(&smc) == BACK).await;
            }
        },
    );
    assert_eq!(code, 0, "{log}");
    assert!(!smc.writes().contains(&("F0Tg".into(), 1400f32.to_le_bytes().to_vec())), "never slow: {log}");
    assert!(s.run_dir("at-max").exists(), "the next daemon goes on so");
    files.keep_at_max(&status(false, vec![(0, 1400.0)]), &mut Log::new(|_| {}));
    assert!(!files.at_max && !s.run_dir("at-max").exists());
}

#[test]
fn a_fan_that_does_not_go_back_when_all_are_to_is_tried_on() {
    let s = Scratch::new();
    let smc = Arc::new(FakeSmc::m3_pro());
    let (code, log) = s.scripted(
        setup(&s.0),
        false,
        || Ok(smc.clone()),
        async |remote| {
            remote.asks(set(0, fixed(1400.0))).await.unwrap();
            remote.until("held", || held_at(&smc, 1400.0)).await;
            // It may have rested before it was first asked for something.
            let rested = remote.said("\nidle\n");
            smc.refuse("F0Md", 0x86);
            remote.asks(wire::Request::AllMac).await.unwrap();
            remote.says("fan 0: did not go back", 1).await;
            assert!(held_at(&smc, 5349.0), "fast meanwhile");
            assert_eq!(remote.said("\nidle\n"), rested);
            smc.allow("F0Md");
            remote.says("\nidle\n", rested + 1).await;
            assert_eq!(modes(&smc), BACK);
        },
    );
    assert_eq!(code, 0, "{log}");
}

#[test]
fn settings_that_cannot_be_read_leave_every_fan_to_the_mac_and_are_kept_aside() {
    let s = Scratch::following(&[0]);
    let path = setup(&s.0).settings.path();
    fs::write(&path, "broken [").unwrap();
    let smc = Arc::new(FakeSmc::m3_pro());
    let (code, log) = s.scripted(
        setup(&s.0),
        false,
        || Ok(smc.clone()),
        async |remote| {
            remote.says("\nidle\n", 1).await;
            assert!(smc.writes().is_empty());
            assert_eq!(fs::read_to_string(&path).unwrap(), "broken [");
            assert_eq!(remote.asks(set(1, fixed(2000.0))).await, Err(wire::Refusal::OthersUnread));
            remote.says("fan 1: held", 1).await;
        },
    );
    assert_eq!(code, 0, "{log}");
    assert!(log.contains("the settings are not used"), "{log}");
    assert_eq!(s.written().fan(1).setting, fixed(2000.0));
    assert_eq!(fs::read_to_string(path.with_extension("toml.unreadable")).unwrap(), "broken [");
}

#[test]
fn the_curves_of_an_older_anemo_are_moved_over_once() {
    let (s, smc) = one_followed(Preset::Quiet);
    s.run(|| Ok(smc.clone()), |log| log.contains(ALONG));
    let written = s.written();
    assert_eq!((written.fan(0).setting, written.fan(1).setting), (Setting::Custom, Setting::Mac));
    assert_eq!(written.fan(1).curve, Preset::Quiet.curve());
    // From now on the settings are what counts.
    setup(&s.0).curves.write(&Curves::default()).unwrap();
    let (_, log) = s.run(|| Ok(smc.clone()), |log| log.contains(ALONG));
    assert!(!log.contains("are now in") && s.written() == written, "{log}");
}

#[test]
fn when_one_fan_takes_anothers_place_the_fans_stay_unlocked() {
    let (s, smc) = one_followed(Preset::Balanced);
    let (code, log) = s.scripted(
        setup(&s.0),
        false,
        || Ok(smc.clone()),
        async |remote| {
            remote.says(ALONG, 1).await;
            let mut curves = Curves::default();
            curves.fan_mut(0).follow = false;
            curves.fan_mut(1).follow = true;
            remote.asks(wire::Request::Import(curves)).await.unwrap();
            remote.says("fan 0: following its curve, along with fan 1", 1).await;
            let relocked = smc.writes().iter().filter(|(key, value)| key == "Ftst" && value == &[0]).count();
            assert_eq!((relocked, modes(&smc)), (0, [Some(1); 3]));
        },
    );
    assert_eq!((code, modes(&smc)), (0, LOCKED), "{log}");
}

#[test]
fn fans_go_back_to_the_mac_though_that_cannot_be_written_and_it_is_later() {
    use std::os::unix::fs::PermissionsExt as _;
    for request in [wire::Request::AllMac, set(0, Setting::Mac)] {
        let s = Scratch::new();
        let smc = Arc::new(FakeSmc::m3_pro());
        let dir = setup(&s.0).settings.path().parent().unwrap().to_path_buf();
        let mode = |mode| fs::set_permissions(&dir, fs::Permissions::from_mode(mode)).unwrap();
        let (code, log) = s.scripted(
            setup(&s.0),
            false,
            || Ok(smc.clone()),
            async |remote| {
                remote.asks(set(0, fixed(2500.0))).await.unwrap();
                remote.until("held", || held_at(&smc, 2500.0)).await;
                mode(0o555);
                for _ in 0..2 {
                    assert_eq!(remote.asks(request.clone()).await, Err(wire::Refusal::HandedBackNotSaved), "each time");
                    remote.until("back", || modes(&smc) == BACK).await;
                }
                remote.says("\nidle\n", 1).await;
                assert!(s.acquire().is_ok());
                assert_eq!(s.written().fan(0).setting, fixed(2500.0));
                mode(0o755);
                // It is written by itself. From here on the clock skips.
                tokio::time::pause();
                remote.until("written", || s.written().fan(0).setting == Setting::Mac).await;
                assert_eq!(remote.asks(request.clone()).await, Ok(2));
            },
        );
        assert_eq!((code, modes(&smc)), (0, BACK), "{log}");
    }
}

#[test]
fn a_request_while_it_waits_to_try_again_has_it_try_once_at_once_but_only_so_often() {
    let s = Scratch::new();
    let opens = std::cell::Cell::new(0);
    let open = || -> Result<Arc<FakeSmc>, SmcError> {
        opens.set(opens.get() + 1);
        Err(SmcError::NoService)
    };
    let setup = Setup { retry_first: Duration::from_secs(600), ..setup(&s.0) };
    let (_, log) = s.scripted(setup, false, open, async |remote| {
        remote.says("trying again", 1).await;
        let settle = async || tokio::time::sleep(Duration::from_millis(100)).await;
        // Changed, and the same again: each one try.
        for tries in 1..=keep::MAX_TAKES {
            remote.asks(set(0, fixed(2500.0))).await.unwrap();
            remote.until("a try", || opens.get() > tries).await;
            settle().await;
            assert_eq!(opens.get(), 1 + tries, "one");
        }
        // Neither a drag nor what holds no fan is a reason to; nor anything, after too many.
        for request in [set(0, fixed(2600.0)), set(1, Setting::Mac), set(0, fixed(2600.0)), set(1, Setting::Custom)] {
            let _ = remote.asks(request).await;
            settle().await;
        }
        assert_eq!(opens.get(), 1 + keep::MAX_TAKES);
    });
    assert!(!log.contains("trying again in 1200 s"), "the next try is due when it was: {log}");
}

/// An answer, and the revision of the state that was seen by then.
type Answered = (wire::Answer, Option<u64>);

/// The state, the answers, and how many times it was cut off.
type Heard = (Option<wire::State>, Vec<Answered>, u32);

/// A window, connected for as long as this lives, and what it was told last.
struct Window {
    client: client::Client,
    told: Arc<Mutex<Heard>>,
}

impl Window {
    fn open(s: &Scratch) -> Window {
        let told: Arc<Mutex<Heard>> = Arc::default();
        let (theirs, setup) = (told.clone(), setup(&s.0));
        let tell = move |news| {
            let mut told = theirs.lock().unwrap();
            match news {
                client::News::State(state) => told.0 = Some(state),
                client::News::Answer(answer) => {
                    let seen = told.0.as_ref().map(|state| state.revision);
                    told.1.push((answer, seen));
                }
                client::News::Connected(_) => {}
                client::News::Apart(why) => {
                    told.0 = None;
                    told.2 += u32::from(why == client::Apart::Lost);
                }
            }
        };
        Window { client: client::Client::start(&setup.lease_dir, setup.owner, tell).unwrap(), told }
    }

    fn state(&self) -> Option<wire::State> {
        self.told.lock().unwrap().0.clone()
    }

    fn sees(&self, what: impl Fn(&wire::State) -> bool) -> bool {
        self.state().is_some_and(|state| what(&state))
    }
}

fn overruled(why: Overruled) -> impl Fn(&wire::State) -> bool {
    move |state| state.overruled == Some(why)
}

#[test]
fn two_windows_change_the_fans_and_both_see_it_and_closed_they_leave_them_so() {
    let s = Scratch::new();
    let smc = Arc::new(FakeSmc::m3_pro());
    all_read(&smc, 60.0);
    let (code, log) = s.scripted(
        setup(&s.0),
        false,
        || Ok(smc.clone()),
        async |remote| {
            let windows = [Window::open(&s), Window::open(&s)];
            remote.until("both connected", || windows.iter().all(|w| w.sees(|state| state.fans.len() == 2))).await;
            for (window, fan, setting) in [(0, 0, fixed(2500.0)), (1, 1, Setting::Custom), (1, 0, fixed(3000.0))] {
                windows[window].client.send(set(fan, setting)).unwrap();
                let there = |state: &wire::State| {
                    let its = &state.fans[usize::from(fan)];
                    (its.setting, its.now) == (Some(setting), wire::Now::Held) && its.since.is_some()
                };
                let answered = || windows[window].told.lock().unwrap().1.pop();
                let mut answer = None;
                remote
                    .until("an answer", || {
                        answer = answered();
                        answer.is_some()
                    })
                    .await;
                let (answer, seen) = answer.unwrap();
                assert!(answer.is_ok() && answer.ok() <= seen, "the state comes before the answer: {seen:?}");
                remote.until("both see it", || windows.iter().all(|w| w.sees(there))).await;
            }
            assert!(
                windows[0].sees(|state| state.overruled.is_none() && state.fans.iter().all(|fan| fan.again.is_none()))
            );
            remote.until("held", || held_at(&smc, 3000.0)).await;
            drop(windows);
            tokio::time::sleep(Duration::from_millis(500)).await;
            assert!(held_at(&smc, 3000.0) && smc.u8_of("F1Md") == Some(1));
            let window = Window::open(&s);
            remote.until("seen anew", || window.sees(|state| state.fans[0].setting == Some(fixed(3000.0)))).await;
        },
    );
    assert_eq!((code, modes(&smc)), (0, BACK), "{log}");
    assert!(!s.run_dir("anemo.sock").exists() && s.run_dir("daemon.lock").exists());
}

#[test]
fn a_window_that_does_not_read_keeps_neither_the_guard_nor_the_others_waiting() {
    let s = Scratch::new();
    let smc = Arc::new(FakeSmc::m3_pro());
    all_read(&smc, 60.0);
    let (code, log) = s.scripted(
        setup(&s.0),
        false,
        || Ok(smc.clone()),
        async |remote| {
            remote.asks(set(0, fixed(2000.0))).await.unwrap();
            let mut deaf = std::os::unix::net::UnixStream::connect(s.run_dir("anemo.sock")).unwrap();
            writeln!(deaf, "{}", wire::FromWindow::Hello(wire::Hello::own()).to_line().unwrap()).unwrap();
            for rpm in 1..=100 {
                remote.asks(set(0, fixed(2000.0 + f64::from(rpm)))).await.unwrap();
            }
            all_read(&smc, 101.0);
            remote.until("at its maximum", || held_at(&smc, 5349.0)).await;
            let window = Window::open(&s);
            remote.until("why", || window.sees(overruled(Overruled::Hot))).await;
            drop(deaf);
        },
    );
    assert_eq!((code, modes(&smc)), (0, BACK), "{log}");
}

#[test]
fn windows_see_it_from_its_start_and_why_no_fan_is_held() {
    // The SMC does not open.
    let began = unix_now();
    let s = Scratch::new();
    let smc = Arc::new(FakeSmc::m3_pro());
    all_read(&smc, 60.0);
    let closed = AtomicBool::new(true);
    let open = || if closed.load(Ordering::SeqCst) { Err(SmcError::NoService) } else { Ok(smc.clone()) };
    let slow = Setup { retry_first: Duration::from_secs(600), ..setup(&s.0) };
    let (_, log) = s.scripted(slow, false, open, async |remote| {
        let window = Window::open(&s);
        remote.until("no SMC", || window.sees(overruled(Overruled::NoSmc))).await;
        let until = window.state().unwrap().until.unwrap();
        assert!((began + 599..=unix_now() + 601).contains(&until), "{until}");
        // It tries at once, and then holds it.
        closed.store(false, Ordering::SeqCst);
        window.client.send(set(0, fixed(2500.0))).unwrap();
        let held = |state: &wire::State| {
            state.fans.first().is_some_and(|fan| fan.now == wire::Now::Held)
                && state.overruled.is_none()
                && state.until.is_none()
        };
        remote.until("held", || window.sees(held)).await;
        // No temperature reads any more.
        all_read(&smc, -3.1);
        let blind = |state: &wire::State| {
            state.overruled == Some(Overruled::NoTemperature) && state.fans[0].now == wire::Now::NoTemperature
        };
        remote.until("blind", || window.sees(blind)).await;
    });
    assert!(log.contains("SIGTERM"), "{log}");
    // Another anemo has the lease.
    let lease = s.acquire().unwrap();
    s.scripted(
        setup(&s.0),
        false,
        || Ok(smc.clone()),
        async |remote| {
            let window = Window::open(&s);
            remote.until("another has them", || window.sees(overruled(Overruled::Aside))).await;
            assert_eq!(remote.asks(set(0, Setting::Mac)).await, Ok(2));
        },
    );
    drop(lease);
    // It hung; it ended badly; its settings do not read.
    fs::write(s.run_dir("hangs"), "1").unwrap();
    s.scripted(
        setup(&s.0),
        false,
        || Ok(smc.clone()),
        async |remote| {
            let window = Window::open(&s);
            remote.until("hung", || window.sees(|s| s.overruled == Some(Overruled::Hung) && s.until.is_some())).await;
        },
    );
    assert!(!s.run_dir("hangs").exists(), "it ended well");
    s.write(&[0], true);
    fs::write(s.run_dir("starts"), format!("{}\n", unix_now()).repeat(MAX_CRASHES)).unwrap();
    s.scripted(
        setup(&s.0),
        false,
        || Ok(smc.clone()),
        async |remote| {
            let window = Window::open(&s);
            remote.until("crashed", || window.sees(overruled(Overruled::Crashed))).await;
        },
    );
    fs::write(setup(&s.0).settings.path(), "broken [").unwrap();
    s.scripted(
        setup(&s.0),
        false,
        || Ok(smc.clone()),
        async |remote| {
            let window = Window::open(&s);
            remote.until("bad settings", || window.sees(overruled(Overruled::BadSettings))).await;
            assert_eq!(remote.asks(set(0, Setting::Custom)).await, Err(wire::Refusal::OthersUnread));
            remote.until("set anew", || window.sees(|state| state.overruled != Some(Overruled::BadSettings))).await;
        },
    );
}

#[test]
fn windows_see_why_a_fan_is_not_held_and_when_it_is_tried_again() {
    let s = Scratch::new();
    let smc = Arc::new(FakeSmc::m3_pro());
    all_read(&smc, 60.0);
    smc.refuse("F0Md", 0x86);
    let (_, log) = s.scripted(
        setup(&s.0),
        false,
        || Ok(smc.clone()),
        async |remote| {
            let window = Window::open(&s);
            let asked = unix_now();
            remote.asks(set(0, fixed(2500.0))).await.unwrap();
            let again = |window: &Window| window.state().and_then(|state| state.fans.first()?.again);
            remote.until("when", || again(&window).is_some()).await;
            assert!(window.sees(|state| state.fans[0].now == wire::Now::Refused && state.fans[1].again.is_none()));
            let at = again(&window).unwrap();
            assert!((asked + 59..=unix_now() + 61).contains(&at), "{at}");
            tokio::time::sleep(Duration::from_millis(1500)).await;
            assert_eq!(again(&window), Some(at), "it does not flicker");
            // Taken too often: until when.
            for _ in 0..keep::MAX_TAKES {
                remote.asks(set(0, Setting::Mac)).await.unwrap();
                let _ = remote.asks(set(0, fixed(2500.0))).await;
            }
            let there =
                |state: &wire::State| state.overruled == Some(Overruled::TakenTooOften) && state.until.is_some();
            remote.until("too often", || window.sees(there)).await;
        },
    );
    assert!(log.contains("taken too often"), "{log}");
}

#[test]
fn a_second_daemon_leaves_the_sockets_of_the_one_that_has_the_lock() {
    let s = Scratch::new();
    let smc = Arc::new(FakeSmc::m3_pro());
    let setup = setup(&s.0);
    let _lock = windows::lock(&setup.lease_dir, setup.owner).unwrap().unwrap();
    // As if of a daemon whose queue is full, which looks as if nobody listened.
    fs::write(s.run_dir("anemo.sock"), "").unwrap();
    fs::write(s.run_dir("control.sock"), "").unwrap();
    let (code, log) = s.run(|| Ok(smc.clone()), |_| false);
    assert_eq!(code, 1);
    assert!(log.contains("another daemon runs: ending"), "{log}");
    assert!(s.run_dir("anemo.sock").exists() && s.run_dir("control.sock").exists());
}

#[test]
fn the_fans_do_not_wait_for_the_socket_and_it_is_tried_again() {
    let s = Scratch::following(&[0]);
    let smc = Arc::new(FakeSmc::m3_pro());
    fs::create_dir(s.0.join("run")).unwrap();
    // It is known at once who may: only that the socket could not open has it try again.
    let owner = setup(&s.0).owner;
    let setup = Setup { user: Arc::new(move || Some(owner)), ..setup(&s.0) };
    // No lock can be had through a link.
    std::os::unix::fs::symlink("elsewhere", s.run_dir("daemon.lock")).unwrap();
    let (code, log) = s.scripted(
        setup,
        false,
        || Ok(smc.clone()),
        async |remote| {
            remote.says("fan 0: following", 1).await;
            remote.says("windows cannot reach it", 1).await;
            fs::remove_file(s.run_dir("daemon.lock")).unwrap();
            remote.asks(set(0, fixed(2500.0))).await.unwrap();
            remote.until("held", || held_at(&smc, 2500.0)).await;
        },
    );
    assert_eq!((code, modes(&smc)), (0, BACK), "{log}");
    assert!(log.contains("cannot make sure that it is the only daemon"), "{log}");
}

#[test]
fn who_may_control_the_fans_is_asked_for_again_and_holds_up_no_fan() {
    let s = Scratch::following(&[0]);
    let smc = Arc::new(FakeSmc::m3_pro());
    let asked = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let gate = Arc::new(Gate::default());
    gate.set(true);
    let second = Arc::new(Gate::default());
    second.set(true);
    let (theirs, shut, owner) = (asked.clone(), gate.clone(), setup(&s.0).owner);
    let shut_again = second.clone();
    let user = move || {
        shut.pass();
        // Not known at first.
        if theirs.fetch_add(1, Ordering::SeqCst) == 0 {
            return None;
        }
        shut_again.pass();
        Some(owner)
    };
    let setup = Setup { user: Arc::new(user), ..setup(&s.0) };
    let (code, log) = s.scripted(
        setup,
        false,
        || Ok(smc.clone()),
        async |remote| {
            remote.says("fan 0: following", 1).await;
            assert!(!s.run_dir("anemo.sock").exists());
            gate.set(false);
            let window = Window::open(&s);
            remote.until("root may already", || window.state().is_some()).await;
            second.set(false);
            remote.until("asked again", || asked.load(Ordering::SeqCst) >= 2).await;
            remote.asks(set(0, fixed(2500.0))).await.unwrap();
            remote.until("seen", || window.sees(|state| state.fans[0].setting == Some(fixed(2500.0)))).await;
        },
    );
    assert_eq!((code, modes(&smc)), (0, BACK), "{log}");
}

#[test]
fn the_status_says_at_what_speed_a_fan_is_held_and_since_when() {
    let s = Scratch::new();
    let smc = Arc::new(FakeSmc::m3_pro());
    s.scripted(
        setup(&s.0),
        false,
        || Ok(smc.clone()),
        async |remote| {
            for rpm in [2500.0, 2600.0] {
                remote.asks(set(0, fixed(rpm))).await.unwrap();
                let since = || utc(setup(&s.0).settings.read().unwrap().unwrap().fan(0).since.unwrap());
                let text = || fs::read_to_string(s.run_dir("status.toml")).unwrap_or_default();
                remote.until("the speed", || text().contains(&format!("held at its speed: {rpm} rpm, set "))).await;
                remote.until("since when", || text().contains(&since())).await;
                let status: Status = toml::from_str(&text()).unwrap();
                assert_eq!(status.has().follows, [0]);
            }
            assert_eq!(remote.said("held at its speed"), 1, "a drag is no news for the log");
        },
    );
}

#[test]
fn out_of_files_it_hands_the_fans_back_still() {
    let s = Scratch::following(&[0, 1]);
    let mut process = Process::new("/bin/sh");
    let itself = std::env::current_exe().unwrap();
    process.args(["-c", "ulimit -n 28 && exec \"$0\" --exact daemon::tests::the_daemon_in_a_process --nocapture"]);
    process.arg(itself).env(CHILD, s.0.as_os_str()).stdout(Stdio::null()).stderr(Stdio::piped());
    let child = Child(process.spawn().unwrap());
    let until = Instant::now() + NEVER;
    let wait_for = |what: &str, done: &dyn Fn() -> bool| {
        while !done() {
            assert!(Instant::now() < until, "never: {what}");
            thread::sleep(Duration::from_millis(5));
        }
    };
    wait_for("it follows", &|| follows(&s.0) && s.run_dir("anemo.sock").exists());
    // Each connection takes it two files.
    let hello = wire::FromWindow::Hello(wire::Hello::own()).to_line().unwrap();
    let mut windows = Vec::new();
    for _ in 0..30 {
        if let Ok(mut window) = std::os::unix::net::UnixStream::connect(s.run_dir("anemo.sock")) {
            let _ = writeln!(window, "{hello}");
            windows.push(window);
        }
        thread::sleep(Duration::from_millis(30));
    }
    thread::sleep(Duration::from_secs(1));
    child.signal("TERM");
    let (code, log) = child.end();
    assert_eq!(code, Some(40), "every fan is back: {log}");
    assert!(!s.run_dir("owned").exists(), "{log}");
}

#[test]
fn an_import_that_takes_one_fan_and_hands_back_another_moves_none_when_it_cannot_be_written() {
    use std::os::unix::fs::PermissionsExt as _;
    let s = Scratch::following(&[0]);
    let smc = Arc::new(FakeSmc::m3_pro());
    let (code, log) = s.scripted(
        setup(&s.0),
        false,
        || Ok(smc.clone()),
        async |remote| {
            remote.says("fan 0: following", 1).await;
            let dir = setup(&s.0).settings.path().parent().unwrap().to_path_buf();
            let mode = |mode| fs::set_permissions(&dir, fs::Permissions::from_mode(mode)).unwrap();
            let mut curves = Curves::default();
            curves.fan_mut(0).follow = false;
            curves.fan_mut(1).follow = true;
            mode(0o555);
            let answer = remote.asks(wire::Request::Import(curves.clone())).await;
            tokio::time::sleep(Duration::from_millis(200)).await;
            let there = modes(&smc);
            mode(0o755);
            assert_eq!((answer, there), (Err(wire::Refusal::NotSaved), [Some(1), Some(0), Some(0)]));
            remote.asks(wire::Request::Import(curves)).await.unwrap();
            remote.says("fan 1: following", 1).await;
            assert_eq!(modes(&smc), [Some(0), Some(1), Some(0)]);
        },
    );
    assert_eq!((code, modes(&smc)), (0, BACK), "{log}");
}

#[test]
fn what_the_device_said_last_counts_as_a_session_ends() {
    let s = Scratch::new();
    fs::create_dir(s.0.join("run")).unwrap();
    let (out, messages) = mpsc::channel(8);
    let (commands, _inbox) = std_mpsc::channel();
    let kept = ControlStatus { kept_at_max: true, fixed: vec![(0, 1400.0)], ..ControlStatus::default() };
    out.try_send(Message::Control(kept)).unwrap();
    out.try_send(Message::Control(ControlStatus::default())).unwrap();
    let running = Running { commands, thread: Some(thread::spawn(|| true)), pulse: Arc::default() };
    let refollow = Refollow::new(Vec::<(u8, Want)>::new(), Instant::now());
    let mut session = Session { running, messages, refollow, told: Settings::default(), told_at: None };
    let mut files = Files::new(&s.0.join("run"));
    assert!(session.end(&mut files, &mut Log::new(|_| {})));
    assert!(files.at_max && s.run_dir("at-max").exists());
}

#[test]
fn that_a_fan_stays_at_its_maximum_is_noted_again_when_it_could_not_be() {
    let s = Scratch::new();
    let run = s.0.join("run");
    let mut files = Files::new(&run);
    let mut log = Log::new(|_| {});
    // Something is in its way.
    fs::create_dir_all(run.join("at-max/in the way")).unwrap();
    files.keep_at_max(&ControlStatus { kept_at_max: true, fixed: vec![(0, 1400.0)], ..Default::default() }, &mut log);
    assert!(files.at_max && !run.join("at-max").is_file());
    fs::remove_dir_all(run.join("at-max")).unwrap();
    files.keep_at_max(&ControlStatus::default(), &mut log);
    assert!(!run.join("at-max").exists(), "not at every reading");
    files.at_max_note = Some(tokio::time::Instant::now());
    files.keep_at_max(&ControlStatus::default(), &mut log);
    assert!(run.join("at-max").is_file());
}

#[test]
fn a_fan_that_failed_while_another_is_held_is_tried_once_when_its_mode_is_set() {
    let s = Scratch::following(&[0]);
    let smc = Arc::new(FakeSmc::m3_pro());
    smc.refuse("F1Md", 0x86);
    let (code, log) = s.scripted(
        setup(&s.0),
        false,
        || Ok(smc.clone()),
        async |remote| {
            remote.says("fan 0: following", 1).await;
            remote.asks(set(1, fixed(2500.0))).await.unwrap();
            remote.says("fan 1: with the Mac: the SMC refused", 1).await;
            smc.allow("F1Md");
            // A drag is no reason to, a mode is, the same one too.
            remote.asks(set(1, fixed(2600.0))).await.unwrap();
            tokio::time::sleep(Duration::from_millis(200)).await;
            assert_eq!(modes(&smc), [Some(1), Some(0), Some(0)]);
            remote.asks(set(1, fixed(2600.0))).await.unwrap();
            remote.until("held", || smc.flt_of("F1Tg") == Some(2600.0) && smc.u8_of("F1Md") == Some(1)).await;
        },
    );
    assert_eq!((code, modes(&smc)), (0, BACK), "{log}");
}

#[test]
fn a_user_who_no_longer_may_has_the_windows_closed_but_not_for_a_moment_of_doubt() {
    let s = Scratch::following(&[0]);
    let smc = Arc::new(FakeSmc::m3_pro());
    let owner = setup(&s.0).owner;
    let answers = Arc::new(Mutex::new((Some(owner), 0, 0)));
    let theirs = answers.clone();
    let user = move || {
        let mut answers = theirs.lock().unwrap();
        answers.1 += 1;
        if answers.2 > 0 {
            answers.2 -= 1;
            return None;
        }
        answers.0
    };
    let setup = Setup { user: Arc::new(user), user_every: Duration::from_millis(100), ..setup(&s.0) };
    let (code, log) = s.scripted(
        setup,
        false,
        || Ok(smc.clone()),
        async |remote| {
            let window = Window::open(&s);
            remote.until("connected", || window.state().is_some()).await;
            let cut = || window.told.lock().unwrap().2;
            let looks = async |more: i32| {
                let from = answers.lock().unwrap().1;
                remote.until("looked at", || answers.lock().unwrap().1 >= from + more).await;
            };
            looks(5).await;
            assert_eq!(cut(), 0, "nothing changes while it is the same");
            // So many times and no more, however late this looks again.
            answers.lock().unwrap().2 = 2;
            looks(6).await;
            assert_eq!(cut(), 0, "two doubts");
            answers.lock().unwrap().0 = None;
            remote.until("closed", || cut() == 1).await;
            // Here root is the same user, and connects again.
            remote.until("root still may", || window.state().is_some()).await;
            assert_eq!(smc.u8_of("F0Md"), Some(1), "no fan depends on it");
        },
    );
    assert_eq!((code, modes(&smc)), (0, BACK), "{log}");
}

#[test]
fn windows_see_what_becomes_of_a_request_before_the_next_reading() {
    let s = Scratch::following(&[0]);
    let smc = Arc::new(FakeSmc::m3_pro());
    // Far longer than a slow machine takes to answer.
    let interval = Duration::from_secs(15);
    let setup = Setup { interval, ..setup(&s.0) };
    let (code, log) = s.scripted(
        setup,
        false,
        || Ok(smc.clone()),
        async |remote| {
            let window = Window::open(&s);
            let held = |fan: usize| window.sees(|state| state.fans[fan].now == wire::Now::Held);
            // Just after a reading, so the next is far.
            remote.says("fan 0: with the Mac", 1).await;
            remote.until("held", || held(0)).await;
            let asked = Instant::now();
            remote.asks(set(1, fixed(2500.0))).await.unwrap();
            remote.until("held", || held(1)).await;
            assert!(asked.elapsed() < interval / 2, "{:?}", asked.elapsed());
        },
    );
    assert_eq!((code, modes(&smc)), (0, BACK), "{log}");
}

#[test]
fn settings_that_read_only_later_are_followed_then_by_themselves_or_with_a_request() {
    use std::os::unix::fs::PermissionsExt as _;
    for asked in [false, true] {
        let s = Scratch::new();
        let smc = Arc::new(FakeSmc::m3_pro());
        s.scripted(
            setup(&s.0),
            false,
            || Ok(smc.clone()),
            async |remote| {
                remote.asks(set(0, fixed(2500.0))).await.unwrap();
            },
        );
        let path = setup(&s.0).settings.path();
        let allow = |mode| fs::set_permissions(&path, fs::Permissions::from_mode(mode)).unwrap();
        allow(0o666);
        let before = smc.writes().len();
        let (code, log) = s.scripted(
            setup(&s.0),
            false,
            || Ok(smc.clone()),
            async |remote| {
                let window = Window::open(&s);
                remote.until("not known", || window.sees(overruled(Overruled::BadSettings))).await;
                remote.says("\nidle\n", 1).await;
                assert_eq!(smc.writes().len(), before);
                allow(0o644);
                if asked {
                    // What is asked for changes nothing, and has them read all the same.
                    remote.asks(set(1, Setting::Mac)).await.unwrap();
                } else {
                    tokio::time::pause();
                }
                remote.until("held", || held_at(&smc, 2500.0)).await;
                remote.until("known", || window.sees(|state| state.overruled.is_none())).await;
            },
        );
        assert_eq!((code, modes(&smc)), (0, BACK), "{log}");
        assert!(!path.with_extension("toml.unreadable").exists());
    }
}

#[test]
fn as_the_user_becomes_known_no_window_is_cut_off_and_no_request_is_lost() {
    let s = Scratch::new();
    let smc = Arc::new(FakeSmc::m3_pro());
    let owner = setup(&s.0).owner;
    let known = Arc::new(AtomicBool::new(false));
    let looks = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let (theirs, looked) = (known.clone(), looks.clone());
    let user = move || {
        let found = theirs.load(Ordering::SeqCst).then_some(owner);
        looked.fetch_add(usize::from(found.is_some()), Ordering::SeqCst);
        found
    };
    let setup = Setup { user: Arc::new(user), user_every: Duration::from_millis(100), ..setup(&s.0) };
    let (code, log) = s.scripted(
        setup,
        false,
        || Ok(smc.clone()),
        async |remote| {
            let window = Window::open(&s);
            remote.until("connected", || window.state().is_some()).await;
            known.store(true, Ordering::SeqCst);
            // One after another across that moment, and well after it.
            while looks.load(Ordering::SeqCst) < 4 {
                assert!(remote.asks(set(0, Setting::Mac)).await.is_ok());
            }
            assert_eq!(window.told.lock().unwrap().2, 0, "cut off");
        },
    );
    assert_eq!(code, 0, "{log}");
}

#[test]
fn when_another_user_may_the_windows_of_the_one_before_are_closed() {
    let s = Scratch::following(&[0]);
    let smc = Arc::new(FakeSmc::m3_pro());
    let owner = setup(&s.0).owner;
    let may = Arc::new(Mutex::new(owner));
    let theirs = may.clone();
    let user = Arc::new(move || Some(*theirs.lock().unwrap()));
    let setup = Setup { user, user_every: Duration::from_millis(100), ..setup(&s.0) };
    let (code, log) = s.scripted(
        setup,
        false,
        || Ok(smc.clone()),
        async |remote| {
            let window = Window::open(&s);
            remote.until("connected", || window.state().is_some()).await;
            *may.lock().unwrap() = owner + 1;
            remote.until("closed", || window.told.lock().unwrap().2 == 1).await;
            assert_eq!(smc.u8_of("F0Md"), Some(1), "no fan depends on it");
        },
    );
    assert_eq!((code, modes(&smc)), (0, BACK), "{log}");
}

#[test]
fn a_fan_that_waits_does_so_in_a_new_session_too_and_is_taken_when_its_time_is_over() {
    let s = Scratch::following(&[1]);
    let smc = Arc::new(FakeSmc::m3_pro());
    let (code, log) = s.scripted(
        setup(&s.0),
        false,
        || Ok(smc.clone()),
        async |remote| {
            remote.says("fan 1: following", 1).await;
            for _ in 0..keep::MAX_TAKES {
                remote.asks(set(0, fixed(2500.0))).await.unwrap();
                remote.asks(set(0, Setting::Mac)).await.unwrap();
            }
            let waits_from = tokio::time::Instant::now();
            assert_eq!(remote.asks(set(0, fixed(2500.0))).await, Err(wire::Refusal::NotYet));
            // An older anemo with a screen comes and goes, and three seconds of the time are left then.
            let (go, may_go) = std_mpsc::channel();
            let anemo = an_anemo(&s, move |held| {
                may_go.recv().unwrap();
                drop(held);
            });
            remote.says("standing aside", 1).await;
            tokio::time::pause();
            let left = Duration::from_secs(3);
            tokio::time::advance(keep::TAKES_WITHIN - waits_from.elapsed() - left).await;
            tokio::time::resume();
            let began = Instant::now();
            go.send(()).unwrap();
            remote.says("fan 1: following", 2).await;
            remote.until("held", || held_at(&smc, 2500.0)).await;
            let took = began.elapsed();
            assert!(took > left / 2, "{took:?}");
            anemo.join().unwrap();
        },
    );
    assert_eq!((code, modes(&smc)), (0, BACK), "{log}");
}
