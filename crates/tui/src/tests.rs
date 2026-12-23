mod folder;

use std::fs;
use std::os::unix::fs::MetadataExt as _;
use std::path::Path;
use std::process::{Command as Process, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use anemo_core::control::{Controller, FanControl, Request};
use anemo_core::sample::Sampler;
use anemo_core::smc::fake::FakeSmc;
use anemo_core::smc::{Key, KeyInfo, SmcError, SmcIo};
use crossterm::Command;

use super::app::Daemons;
use super::daemon::aside::{Ask, Link, Server};
use super::device::{self, Device, Message};
use super::elevate::{Screen, Step, step};
use super::signals::Told;
use super::{
    App, DAEMON_EVERY, Found, Lease, MouseOff, MouseOn, OTHER_ANEMO_EVERY, Other, Others, Parsed, ReadOnly, Refused,
    allowed, config, give_back_mouse, in_the_way, lease, restore_whole, restore_with, signals, start, started,
};
use super::{Asked, Reach, There, apply_over_socket, before_windows, is_remote, listens, restore_by_daemon};
use super::{daemon, fans_for_a_daemon, other_version, others_in_the_way, stop_daemon, who_else};
use crate::config::{Curves, FanCurve};
use crate::daemon::install::Launchd;
use crate::daemon::remote::server::{Server as Windows, Who};
use crate::daemon::remote::wire::{Answer, Refusal, Request as Wire};
pub(crate) use folder::Folder;

fn ansi(command: impl Command) -> String {
    let mut out = String::new();
    command.write_ansi(&mut out).unwrap();
    out
}

#[test]
fn the_mouse_is_asked_for_presses_and_drags_only() {
    // Normal and button-event tracking in SGR form; not any-event tracking (1003), which would
    // report every move of the pointer.
    assert_eq!(ansi(MouseOn), "\x1b[?1000h\x1b[?1002h\x1b[?1006h");
}

#[test]
fn giving_the_mouse_back_stops_every_report_anything_asked_for() {
    let off = ansi(MouseOff);
    for mode in ["1000", "1002", "1003", "1006", "1015"] {
        assert!(off.contains(&format!("\x1b[?{mode}l")), "{mode} stays on: {off:?}");
    }
    let mut written = Vec::new();
    give_back_mouse(&mut written).unwrap();
    assert_eq!(String::from_utf8(written).unwrap(), off);
}

/// A sampler on an M3 Pro whose fan 0 reads manual, as a killed anemo or another app leaves it.
fn one_manual() -> Sampler<FakeSmc> {
    let smc = FakeSmc::m3_pro();
    smc.set_u8("F0Md", 1);
    Sampler::discover(smc).unwrap()
}

/// To no daemon.
fn no_link() -> Link {
    Link::new(Path::new("/nonexistent"), 0)
}

#[test]
fn only_an_anemo_that_controls_or_may_yet_keeps_the_daemon_aside() {
    // Whether a CPU temperature reads, why it gets no lease, and whether the daemon stays aside.
    type Why = fn() -> Refused;
    let unusable: Why = || Refused::Unusable(std::io::Error::other("no"));
    let cases: [(bool, Option<Why>, bool); 4] =
        [(true, None, true), (false, None, false), (true, Some(|| Refused::Busy), true), (true, Some(unusable), false)];
    for (n, (reads, refused, stays)) in cases.into_iter().enumerate() {
        let root = Folder::new();
        let owner = fs::metadata(&root).unwrap().uid();
        let dir = root.join("run");
        let (tell, mut asks) = tokio::sync::mpsc::unbounded_channel();
        let _server = Server::start(&dir, owner, tell).unwrap();
        let daemon = std::thread::spawn(move || {
            let Some(Ask::Aside { done, .. }) = asks.blocking_recv() else { panic!("nothing was asked") };
            done.send(()).unwrap();
            asks
        });
        let link = Link::new(&dir, owner);
        assert_eq!(link.ask(Duration::from_secs(60), || {}), None);
        let mut asks = daemon.join().unwrap();
        let smc = FakeSmc::m3_pro();
        if !reads {
            ["Tp0a", "Tp0b", "Tp0c", "Te05", "Te0H"].iter().for_each(|key| smc.set_flt(key, -3.1));
        }
        let mut sampler = Sampler::discover(smc).unwrap();
        let (_, control, _lease) = start(&mut sampler, Ok(()), &link, |smc| {
            refused.map_or_else(|| Lease::take(smc, &dir, owner, None, |_| {}), |why| Err(why()))
        });
        assert_eq!(control.is_ok(), reads && refused.is_none(), "case {n}");
        // The daemon hears of it on another thread.
        let until = Instant::now() + Duration::from_millis(if stays { 100 } else { 60_000 });
        let mut gone = false;
        while !gone && Instant::now() < until {
            gone = matches!(asks.try_recv(), Ok(Ask::Gone { .. }));
            std::thread::sleep(Duration::from_millis(2));
        }
        assert_eq!(gone, !stays, "case {n}");
    }
}

#[test]
fn when_only_reading_no_lease_is_taken_and_nothing_written() {
    let mut sampler = one_manual();
    let (first, control, lease) = start(&mut sampler, Err(ReadOnly::View), &no_link(), |_| {
        panic!("a lease was asked for though anemo only reads")
    });
    assert_eq!(first.fans.len(), 2);
    assert_eq!(control.err(), Some(ReadOnly::View));
    assert!(lease.is_none());
    assert!(sampler.smc().writes().is_empty());
}

#[test]
fn a_mac_without_fans_takes_no_lease() {
    let smc = FakeSmc::new();
    smc.set_u8("FNum", 0);
    smc.set_flt("Tp0a", 50.0);
    let mut sampler = Sampler::discover(smc).unwrap();
    let (_, control, lease) = start(&mut sampler, Ok(()), &no_link(), |_| panic!("a lease was asked for without fans"));
    assert!(control.is_ok(), "as before: not read-only, with no fan to control");
    assert!(lease.is_none());
}

#[test]
fn a_refused_lease_leaves_anemo_reading_only() {
    let mut sampler = one_manual();
    let (first, control, lease) = start(&mut sampler, Ok(()), &no_link(), |_| Err(Refused::Busy));
    assert_eq!(first.fans.len(), 2, "it still reads");
    assert_eq!(control.err(), Some(ReadOnly::OtherAnemo));
    assert!(lease.is_none());
    assert!(sampler.smc().writes().is_empty());
}

#[test]
fn a_fan_a_killed_anemo_held_can_be_controlled_again() {
    let root = Folder::new();
    let owner = fs::metadata(&root).unwrap().uid();
    let dir = root.join("anemo");
    Lease::acquire(&dir, owner, None).unwrap().mark().unwrap();
    let mut sampler = one_manual();
    let (_, control, lease) =
        start(&mut sampler, Ok(()), &no_link(), |smc| Lease::take(smc, &dir, owner, None, |_| {}));
    assert!(lease.is_some());
    assert_eq!(sampler.smc().u8_of("F0Md"), Some(0));
    let mut control = control.ok().unwrap();
    control.request(sampler.smc(), Request::Hold { fan: 0, rpm: 2000.0 }, Instant::now());
    assert_eq!(control.status().fan(0), Some(FanControl::Held { target: 2000.0 }), "not another app's");
}

#[test]
fn restore_hands_back_under_the_lease_and_removes_the_marker_only_once_all_are() {
    let root = Folder::new();
    let owner = fs::metadata(&root).unwrap().uid();
    let dir = root.join("anemo");
    let marker = dir.join("owned");
    let acquire = || Lease::acquire(&dir, owner, None);
    let mut out = Vec::new();

    // Another anemo has the lease: refused before the SMC is even opened.
    let mut other = acquire().unwrap();
    other.mark().unwrap();
    let open = || -> Result<FakeSmc, SmcError> { panic!("the SMC was opened") };
    assert_eq!(restore_with(acquire(), open, &mut out), 2);
    assert!(out.is_empty() && marker.exists());
    drop(other);

    // A fan that will not go back: at its maximum, a failure, and the marker stays.
    let smc = Arc::new(FakeSmc::m3_pro());
    smc.set_u8("F0Md", 1);
    smc.set_flt("F0Tg", 1500.0);
    smc.refuse("F0Md", 0x86);
    assert_eq!(restore_with(acquire(), || Ok(smc.clone()), &mut out), 1);
    assert_eq!(smc.flt_of("F0Tg"), Some(5349.0));
    assert!(String::from_utf8_lossy(&out).contains("F0Md did not come back"));
    assert!(marker.exists());

    smc.allow("F0Md");
    assert_eq!(restore_with(acquire(), || Ok(smc.clone()), &mut out), 0);
    assert_eq!(smc.u8_of("F0Md"), Some(0));
    assert!(!marker.exists());

    // Without a usable lease the fans still go back.
    smc.set_u8("F0Md", 1);
    let unusable = Err(Refused::Unusable(std::io::Error::other("no")));
    assert_eq!(restore_with(unusable, || Ok(smc.clone()), &mut out), 0);
    assert_eq!(smc.u8_of("F0Md"), Some(0));
}

#[test]
fn a_restore_that_fails_leaves_a_marker_even_when_there_was_none() {
    let root = Folder::new();
    let owner = fs::metadata(&root).unwrap().uid();
    let dir = root.join("anemo");
    let acquire = || Lease::acquire(&dir, owner, None);
    // Fan 0 held by an anemo from before the marker, and refusing.
    let smc = Arc::new(FakeSmc::m3_pro());
    smc.set_u8("F0Md", 1);
    smc.refuse("F0Md", 0x86);
    assert_eq!(restore_with(acquire(), || Ok(smc.clone()), &mut Vec::new()), 1);
    assert!(dir.join("owned").exists());
    // So the next anemo hands it back, rather than take it for another app's.
    smc.allow("F0Md");
    assert!(Lease::take(&smc, &dir, owner, None, |_| {}).unwrap().stuck.is_empty());
    assert_eq!(smc.u8_of("F0Md"), Some(0));
    assert!(!dir.join("owned").exists());
    // The SMC did not even open.
    let closed = || -> Result<FakeSmc, SmcError> { Err(SmcError::NoService) };
    assert_eq!(restore_with(acquire(), closed, &mut Vec::new()), 1);
    assert!(dir.join("owned").exists());
}

fn started_with(args: &[&str]) -> super::Started {
    started(args.iter().map(std::ffi::OsString::from).collect())
}

#[test]
fn a_view_is_never_allowed_to_control_whoever_starts_it() {
    let Parsed::Run(view) = started_with(&["--view"]).parsed else { panic!("it runs") };
    let Parsed::Run(plain) = started_with(&[]).parsed else { panic!("it runs") };
    for root in [true, false] {
        let as_root = |want| step(want, root, false, true, true);
        assert_eq!(allowed(&view, as_root), Ok(Err(ReadOnly::View)));
        assert_eq!(allowed(&plain, as_root), if root { Ok(Ok(())) } else { Err(Step::Ask) });
    }
    assert_eq!(allowed(&plain, |want| step(want, false, false, false, true)), Ok(Err(ReadOnly::NoFans)));
}

#[test]
fn what_the_user_had_is_used_once_sudo_ran_anemo() {
    let by_sudo = started_with(&["--from-user", "/Volumes/x/me", "truecolor-off", "--no-icons"]);
    assert!(by_sudo.asked);
    assert_eq!(by_sudo.args, ["--no-icons"]);
    assert_eq!(by_sudo.curves, Some("/Volumes/x/me/.config/anemo/curves.toml".into()));
    assert_eq!(by_sudo.screen, Screen { truecolor: true, no_color: true });
    assert!(matches!(by_sudo.parsed, Parsed::Run(opts) if !opts.icons));
    let by_hand = started_with(&[]);
    assert!(!by_hand.asked);
    assert_eq!((by_hand.curves, by_hand.screen), (config::path(None), Screen::detect()));
}

/// The daemon, which has these fans follow.
fn daemon_has(follows: &[u8]) -> Option<Other> {
    Some(Other::Daemon(Daemons { follows: follows.into(), ..Daemons::default() }))
}

fn found(other: Option<Other>, alive: &[u32], asked: bool) -> Found {
    Found { other, alive: Some(alive.into()), asked, ..Found::default() }
}

/// Has `others` look at `now`. What it was given of the processes known, when it asks at all.
fn looks(others: &mut Others, app: &mut App, now: Instant, answer: &Found) -> Option<Option<Vec<u32>>> {
    let (tell, told) = std::sync::mpsc::channel();
    let answered = answer.clone();
    others.look(app, now, move |known| {
        tell.send(known).unwrap();
        answered
    });
    if !others.asking {
        return None;
    }
    let came = others.answers.blocking_recv().unwrap();
    assert_eq!(&came, answer);
    others.found(app, came, now);
    Some(told.recv().unwrap())
}

#[test]
fn another_anemo_is_looked_for_only_while_a_fan_is_held_elsewhere_and_not_often() {
    let now = Instant::now();
    let mut app = App::new(Default::default(), DAEMON_EVERY, super::Theme::new(Screen::default().depth()));
    let mut others = Others::new();
    let nobody = found(Some(Other::Nobody), &[], true);
    app.other_anemo = Some(Other::Anemo);
    app.on_snapshot(Sampler::discover(FakeSmc::m3_pro()).unwrap().sample(now), 0);
    assert_eq!(looks(&mut others, &mut app, now, &nobody), None);
    assert_eq!(app.other_anemo, None, "what was known of the last one is forgotten");
    // Held elsewhere: asked at once, and anew after a while.
    app.on_snapshot(one_manual().sample(now), 0);
    assert_eq!(looks(&mut others, &mut app, now, &nobody), Some(None));
    assert_eq!(app.other_anemo, Some(Other::Nobody));
    for (after, asks) in [(DAEMON_EVERY * 2, false), (OTHER_ANEMO_EVERY / 2, false), (OTHER_ANEMO_EVERY, true)] {
        assert_eq!(looks(&mut others, &mut app, now + after, &nobody).is_some(), asks, "{after:?}");
    }
    // Another fan is held too: at once.
    let smc = FakeSmc::m3_pro();
    smc.set_u8("F0Md", 1);
    smc.set_u8("F1Md", 1);
    app.on_snapshot(Sampler::discover(smc).unwrap().sample(now), 0);
    assert!(looks(&mut others, &mut app, now + OTHER_ANEMO_EVERY, &nobody).is_some());
}

#[test]
fn the_daemons_word_is_read_often_and_the_processes_only_now_and_then() {
    let now = Instant::now();
    let mut app = App::new(Default::default(), DAEMON_EVERY, super::Theme::new(Screen::default().depth()));
    let mut others = Others::new();
    app.on_snapshot(one_manual().sample(now), 0);
    assert_eq!(looks(&mut others, &mut app, now, &found(daemon_has(&[0]), &[7], true)), Some(None));
    let mut processes = 0;
    for s in 1..=90 {
        let at = now + Duration::from_secs(s);
        let known = looks(&mut others, &mut app, at, &found(daemon_has(&[0]), &[7], false));
        assert_eq!(known.is_some(), s % 3 == 0, "at {s} s");
        processes += u32::from(known == Some(None));
        if known == Some(None) {
            others.alive = Some((vec![7], at));
        }
    }
    assert_eq!(processes, 3, "in 90 s, not 30");
    // It is not among them any more: whoever looked asked for them anew.
    let gone = found(Some(Other::Nobody), &[], true);
    looks(&mut others, &mut app, now + Duration::from_secs(93), &gone);
    assert_eq!((app.other_anemo.clone(), others.alive.clone().unwrap().0), (Some(Other::Nobody), vec![]));
}

#[test]
fn a_daemon_that_died_is_not_believed_from_its_file_whatever_was_known() {
    let dir = Folder::new();
    let owner = fs::metadata(&*dir).unwrap().uid();
    let mut child = Process::new("/bin/sleep").arg("30").spawn().unwrap();
    let pid = child.id();
    let status = daemon::Status {
        version: "0".into(),
        pid,
        state: "running".into(),
        hot: false,
        fans: [("0".to_owned(), "following".to_owned())].into(),
    };
    fs::write(dir.join("status.toml"), toml::to_string(&status).unwrap()).unwrap();
    let alive = super::look_in(&dir, owner, Some(vec![pid]), || panic!("the processes are known"));
    child.kill().unwrap();
    child.wait().unwrap();
    let died = super::look_in(&dir, owner, Some(vec![pid]), || Some(vec![]));
    assert!(matches!(alive.other, Some(Other::Daemon(_))) && !alive.asked, "{alive:?}");
    assert_eq!(died, found(Some(Other::Nobody), &[], true));
}

#[test]
fn the_daemon_without_root_ends_and_asks_for_nothing() {
    assert_eq!(format!("{:?}", super::daemon(false, false)), format!("{:?}", std::process::ExitCode::from(2)));
}

#[test]
fn cpu_sensors_silent_for_a_moment_as_it_starts_are_let_pass() {
    let cpu = ["Tp0a", "Tp0b", "Tp0c", "Te05", "Te0H"];
    for comes_back in [true, false] {
        let smc = Arc::new(FakeSmc::m3_pro());
        smc.set_u8("FNum", 0);
        cpu.iter().for_each(|k| smc.set_flt(k, -3.1));
        let mut sampler = Sampler::discover(smc.clone()).unwrap();
        if comes_back {
            // With the third reading.
            let key = Key::from_static("Tp0a");
            smc.lag_writes("Tp0a", 3);
            smc.write_with(key, smc.key_info(key).unwrap(), &60f32.to_le_bytes()).unwrap();
        }
        let (_, control, _) = start(&mut sampler, Ok(()), &no_link(), |_| panic!("no fans"));
        assert_eq!(control.err(), if comes_back { None } else { Some(ReadOnly::NoGuard) });
    }
}

#[test]
fn restore_leaves_a_running_daemon_and_any_other_anemo_to_it() {
    // A remote control run as root holds no fan: once the daemon is stopped it is not in the way.
    assert_eq!(others_in_the_way(false, || vec![12]), [12]);
    assert!(others_in_the_way(true, || panic!("the lease tells")).is_empty());
    assert_eq!(in_the_way(false, &[]), None);
    assert!(in_the_way(false, &[12]).unwrap().contains("another anemo runs as root (pid [12])"));
    let daemon = in_the_way(true, &[12]).unwrap();
    assert!(daemon.contains("the anemo daemon runs") && daemon.contains("set it to Mac"));
}

#[test]
fn who_else_runs_goes_by_the_processes_and_by_what_the_daemon_says() {
    let told = |state: &str, how: &[&str]| daemon::Status {
        version: "1.0.0".into(),
        pid: 7,
        state: state.into(),
        hot: false,
        fans: how.iter().enumerate().map(|(i, how)| (i.to_string(), how.to_string())).collect(),
    };
    let follows =
        told("running", &["following its curve", "with the Mac: it needs root", "held elsewhere, left alone"]);
    assert_eq!(who_else(Some(follows.clone()), Some(vec![7])), daemon_has(&[0]));
    assert_eq!(who_else(Some(follows), Some(vec![7, 9])), daemon_has(&[0]), "another waits for it");
    assert_eq!(who_else(Some(told("idle", &[])), Some(vec![7])), daemon_has(&[]));
    assert_eq!(who_else(Some(told("aside", &[])), Some(vec![7, 9])), Some(Other::Anemo), "it is aside for that one");
    assert_eq!(who_else(None, Some(vec![9])), Some(Other::Anemo));
    assert_eq!(who_else(None, Some(vec![])), Some(Other::Nobody));
    assert_eq!(who_else(None, None), None);
}

#[test]
fn a_daemon_of_another_version_is_told_of_with_what_to_run() {
    assert_eq!(other_version(None, "2.0.0"), None);
    assert_eq!(other_version(Some(Some("2.0.0".into())), "2.0.0"), None);
    for installed in [Some("1.0.0".into()), Some("3.0.0".into()), Some("2.0.0-test.1".into()), None] {
        assert!(other_version(Some(installed), "2.0.0").unwrap().contains("anemo daemon install"));
    }
}

#[test]
fn a_mac_without_fans_gets_no_daemon() {
    assert!(matches!(fans_for_a_daemon(Ok(0)), Err((why, 2)) if why.contains("no fans")));
    assert_eq!(fans_for_a_daemon(Ok(2)), Ok(()));
    assert!(matches!(fans_for_a_daemon(Err(SmcError::NoService)), Err((_, 1))));
}

/// An SMC that has this process sent a signal as it is first written to, and goes on once that is
/// under way.
struct Signalled {
    smc: Arc<FakeSmc>,
    signal: String,
    sent: AtomicBool,
}

impl SmcIo for Signalled {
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
        self.smc.read_with(key, info)
    }

    fn write_with(&self, key: Key, info: KeyInfo, bytes: &[u8]) -> Result<(), SmcError> {
        let written = self.smc.write_with(key, info, bytes);
        if !self.sent.swap(true, Ordering::SeqCst) {
            let id = std::process::id().to_string();
            assert!(Process::new("/bin/kill").args([&format!("-{}", self.signal), &id]).status().unwrap().success());
        }
        written
    }
}

/// Set for a process of its own: what it is to do, the signal, and the folder for its lease.
const CHILD: &str = "ANEMO_TEST_SIGNALLED";

/// Not a test of itself: an anemo that is sent a signal by its first write to the SMC, for the test
/// that needs a process. It ends with 40 when every fan went back.
#[test]
fn an_anemo_signalled_by_its_first_write() {
    let Some(told) = std::env::var_os(CHILD) else { return };
    let told: Vec<String> = told.into_string().unwrap().split(' ').map(str::to_owned).collect();
    let [what, signal, dir] = &told[..] else { panic!("{told:?}") };
    let smc = Arc::new(FakeSmc::m3_pro());
    let signalled = Signalled { smc: smc.clone(), signal: signal.clone(), sent: AtomicBool::new(false) };
    let dir = Path::new(dir);
    let owner = fs::metadata(dir).unwrap().uid();
    let lease = Lease::acquire(&dir.join("run"), owner, None);
    if what == "restore" {
        for key in ["F0Md", "F1Md", "Ftst"] {
            smc.set_u8(key, 1);
        }
        assert_eq!(restore_whole(lease, || Ok(signalled), &mut Vec::new()), 0);
    } else {
        let mut sampler = Sampler::discover(signalled).unwrap();
        let now = Instant::now();
        let first = sampler.sample(now);
        let control = Controller::new(sampler.smc(), &first, now).unwrap();
        let device = Device::new(sampler, Some(control), Some(lease.unwrap()));
        let (commands, inbox) = std::sync::mpsc::channel();
        let (out, mut messages) = tokio::sync::mpsc::channel(64);
        commands.send(device::Command::Control(Request::Hold { fan: 0, rpm: 2000.0 })).unwrap();
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let (mut signals, thread) = signals::before(&runtime, || {
            let thread = std::thread::spawn(move || device.run(Duration::from_secs(1), inbox, out));
            // The fan is held, and the signal under way, before anything else is done.
            while !matches!(messages.blocking_recv(), Some(Message::Control(_))) {}
            Ok(thread)
        })
        .unwrap();
        assert_eq!(smc.u8_of("F0Md"), Some(1));
        let next = async { tokio::time::timeout(Duration::from_secs(60), signals.next()).await };
        assert_eq!(runtime.block_on(next).expect("it is acted on, though it came before"), Told::End);
        commands.send(device::Command::Quit).unwrap();
        assert!(thread.join().unwrap());
    }
    assert_eq!(["F0Md", "F1Md", "Ftst"].map(|key| smc.u8_of(key)), [Some(0); 3]);
    assert!(!dir.join("run").join(lease::MARKER).exists());
    std::process::exit(40);
}

#[test]
fn a_signal_that_comes_with_the_first_write_ends_it_with_every_fan_back() {
    for (what, signal) in [("run", "TERM"), ("run", "HUP"), ("run", "INT"), ("run", "QUIT"), ("restore", "INT")] {
        let dir = Folder::new();
        let child = Process::new(std::env::current_exe().unwrap())
            .args(["--exact", "tests::an_anemo_signalled_by_its_first_write", "--nocapture"])
            .env(CHILD, format!("{what} {signal} {}", dir.display()))
            .stdout(Stdio::null())
            .output()
            .unwrap();
        let log = String::from_utf8_lossy(&child.stderr);
        assert_eq!(child.status.code(), Some(40), "{what}, SIG{signal}: {:?} {log}", child.status);
    }
}

#[test]
fn anemo_is_a_remote_control_unless_it_has_to_hold_the_fans_itself() {
    let Parsed::Run(plain) = started_with(&[]).parsed else { panic!("it runs") };
    let Parsed::Run(view) = started_with(&["--view"]).parsed else { panic!("it runs") };
    for (root, there, remote) in [
        (false, There::New, true),
        (false, There::None, true),
        (false, There::Old, false),
        // Nothing set by sudo anemo may be lost to a daemon that would go on as before.
        (true, There::New, true),
        (true, There::None, false),
        (true, There::Old, false),
    ] {
        assert_eq!(is_remote(&plain, root, true, || there), remote, "{root} {there:?}");
        assert!(!is_remote(&plain, root, false, || panic!("nothing to control")));
        assert!(!is_remote(&view, root, true, || panic!("a view looks only")));
    }
    for (version, old) in [("0.4.1", true), ("0.4.9-test.1", true), ("0.5.0", false), ("0.5.0-test.1", false)] {
        assert_eq!(before_windows(version, "0.6.0"), old, "{version}");
    }
    for version in ["1.0.0", "0.10.0", "", "x"] {
        assert!(!before_windows(version, "0.6.0"), "{version}");
    }
    assert!(!before_windows("0.4.2", "0.4.2"), "this very one has the socket");

    let dir = Folder::new();
    assert!(!listens(&dir) && !listens(Path::new("/nonexistent")));
    let owner = fs::metadata(&dir).unwrap().uid();
    let server = Windows::start(&dir, Who { owner, user: None }).unwrap();
    assert!(listens(&dir));
    drop(server);
    // One a killed daemon left.
    drop(std::os::unix::net::UnixListener::bind(dir.join(daemon::remote::SOCKET)).unwrap());
    assert!(!listens(&dir));
}

/// A daemon for windows that gives these answers, and does what it is asked with `smc`. What it was
/// asked, once `answers` are used up.
fn answers(dir: &Path, smc: Arc<FakeSmc>, answers: Vec<Answer>) -> std::thread::JoinHandle<Vec<Wire>> {
    let owner = fs::metadata(dir).unwrap().uid();
    let (server, mut asks) = Windows::start(dir, Who { owner, user: None }).unwrap();
    std::thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_current_thread().enable_time().build().unwrap();
        let mut asked = Vec::new();
        for answer in answers {
            let ask = runtime.block_on(asks.next()).unwrap();
            if matches!(answer, Ok(_) | Err(Refusal::HandedBackNotSaved)) {
                smc.set_u8("F0Md", 0);
            }
            ask.answer.send(answer).unwrap();
            asked.push(ask.request);
            // It hears the answer before the socket goes.
            std::thread::sleep(Duration::from_millis(200));
        }
        drop(server);
        asked
    })
}

const TIMES: (Duration, Duration) = (Duration::from_secs(1), Duration::from_millis(300));

#[test]
fn restore_asks_the_daemon_and_reads_whether_the_fans_are_back() {
    let dir = Folder::new();
    let reach = Reach { dir: &dir, owner: fs::metadata(&dir).unwrap().uid(), there: true };
    let held = || {
        let smc = Arc::new(FakeSmc::m3_pro());
        smc.set_u8("F0Md", 1);
        smc
    };
    // Busy at first, and saved or not: the fan is back, and nothing is written from here.
    for last in [Ok(4), Err(Refusal::HandedBackNotSaved)] {
        let smc = held();
        let daemon = answers(&dir, smc.clone(), vec![Err(Refusal::Busy), last]);
        let mut out = Vec::new();
        assert_eq!(restore_by_daemon(&reach, TIMES, || Ok(smc.clone()), &mut out), Asked::Done(0));
        assert_eq!(daemon.join().unwrap(), [Wire::AllMac, Wire::AllMac]);
        assert!(String::from_utf8(out).unwrap().contains("fan 0 is the Mac's again"));
        assert!(smc.writes().is_empty());
    }
    // It says so, and the fan does not read so.
    let smc = held();
    let daemon = answers(&dir, Arc::new(FakeSmc::m3_pro()), vec![Ok(4)]);
    let mut out = Vec::new();
    assert_eq!(restore_by_daemon(&reach, TIMES, || Ok(smc.clone()), &mut out), Asked::Done(1));
    daemon.join().unwrap();
    assert!(String::from_utf8(out).unwrap().contains("fan 0 does not read as the Mac's"));
    // It does not do it, or there is none though there is to be: another way has to be found.
    let closed = || -> Result<FakeSmc, SmcError> { panic!("the SMC was opened") };
    let daemon = answers(&dir, held(), vec![Err(Refusal::Unknown)]);
    assert!(matches!(restore_by_daemon(&reach, TIMES, closed, &mut Vec::new()), Asked::Not(_)));
    daemon.join().unwrap();
    let began = Instant::now();
    assert!(matches!(restore_by_daemon(&reach, TIMES, closed, &mut Vec::new()), Asked::Not(_)));
    assert!(began.elapsed() >= TIMES.0, "one failed connection is not the end of it");
    // Unlocked, no fan is the Mac's, however it reads; and with none that reads nothing is known.
    for (key, value) in [("Ftst", 1), ("FNum", 0)] {
        let smc = Arc::new(FakeSmc::m3_pro());
        smc.set_u8(key, value);
        // Set, but with a word beside it.
        let daemon = answers(&dir, smc.clone(), vec![Err(Refusal::OthersUnread)]);
        assert_eq!(restore_by_daemon(&reach, TIMES, || Ok(smc.clone()), &mut Vec::new()), Asked::Done(1), "{key}");
        daemon.join().unwrap();
    }
    // None was ever installed: as before.
    let none = Reach { there: false, ..reach };
    assert_eq!(restore_by_daemon(&none, TIMES, closed, &mut Vec::new()), Asked::NoDaemon);
}

/// launchd with a daemon that ends after it was looked for so often, or never.
struct Stops(std::cell::Cell<Option<u32>>);

impl Launchd for Stops {
    fn has_it(&self) -> Option<bool> {
        let left = self.0.get();
        self.0.set(left.map(|n| n.saturating_sub(1)));
        Some(left != Some(0))
    }

    fn start(&self, _: &Path) -> Result<(), String> {
        panic!("nothing is started")
    }

    fn stop(&self) -> Result<(), String> {
        Err("launchctl bootout: no".into())
    }

    fn version(&self, _: &Path) -> Option<String> {
        None
    }

    fn user(&self) -> Option<u32> {
        None
    }

    fn account(&self, _: u32) -> Option<String> {
        None
    }
}

#[test]
fn a_daemon_that_does_not_hand_back_is_stopped_or_it_is_said_how_to() {
    let runs = || panic!("launchd says it");
    assert_eq!(stop_daemon(&Stops(Some(2).into()), runs, Duration::from_secs(60)), Ok(()));
    let how = stop_daemon(&Stops(None.into()), runs, Duration::from_millis(10)).unwrap_err();
    assert!(how.contains("sudo launchctl bootout system/") && how.contains("anemo --restore"), "{how}");
}

#[test]
fn apply_brings_the_users_curves_in_over_the_socket() {
    let dir = Folder::new();
    let owner = fs::metadata(&dir).unwrap().uid();
    let reach = Reach { dir: &dir, owner, there: true };
    let own = dir.join("curves.toml");
    let apply = |reach: &Reach| apply_over_socket(reach, Some(&own), Some(2), TIMES.0);
    assert!(apply(&reach).unwrap_err().contains("no curves saved"));
    // The Mac has two.
    let followed = || FanCurve { follow: true, ..FanCurve::default() };
    let curves = Curves { fans: [(1, followed()), (7, followed())].into() };
    config::save(&own, &curves).unwrap();
    let smc = || Arc::new(FakeSmc::m3_pro());
    let daemon = answers(&dir, smc(), vec![Ok(3), Err(Refusal::NotYet), Err(Refusal::NotSaved)]);
    assert_eq!(apply(&reach).unwrap(), "the daemon is to follow your curves: fan 1");
    assert!(apply(&reach).unwrap().ends_with(super::refused_words(Refusal::NotYet)));
    assert_eq!(apply(&reach).unwrap_err(), super::refused_words(Refusal::NotSaved));
    assert_eq!(daemon.join().unwrap(), vec![Wire::Import(curves.clone()); 3]);
    assert!(apply(&reach).unwrap_err().contains("does not run"));
    assert!(apply(&Reach { there: false, ..reach }).unwrap_err().contains("there is no daemon"));
}

#[test]
fn a_fan_the_daemon_holds_at_a_speed_is_not_shown_on_a_curve_where_only_its_file_tells() {
    let fans = [("0", "held at its speed: 2000 rpm"), ("1", "following its curve")];
    let told = daemon::Status {
        version: "0.5.0".into(),
        pid: 7,
        state: "running".into(),
        hot: false,
        fans: fans.map(|(fan, how)| (fan.to_owned(), how.to_owned())).into(),
    };
    let mut app = App::new(Default::default(), DAEMON_EVERY, super::Theme::new(Screen::default().depth()));
    let smc = FakeSmc::m3_pro();
    smc.set_u8("F0Md", 1);
    smc.set_u8("F1Md", 1);
    app.on_snapshot(Sampler::discover(smc).unwrap().sample(Instant::now()), 0);
    let fixed = super::fixed(&told);
    let other = who_else(Some(told), Some(vec![7]));
    Others::new().found(&mut app, Found { other, fixed, ..Found::default() }, Instant::now());
    let modes: Vec<_> = app.snapshot().unwrap().fans.iter().map(|fan| app.shown(fan).mode()).collect();
    assert_eq!(modes, [Some(super::mode::Mode::Fixed), Some(super::mode::Mode::Curve)]);
}
