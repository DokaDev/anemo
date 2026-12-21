use std::cell::RefCell;
use std::os::unix::fs::MetadataExt as _;
use std::process::{Command as Process, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};

use anemo_core::curve::Preset;
use anemo_core::smc::fake::FakeSmc;
use anemo_core::smc::{Key, KeyInfo};

use super::*;
use crate::config::{Curves, FanCurve};

/// A folder that stands for the whole Mac, and goes when this is dropped.
struct Scratch(PathBuf);

impl Scratch {
    fn new(name: &str) -> Scratch {
        let top = std::env::temp_dir().join(format!("anemo-d-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&top);
        fs::create_dir_all(top.join("Support")).unwrap();
        Scratch(top)
    }

    /// With curves for these fans, all to be followed.
    fn following(name: &str, fans: &[u8]) -> Scratch {
        let s = Scratch::new(name);
        s.write(fans, true);
        s
    }

    fn write(&self, fans: &[u8], follow: bool) {
        let fan = FanCurve { follow, ..FanCurve::default() };
        let curves = Curves { fans: fans.iter().map(|i| (*i, fan.clone())).collect() };
        setup(&self.0).curves.write(&curves).unwrap();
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
            let until = Instant::now() + Duration::from_secs(20);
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
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn setup(top: &Path) -> Setup {
    let owner = fs::metadata(top).unwrap().uid();
    Setup {
        lease_dir: top.join("run"),
        owner,
        boot: Some("boot".into()),
        curves: Place::below(top, owner),
        lock_every: Duration::from_millis(20),
        retry_first: Duration::from_millis(20),
        soon: Duration::from_millis(20),
        interval: Duration::from_millis(20),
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
    let s = Scratch::following("follows", &[0, 1]);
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
    let s = Scratch::following("just-back", &[0, 1]);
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
fn one_followed(name: &str, other: Preset) -> (Scratch, Arc<FakeSmc>) {
    let s = Scratch::new(name);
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
        let (s, smc) = one_followed(&format!("along-{other:?}"), other);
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
        assert_eq!(status.has(), [0, 1]);
    }
    assert!(targets[0] < *targets.last().unwrap(), "each on the curve in the file: {targets:?}");
}

#[test]
fn it_steps_aside_with_a_fan_that_goes_along_and_a_killed_anemos_is_handed_back() {
    let (s, smc) = one_followed("along-aside", Preset::Balanced);
    let mut anemo = None;
    let mut done = false;
    let (code, log) = s.run(
        || Ok(smc.clone()),
        |log| {
            if anemo.is_none() && log.contains(ALONG) {
                let (smc, top) = (smc.clone(), s.0.clone());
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
    let (s, smc) = one_followed("along-refused", Preset::Balanced);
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
    assert_eq!(toml::from_str::<Status>(&status).unwrap().has(), [0]);
}

#[test]
fn only_a_curve_that_is_to_be_followed_is() {
    let s = Scratch::following("one", &[1]);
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
    for (i, (why, write)) in writers.into_iter().enumerate() {
        let s = Scratch::new(&format!("idle-{i}"));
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
    let s = Scratch::new("killed");
    let smc = killed(&s);
    let (code, log) = s.run(|| Ok(smc.clone()), |log| log.contains("there is no "));
    assert_eq!((code, modes(&smc)), (0, BACK), "{log}");
    assert!(log.contains("left its mark"));
    assert!(!s.run_dir("owned").exists());
}

#[test]
fn a_stuck_fan_is_tried_on_with_no_curve_to_follow_and_then_it_idles() {
    let s = Scratch::new("stuck");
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
    let s = Scratch::following("waits", &[0, 1]);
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
    let s = Scratch::following("fanless", &[0]);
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
    let s = Scratch::following("retries", &[0]);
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
    let s = Scratch::following("blind", &[0, 1]);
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
    let s = Scratch::following("busy", &[0, 1]);
    let smc = Arc::new(FakeSmc::m3_pro());
    smc.set_u8("F0Md", 1);
    let (code, log) = s.run(|| Ok(smc.clone()), |log| log.contains("fan 1: following"));
    assert_eq!((code, modes(&smc)), (0, [Some(1), Some(0), Some(0)]));
    assert!(log.contains("fan 0: held elsewhere, left alone"), "{log}");
    assert!(smc.writes().iter().all(|(key, _)| !key.starts_with("F0")));
}

#[test]
fn starts_that_end_badly_too_often_leave_the_fans_to_the_mac() {
    let s = Scratch::following("crashes", &[0]);
    let smc = killed(&s);
    let recent = format!("{}\n", unix_now() - 5).repeat(MAX_CRASHES);
    fs::write(s.run_dir("starts"), &recent).unwrap();
    let (code, log) = s.run(|| Ok(smc.clone()), |log| log.contains("ended badly too often"));
    assert_eq!((code, modes(&smc)), (0, BACK), "what the last one held is handed back still: {log}");
    assert!(!log.contains("following its curve"));
    // Ended by hand: it starts afresh.
    assert!(!s.run_dir("starts").exists());
    let (_, log) = s.run(|| Ok(smc.clone()), |log| log.contains("fan 0: following"));
    assert!(!log.contains("too often"));
}

#[test]
fn only_starts_lately_count_and_none_from_a_clock_since_set_back() {
    let s = Scratch::new("starts");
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

/// launchd kills it 30 s after telling it to end, as the plan has it.
const EXIT_TIMEOUT: Duration = Duration::from_secs(30);

#[test]
fn told_to_end_while_every_fan_refuses_it_is_done_long_before_launchd_kills_it() {
    let s = Scratch::following("refusing", &[0, 1]);
    let smc = Arc::new(FakeSmc::m3_pro());
    let mut told = Instant::now();
    let (code, log) = s.run(
        || Ok(smc.clone()),
        |log| {
            let follows = log.matches("following its curve").count() == 2;
            if follows {
                smc.refuse("F0Md", 0x86);
                smc.refuse("F1Md", 0x86);
                told = Instant::now();
            }
            follows
        },
    );
    assert_eq!(code, 1, "launchd starts it again, to go on");
    assert!(told.elapsed() < EXIT_TIMEOUT / 3, "{:?}", told.elapsed());
    assert!(log.contains("not every fan went back"));
    assert!(s.run_dir("owned").exists() && s.run_dir("starts").exists() && !s.run_dir("status.toml").exists());
    assert_eq!((smc.flt_of("F0Tg"), smc.flt_of("F1Tg")), (Some(5349.0), Some(5777.0)), "left fast");
}

#[test]
fn told_to_end_while_it_recovers_and_every_key_refuses_it_is_done_in_time_too() {
    let s = Scratch::following("recovering", &[0, 1]);
    let smc = killed(&s);
    for key in ["F0Md", "F1Md", "Ftst"] {
        smc.refuse(key, 0x86);
    }
    let began = Instant::now();
    let (code, log) = s.run(|| Ok(smc.clone()), |_| true);
    assert_eq!(code, 1, "{log}");
    assert!(began.elapsed() < EXIT_TIMEOUT * 2 / 3, "{:?}", began.elapsed());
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
    let s = Scratch::following("panic", &[0, 1]);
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
        process.args(["--exact", "daemon::tests::the_daemon_in_a_process", "--nocapture"]).env(CHILD, &s.0);
        process.envs(what.map(|what| (what, "1")));
        Child(process.stdout(Stdio::null()).stderr(Stdio::piped()).spawn().unwrap())
    }

    /// The daemon in `s`, both fans following.
    fn start(s: &Scratch, hangs: bool) -> Child {
        let child = Child::spawn(s, hangs.then_some(HANGS));
        let until = Instant::now() + Duration::from_secs(20);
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
        let until = Instant::now() + Duration::from_secs(30);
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
        let s = Scratch::following(&format!("signal-{signal}"), &[0, 1]);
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
    let s = Scratch::following("early", &[0, 1]);
    let (code, log) = Child::spawn(&s, Some(ENDS)).end();
    assert_eq!(code, Some(40), "{log}");
    assert!(log.contains("SIGTERM: ") && !s.run_dir("owned").exists(), "{log}");
}

#[test]
fn a_daemon_that_hangs_ends_itself_for_launchd_to_start_anew() {
    let s = Scratch::following("hangs", &[0, 1]);
    let (code, log) = Child::start(&s, true).end();
    assert_eq!(code, Some(STUCK), "{log}");
    assert!(log.contains("it hung, and every fan was handed back"), "{log}");
    assert!(s.run_dir("owned").exists() && s.run_dir("starts").exists());
    assert!(!s.run_dir("hangs").exists(), "a fan was held: nothing may hold up the next");
}

#[test]
fn a_daemon_that_was_stopped_for_long_is_not_taken_for_one_that_hangs() {
    let s = Scratch::following("stopped", &[0, 1]);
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
    Setup { lease_dir: test.lease_dir, owner: test.owner, curves: test.curves, ..Setup::system(test.boot) }
}

#[test]
fn while_a_killed_anemos_fans_may_be_held_it_tries_every_few_seconds() {
    let s = Scratch::following("soon", &[0, 1]);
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
    let s = Scratch::following("later", &[0, 1]);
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
    let s = Scratch::following("uncounted", &[0]);
    let smc = killed(&s);
    smc.set_u8("FNum", 0);
    let (code, log) = s.run(|| Ok(smc.clone()), |_| false);
    assert_eq!((code, modes(&smc)), (0, BACK), "{log}");
    assert!(!s.run_dir("owned").exists() && log.contains("no fans"));
}

#[test]
fn a_fan_that_does_not_read_as_it_starts_is_tried_again() {
    for (name, missing) in [("unread-1", &["F0Ac"][..]), ("unread-2", &["F0Ac", "F1Ac"]), ("unread-3", &["F0Mx"])] {
        let s = Scratch::following(name, &[0, 1]);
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
    let s = Scratch::following("never", &[0, 1]);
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
    let s = Scratch::following("seventh", &[7]);
    let smc = Arc::new(FakeSmc::m3_pro());
    let (code, log) = s.run(|| Ok(smc.clone()), |log| log.contains("idle") && s.acquire().is_ok());
    assert_eq!(code, 0);
    assert!(log.contains("this Mac has no fan 7"), "{log}");
}

#[test]
fn while_idle_it_hands_back_what_an_anemo_killed_meanwhile_held_and_idles_on() {
    let s = Scratch::new("meanwhile");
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
    let s = Scratch::new("no-mark");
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
    let s = Scratch::new("left");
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
    let s = Scratch::following("long", &[0, 1]);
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
    let s = Scratch::following("both", &[0, 1]);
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
const LOOK: Duration = Duration::from_millis(200);

#[test]
fn a_hang_while_it_follows_has_the_fans_handed_back_and_the_marker_stay() {
    for hangs_on_write in [false, true] {
        let s = Scratch::following(&format!("hang-{hangs_on_write}"), &[0, 1]);
        let smc = Arc::new(FakeSmc::m3_pro());
        let (writes, reads) = (Arc::new(Gate::default()), Arc::new(Gate::default()));
        let setup = setup(&s.0);
        let (pulse, owner) = (setup.pulse.clone(), setup.owner);
        let rescued = Arc::new(AtomicBool::new(false));
        let stuck = {
            let (pulse, dir, theirs, rescued) = (pulse.clone(), setup.lease_dir.clone(), smc.clone(), rescued.clone());
            let (smc, writes, reads) = (smc.clone(), writes.clone(), reads.clone());
            move || {
                let (rescue, _lock) =
                    watchdog::rescue(&pulse, (&dir, owner, None), move || Ok(theirs), Duration::from_secs(10));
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
    let s = Scratch::following("slow", &[0, 1]);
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
    let s = Scratch::new("session");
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
    let s = Scratch::following("hung", &[0, 1]);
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
    let s = Scratch::following("own", &[0, 1]);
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
        let until = Instant::now() + Duration::from_secs(10);
        while !aside::runs(&setup.lease_dir, setup.owner) {
            assert!(Instant::now() < until, "no daemon listens");
            thread::sleep(Duration::from_millis(5));
        }
        match aside::ask(&setup.lease_dir, setup.owner, Duration::from_secs(10), || {}) {
            aside::Asked::Aside(held) => with(held),
            other => panic!("{other:?}"),
        }
    })
}

#[test]
fn it_steps_aside_for_an_anemo_and_goes_on_with_the_curves_that_one_left() {
    let s = Scratch::following("aside", &[0, 1]);
    let smc = Arc::new(FakeSmc::m3_pro());
    let mut anemo = None;
    let mut done = false;
    let (code, log) = s.run(
        || Ok(smc.clone()),
        |log| {
            if anemo.is_none() && log.matches("following its curve").count() == 2 {
                let (smc, top) = (smc.clone(), s.0.clone());
                anemo = Some(an_anemo(&s, move |held| {
                    let setup = setup(&top);
                    assert_eq!(modes(&smc), BACK, "handed back by the time it answers");
                    let taken = Lease::take(&smc, &setup.lease_dir, setup.owner, setup.boot, |_| panic!("no mark"));
                    let lease = taken.unwrap().lease;
                    assert!(fs::read_to_string(top.join("run/status.toml")).unwrap().contains("state = \"aside\""));
                    let written = smc.writes().len();
                    thread::sleep(Duration::from_millis(300));
                    assert_eq!(smc.writes().len(), written, "and nothing is written while it is aside");
                    // Fan 0 is the Mac's from now on.
                    let mut curves = Curves::default();
                    curves.fan_mut(1).follow = true;
                    setup.curves.write(&curves).unwrap();
                    drop(lease);
                    drop(held);
                    written
                }));
            }
            done |= anemo.as_ref().is_some_and(JoinHandle::is_finished);
            done && log.matches("fan 1: following").count() == 2
        },
    );
    let written = anemo.unwrap().join().unwrap();
    assert_eq!((code, modes(&smc)), (0, BACK), "{log}");
    assert!(smc.writes()[written..].iter().all(|(key, _)| !key.starts_with("F0")), "taken off its curve: {log}");
    assert!(log.contains("standing aside") && log.contains("it ended: going on"));
}

#[test]
fn whatever_it_does_it_steps_aside_and_afterwards_reads_the_curves_anew() {
    // Idle; waiting for another's lease; waiting to try again.
    for state in ["idle", "waits", "retries"] {
        let s = Scratch::new(&format!("a-{state}"));
        let smc = Arc::new(FakeSmc::m3_pro());
        let mut lease = None;
        match state {
            "idle" => {}
            "waits" => lease = Some(s.acquire().unwrap()),
            _ => {}
        }
        let broken = Arc::new(AtomicBool::new(state == "retries"));
        let setup = Setup { retry_first: Duration::from_secs(600), ..setup(&s.0) };
        let (mut anemo, mut lease) = (None, lease);
        let (smc2, broken2) = (smc.clone(), broken.clone());
        let open = move || if broken2.load(Ordering::SeqCst) { Err(SmcError::NoService) } else { Ok(smc2.clone()) };
        let (code, log) = s.run_as(setup, false, open, |log| {
            let there = ["\nidle\n", "waiting until it ends", "trying again"].iter().any(|words| log.contains(words));
            if anemo.is_none() && there {
                lease = None;
                broken.store(false, Ordering::SeqCst);
                let top = s.0.clone();
                anemo = Some(an_anemo(&s, move |held| {
                    let mut curves = Curves::default();
                    curves.fan_mut(0).follow = true;
                    self::setup(&top).curves.write(&curves).unwrap();
                    drop(held);
                }));
            }
            log.contains("fan 0: following")
        });
        anemo.unwrap().join().unwrap();
        assert_eq!((code, modes(&smc)), (0, BACK), "{state}: {log}");
    }
}

#[test]
fn an_anemo_killed_while_it_is_aside_has_its_fans_handed_back() {
    let s = Scratch::following("a-killed", &[1]);
    let smc = Arc::new(FakeSmc::m3_pro());
    let mut anemo = None;
    let (code, log) = s.run(
        || Ok(smc.clone()),
        |log| {
            if anemo.is_none() && log.contains("fan 1: following") {
                let (smc, top) = (smc.clone(), s.0.clone());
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
    let s = Scratch::following("a-stuck", &[0]);
    let smc = Arc::new(FakeSmc::m3_pro());
    let mut anemo = None;
    let (code, log) = s.run(
        || Ok(smc.clone()),
        |log| {
            if anemo.is_none() && log.contains("fan 0: following") {
                smc.refuse("F0Md", 0x86);
                let (smc, top) = (smc.clone(), s.0.clone());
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
    let s = Scratch::following("a-two", &[0]);
    let smc = Arc::new(FakeSmc::m3_pro());
    let mut anemos: Option<JoinHandle<Instant>> = None;
    let (code, log) = s.run(
        || Ok(smc.clone()),
        |log| {
            if anemos.is_none() && log.contains("fan 0: following") {
                let top = s.0.clone();
                anemos = Some(an_anemo(&s, move |first| {
                    let setup = setup(&top);
                    let second = aside::ask(&setup.lease_dir, setup.owner, Duration::from_secs(10), || {});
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
    let s = Scratch::following("a-second", &[0]);
    let smc = Arc::new(FakeSmc::m3_pro());
    let mut second = None;
    let (code, _) = s.run(
        || Ok(smc.clone()),
        |log| {
            if second.is_none() && log.contains("fan 0: following") {
                let (smc, top) = (smc.clone(), s.0.clone());
                second = Some(thread::spawn(move || {
                    let mut said = String::new();
                    let mut log = Log::new(|line| said.push_str(line));
                    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
                    let code =
                        runtime.block_on(run(&setup(&top), || Ok(smc.clone()), &mut log, std::future::pending()));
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
    let _held = aside::ask(&setup.lease_dir, setup.owner, Duration::from_secs(10), || {});
    Lease::acquire(&setup.lease_dir, setup.owner, setup.boot)
        .map(|mut lease| {
            lease.mark().unwrap();
            fs::write(top.join("aside"), "").unwrap();
            thread::sleep(Duration::from_secs(60));
        })
        .unwrap();
}

#[test]
fn killing_the_anemo_has_the_daemon_go_on() {
    let s = Scratch::following("a-kill9", &[0, 1]);
    let daemon = Child::start(&s, false);
    let mut process = Process::new(std::env::current_exe().unwrap());
    process.args(["--exact", "daemon::tests::an_anemo_in_a_process"]).env(ANEMO, &s.0).stdout(Stdio::null());
    let anemo = Child(process.stderr(Stdio::null()).spawn().unwrap());
    let until = Instant::now() + Duration::from_secs(20);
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
    let s = Scratch::new("moment");
    let setup = setup(&s.0);
    assert!(none_left(&setup), "no mark");
    let mut lease = s.acquire().unwrap();
    lease.mark().unwrap();
    assert!(none_left(&setup), "one that lives hands its fans back itself");
    let child = thread::spawn(move || {
        thread::sleep(Duration::from_millis(60));
        drop(lease);
    });
    assert!(!none_left(&setup));
    child.join().unwrap();
}
