use std::fs;
use std::os::unix::fs::MetadataExt as _;
use std::sync::Arc;
use std::time::Instant;

use anemo_core::control::{FanControl, Request};
use anemo_core::sample::Sampler;
use anemo_core::smc::SmcError;
use anemo_core::smc::fake::FakeSmc;
use crossterm::Command;

use super::STARTING;
use super::elevate::{Screen, Step, step};
use super::{
    App, CurveFiles, Lease, MouseOff, MouseOn, OTHER_ANEMO_EVERY, Others, Parsed, ReadOnly, Refused, allowed, config,
    for_daemon, give_back_mouse, hand_on, in_the_way, restore_with, save_curves, start, started, take_over,
};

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

#[test]
fn when_only_reading_no_lease_is_taken_and_nothing_written() {
    let mut sampler = one_manual();
    let (first, control, lease) =
        start(&mut sampler, Err(ReadOnly::View), |_| panic!("a lease was asked for though anemo only reads"));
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
    let (_, control, lease) = start(&mut sampler, Ok(()), |_| panic!("a lease was asked for without fans"));
    assert!(control.is_ok(), "as before: not read-only, with no fan to control");
    assert!(lease.is_none());
}

#[test]
fn a_refused_lease_leaves_anemo_reading_only() {
    let mut sampler = one_manual();
    let (first, control, lease) = start(&mut sampler, Ok(()), |_| Err(Refused::Busy));
    assert_eq!(first.fans.len(), 2, "it still reads");
    assert_eq!(control.err(), Some(ReadOnly::OtherAnemo));
    assert!(lease.is_none());
    assert!(sampler.smc().writes().is_empty());
}

#[test]
fn a_fan_a_killed_anemo_held_can_be_controlled_again() {
    let root = std::env::temp_dir().join(format!("anemo-start-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir(&root).unwrap();
    let owner = fs::metadata(&root).unwrap().uid();
    let dir = root.join("anemo");
    Lease::acquire(&dir, owner, None).unwrap().mark().unwrap();
    let mut sampler = one_manual();
    let (_, control, lease) = start(&mut sampler, Ok(()), |smc| Lease::take(smc, &dir, owner, None, || {}));
    assert!(lease.is_some());
    assert_eq!(sampler.smc().u8_of("F0Md"), Some(0));
    let mut control = control.ok().unwrap();
    control.request(sampler.smc(), Request::Hold { fan: 0, rpm: 2000.0 }, Instant::now());
    assert_eq!(control.status().fan(0), Some(FanControl::Held { target: 2000.0 }), "not another app's");
    fs::remove_dir_all(&root).unwrap();
}

#[test]
fn restore_hands_back_under_the_lease_and_removes_the_marker_only_once_all_are() {
    let root = std::env::temp_dir().join(format!("anemo-restore-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir(&root).unwrap();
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
    fs::remove_dir_all(&root).unwrap();
}

#[test]
fn a_restore_that_fails_leaves_a_marker_even_when_there_was_none() {
    let root = std::env::temp_dir().join(format!("anemo-restore-none-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir(&root).unwrap();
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
    assert!(Lease::take(&smc, &dir, owner, None, || {}).unwrap().stuck.is_empty());
    assert_eq!(smc.u8_of("F0Md"), Some(0));
    assert!(!dir.join("owned").exists());
    // The SMC did not even open.
    let closed = || -> Result<FakeSmc, SmcError> { Err(SmcError::NoService) };
    assert_eq!(restore_with(acquire(), closed, &mut Vec::new()), 1);
    assert!(dir.join("owned").exists());
    fs::remove_dir_all(&root).unwrap();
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

#[test]
fn another_anemo_is_looked_for_only_while_a_fan_is_held_elsewhere() {
    let now = Instant::now();
    let mut app = App::new(Default::default(), OTHER_ANEMO_EVERY, super::Theme::new(Screen::default().depth()));
    let mut others = Others::new();
    let never = || -> Option<bool> { panic!("it was asked") };
    app.other_anemo = Some(true);
    app.on_snapshot(Sampler::discover(FakeSmc::m3_pro()).unwrap().sample(now), 0);
    others.look(&mut app, now, never);
    assert!(!others.asking);
    assert_eq!(app.other_anemo, None, "what was known of the last one is forgotten");
    // Held elsewhere: asked once, and anew after a while.
    app.on_snapshot(one_manual().sample(now), 0);
    others.look(&mut app, now, || Some(true));
    assert!(others.asking);
    assert_eq!(others.answers.blocking_recv(), Some(Some(true)));
    others.look(&mut app, now + OTHER_ANEMO_EVERY, never);
    assert_eq!(others.asked_at, Some(now), "one at a time");
    others.asking = false;
    others.look(&mut app, now + OTHER_ANEMO_EVERY / 2, never);
    assert!(!others.asking, "too soon");
    others.look(&mut app, now + OTHER_ANEMO_EVERY, || Some(false));
    assert_eq!(others.answers.blocking_recv(), Some(Some(false)));
}

#[test]
fn the_daemon_without_root_ends_and_asks_for_nothing() {
    assert_eq!(format!("{:?}", super::daemon(false)), format!("{:?}", std::process::ExitCode::from(2)));
}

#[test]
fn cpu_sensors_silent_for_a_moment_as_it_starts_are_let_pass() {
    let cpu = ["Tp0a", "Tp0b", "Tp0c", "Te05", "Te0H"];
    for comes_back in [true, false] {
        let smc = Arc::new(FakeSmc::m3_pro());
        smc.set_u8("FNum", 0);
        cpu.iter().for_each(|k| smc.set_flt(k, -3.1));
        let mut sampler = Sampler::discover(smc.clone()).unwrap();
        let later = std::thread::spawn(move || {
            std::thread::sleep(super::FIRST_AGAIN * 3 / 2);
            if comes_back {
                smc.set_flt("Tp0a", 60.0);
            }
        });
        let (_, control, _) = start(&mut sampler, Ok(()), |_| panic!("no fans"));
        later.join().unwrap();
        assert_eq!(control.err(), if comes_back { None } else { Some(ReadOnly::NoGuard) });
    }
}

#[test]
fn an_anemo_that_gets_the_lease_as_it_starts_follows_the_curves_as_they_are_saved_by_then() {
    let root = std::env::temp_dir().join(format!("anemo-take-over-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    let path = root.join("curves.toml");
    let mut app = App::new(Default::default(), OTHER_ANEMO_EVERY, super::Theme::new(Screen::default().depth()));
    app.on_snapshot(Sampler::discover(FakeSmc::m3_pro()).unwrap().sample(Instant::now()), 0);
    // Read as it started: fan 0 is followed. The other anemo gave it back since, and took fan 1.
    app.curves.fan_mut(0).follow = true;
    app.point = 3;
    let started = app.curves.clone();
    let mut saved = config::Curves::default();
    saved.fan_mut(0).follow = false;
    saved.fan_mut(1).follow = true;
    config::save(&path, &saved).unwrap();
    let soon = STARTING / 2;
    let follows = |requests: &[Request], fan: u8| matches!(requests, [Request::Follow { fan: f, .. }] if *f == fan);
    assert!(follows(&take_over(&mut app, Some(&path), false, soon), 1));
    assert_eq!((&app.curves, app.point), (&saved, 0), "nor does a later save bring the old ones back");
    assert!(take_over(&mut app, Some(&path), false, STARTING).is_empty(), "long after it is the user's to ask");

    // Its own edits, not saved yet, are newer than the file.
    app.curves = started.clone();
    assert!(follows(&take_over(&mut app, Some(&path), true, soon), 0));
    assert_eq!(app.curves, started);

    // Unreadable: nothing is followed on a guess, and the screen says why.
    fs::write(&path, "broken [").unwrap();
    assert!(take_over(&mut app, Some(&path), false, soon).is_empty());
    assert!(app.notice.is_some_and(|n| n.contains("no curve is followed")));
    fs::remove_dir_all(&root).unwrap();
}

/// An app that controls two fans, both on their curves as the user's file has it, and a folder
/// with a daemon's file in it.
fn with_a_daemon(name: &str) -> (App, super::Place, std::path::PathBuf) {
    use anemo_core::control::ControlStatus;
    let root = std::env::temp_dir().join(format!("anemo-hand-{}-{name}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(root.join("Support")).unwrap();
    let place = super::Place::below(&root, fs::metadata(&root).unwrap().uid());
    let mut app = App::new(Default::default(), OTHER_ANEMO_EVERY, super::Theme::new(Screen::default().depth()));
    app.on_snapshot(Sampler::discover(FakeSmc::m3_pro()).unwrap().sample(Instant::now()), 0);
    let fans = vec![(0, FanControl::Following { target: 2000.0 }), (1, FanControl::Following { target: 2000.0 })];
    app.set_control(Ok(ControlStatus { fans, guard: None, unlock_not_back: false }), false);
    app.curves.fan_mut(0).follow = true;
    app.curves.fan_mut(1).follow = true;
    (app, place, root)
}

fn followed(place: &super::Place) -> Vec<u8> {
    let curves = place.read().unwrap().expect("there is a file");
    curves.fans.iter().filter(|(_, fan)| fan.follow).map(|(fan, _)| *fan).collect()
}

#[test]
fn a_fan_taken_off_its_curve_is_off_it_for_the_daemon_before_anything_else() {
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    let (mut app, place, root) = with_a_daemon("off");
    let own = root.join("curves.toml");
    let files = CurveFiles { own: Some(&own), daemon: Some((&place, &|| true)) };
    let mut handed = None;
    hand_on(&mut app, files, &mut handed);
    assert_eq!(followed(&place), [0, 1], "as it starts to control them");
    let key = |app: &mut App, code| app.on_key(KeyEvent::new(code, KeyModifiers::NONE));
    // Fixed, by a step; then Mac for the other. The request goes out only after this.
    assert!(matches!(key(&mut app, KeyCode::Char('+')), Some(Request::Step { fan: 0, .. })));
    hand_on(&mut app, files, &mut handed);
    assert_eq!(followed(&place), [1]);
    key(&mut app, KeyCode::Char('j'));
    assert!(matches!(key(&mut app, KeyCode::Char('a')), Some(Request::Release { fan: 1 })));
    hand_on(&mut app, files, &mut handed);
    assert_eq!(followed(&place), [0u8; 0]);
    // Nothing changed: the file is not written for nothing.
    fs::remove_file(place.file()).unwrap();
    hand_on(&mut app, files, &mut handed);
    assert_eq!(place.read(), Ok(None));
    // Saving hands on what else changed, a point of a curve, say.
    save_curves(&mut app, files);
    assert_eq!(place.read().unwrap().as_ref(), Some(&app.curves));
    assert_eq!(config::load(&own).unwrap(), app.curves);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn only_an_anemo_in_control_with_curves_of_its_users_hands_any_on() {
    let (mut app, place, root) = with_a_daemon("whose");
    let own = root.join("curves.toml");
    place.write(&config::Curves::default()).unwrap();
    let before = fs::read_to_string(place.file()).unwrap();
    let tried = |app: &mut App, own: Option<&std::path::Path>| {
        assert_eq!(for_daemon(app, own), None);
        let files = CurveFiles { own, daemon: Some((&place, &|| true)) };
        hand_on(app, files, &mut None);
        save_curves(app, files);
        assert_eq!(fs::read_to_string(place.file()).unwrap(), before);
    };
    // The user's file could not be read: these are the defaults.
    tried(&mut app, None);
    app.curves_problem = Some("broken".into());
    tried(&mut app, Some(&own));
    assert!(!own.exists(), "nor is it saved over");
    app.curves_problem = None;
    app.set_control(Err(ReadOnly::View), false);
    tried(&mut app, Some(&own));
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn without_a_daemon_no_file_is_made_for_one() {
    let (mut app, place, root) = with_a_daemon("no-daemon");
    let own = root.join("curves.toml");
    let files = CurveFiles { own: Some(&own), daemon: Some((&place, &|| false)) };
    hand_on(&mut app, files, &mut None);
    save_curves(&mut app, files);
    assert!(own.exists() && !root.join("Support/anemo").exists());
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn a_daemons_file_that_cannot_be_written_stays_and_the_screen_says_so() {
    use std::os::unix::fs::PermissionsExt as _;
    let (mut app, place, root) = with_a_daemon("unsafe");
    place.write(&config::Curves::default()).unwrap();
    let before = fs::read_to_string(place.file()).unwrap();
    fs::set_permissions(root.join("Support"), fs::Permissions::from_mode(0o777)).unwrap();
    let own = root.join("curves.toml");
    hand_on(&mut app, CurveFiles { own: Some(&own), daemon: Some((&place, &|| true)) }, &mut None);
    assert_eq!(fs::read_to_string(place.file()).unwrap(), before);
    assert!(app.notice.is_some_and(|n| n.contains("the daemon does not get these curves")));
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn restore_leaves_a_running_daemon_and_any_other_anemo_to_it() {
    assert_eq!(in_the_way(false, &[]), None);
    assert!(in_the_way(false, &[12]).unwrap().contains("another anemo runs as root (pid [12])"));
    let daemon = in_the_way(true, &[12]).unwrap();
    assert!(daemon.contains("the anemo daemon runs") && daemon.contains("set it to Mac"));
}
