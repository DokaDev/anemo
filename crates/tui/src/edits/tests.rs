use std::fs;
use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
use std::path::PathBuf;
use std::time::Instant;

use anemo_core::control::{ControlStatus, FanControl};
use anemo_core::curve::Preset;
use anemo_core::sample::Sampler;
use anemo_core::smc::fake::FakeSmc;
use anemo_core::system::Machine;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use super::*;
use crate::config::FanCurve;
use crate::tests::Folder;
use crate::theme::{Depth, Theme};

/// An anemo that controls two fans, on this Mac with a daemon, whose file has fan 0 follow; the
/// user's own has both follow, by another curve.
struct Rig {
    app: App,
    edits: Edits,
    root: Folder,
    own: PathBuf,
    place: Place,
}

fn curves(preset: Preset, follow: &[u8]) -> Curves {
    let fan = |i: u8| (i, FanCurve { curve: preset.curve(), follow: follow.contains(&i) });
    Curves { fans: [fan(0), fan(1)].into() }
}

/// The daemon's curves as they are at first, and the user's own.
fn theirs() -> Curves {
    curves(Preset::Balanced, &[0])
}

fn owns() -> Curves {
    curves(Preset::Quiet, &[0, 1])
}

fn controls() -> Result<ControlStatus, ReadOnly> {
    let fans = [0, 1].map(|fan| (fan, FanControl::System)).to_vec();
    Ok(ControlStatus { fans, guard: None, unlock_not_back: false, ..ControlStatus::default() })
}

const BROKEN: &str = "broken [";

impl Rig {
    /// The files are as `prepared` leaves them when anemo opens.
    fn prepared(prepare: impl FnOnce(&Path, &Place)) -> Rig {
        let root = Folder::new();
        fs::create_dir_all(root.join("Support")).unwrap();
        let place = Place::below(&root, fs::metadata(&root).unwrap().uid());
        let own = root.join("user").join("curves.toml");
        config::save(&own, &owns()).unwrap();
        place.write(&theirs()).unwrap();
        prepare(&own, &place);
        let mut app = App::new(Machine::default(), Duration::from_secs(1), Theme::new(Depth::TrueColor));
        app.on_snapshot(Sampler::discover(FakeSmc::m3_pro()).unwrap().sample(Instant::now()), 0);
        app.set_control(controls(), false);
        let edits = Edits::open(&mut app, CurveFiles { own: Some(&own), daemon: &place });
        Rig { app, edits, root, own, place }
    }

    fn new() -> Rig {
        Rig::prepared(|_, _| {})
    }

    /// On a Mac without a daemon.
    fn alone() -> Rig {
        Rig::prepared(|_, place| fs::remove_file(place.file()).unwrap())
    }

    /// The same, which only waits for the lease yet.
    fn waiting(mut self) -> Rig {
        self.app.set_control(Err(ReadOnly::OtherAnemo), false);
        self
    }

    fn with<T>(&mut self, does: impl FnOnce(&mut Edits, &mut App, CurveFiles<'_>) -> T) -> T {
        let files = CurveFiles { own: Some(&self.own), daemon: &self.place };
        does(&mut self.edits, &mut self.app, files)
    }

    /// A key, as the event loop takes it. Whether it asks for anything.
    fn key(&mut self, code: KeyCode) -> bool {
        let request = self.app.on_key(KeyEvent::new(code, KeyModifiers::NONE));
        let mut sent = false;
        self.with(|edits, app, files| edits.carry_out(app, files, request, |_| sent = true));
        sent
    }

    fn hand_on(&mut self, now: Instant) {
        self.with(|edits, app, files| edits.hand_on(app, files, now));
    }

    /// All that is written while it runs, and as it ends.
    fn end(&mut self) -> Result<(), String> {
        self.hand_on(Instant::now());
        self.with(Edits::save);
        self.with(|edits, app, files| edits.last(app, files))
    }

    /// It gets the lease, this long after it started. The fans it has follow.
    fn take_over(&mut self, up: Duration) -> Vec<u8> {
        self.app.set_control(controls(), false);
        let requests = self.with(|edits, app, files| edits.take_over(app, files, up));
        self.followed(&requests)
    }

    /// The fans that requests have follow. First they tell the curve each fan is shown with.
    fn followed(&self, requests: &[Request]) -> Vec<u8> {
        let own = [0, 1].map(|fan| Request::Curve { fan, curve: self.app.curves.fan(fan).curve });
        assert_eq!(requests[..2], own);
        let follows = |r: &Request| if let Request::Follow { fan, .. } = r { *fan } else { panic!("{r:?}") };
        requests[2..].iter().map(follows).collect()
    }

    /// Another preset for a fan, as `p` on the curve page has it.
    fn preset(&mut self, fan: u8, preset: Preset) {
        self.app.curves.fan_mut(fan).curve = preset.curve();
    }

    fn saved(&self) -> Curves {
        config::load(&self.own).unwrap()
    }

    fn daemons(&self) -> Curves {
        self.place.read().unwrap().expect("there is a file")
    }
}

fn follow(curves: &Curves) -> Vec<u8> {
    curves.fans.iter().filter(|(_, fan)| fan.follow).map(|(fan, _)| *fan).collect()
}

const SOON: Duration = Duration::from_secs(5);

#[test]
fn opening_it_shows_and_goes_on_with_what_the_daemon_does_and_changes_nothing() {
    let nothing = |_: &Path, _: &Place| {};
    let no_file = |own: &Path, _: &Place| fs::remove_file(own).unwrap();
    let broken = |own: &Path, _: &Place| fs::write(own, BROKEN).unwrap();
    type Prepare = fn(&Path, &Place);
    let prepares: [(&str, Prepare); 3] = [("open", nothing), ("open-none", no_file), ("open-broken", broken)];
    for (name, prepare) in prepares {
        let mut r = Rig::prepared(prepare);
        let before = [&r.own, &r.place.file()].map(|path| fs::read(path).ok());
        assert_eq!(r.app.curves, theirs(), "{name}");
        assert_eq!(r.followed(&saved_curves(&r.app)), [0], "{name}: fan 0 goes on following");
        r.end().unwrap();
        assert_eq!([&r.own, &r.place.file()].map(|path| fs::read(path).ok()), before, "{name}");
    }
}

#[test]
fn a_fan_the_daemon_knows_nothing_of_shows_the_users_curve_and_is_not_followed() {
    let mut r = Rig::prepared(|_, place| {
        let mut only = theirs();
        only.fans.remove(&1);
        place.write(&only).unwrap();
    });
    assert_eq!((r.app.curves.fan(1).curve, follow(&r.app.curves)), (Preset::Quiet.curve(), vec![0]));
    r.preset(0, Preset::Cool);
    r.end().unwrap();
    assert_eq!(r.daemons().fan(0).curve, Preset::Cool.curve());
    assert!(!r.daemons().fans.contains_key(&1), "nor is it told of another");
}

#[test]
fn without_a_daemon_the_users_own_file_is_all_there_is_and_none_is_made() {
    let mut r = Rig::alone();
    assert_eq!(r.app.curves, owns());
    r.preset(0, Preset::Cool);
    r.end().unwrap();
    assert_eq!(r.saved().fan(0).curve, Preset::Cool.curve());
    assert_eq!(r.place.read(), Ok(None));
}

#[test]
fn only_what_was_changed_is_written_and_only_of_that_fan() {
    let mut r = Rig::new();
    r.preset(1, Preset::Cool);
    r.end().unwrap();
    let (saved, daemons) = (r.saved(), r.daemons());
    // Fan 1 has its new curve in both, followed or not as each had it. Fan 0 is as it was.
    assert_eq!(saved.fan(1), FanCurve { curve: Preset::Cool.curve(), follow: true });
    assert_eq!(daemons.fan(1), FanCurve { curve: Preset::Cool.curve(), follow: false });
    assert_eq!((saved.fan(0), daemons.fan(0)), (owns().fan(0), theirs().fan(0)));
    // Switched off: the user's own curve for it is not replaced by the daemon's.
    assert!(r.key(KeyCode::Char('a')));
    r.end().unwrap();
    assert_eq!(r.saved().fan(0), FanCurve { curve: Preset::Quiet.curve(), follow: false });
    assert_eq!(r.daemons().fan(0), FanCurve { curve: Preset::Balanced.curve(), follow: false });
}

#[test]
fn of_two_users_the_last_to_change_something_counts() {
    let mut first = Rig::new();
    first.preset(0, Preset::Cool);
    first.end().unwrap();
    // Another's file; only looked at, then changed.
    let own = first.root.join("other.toml");
    config::save(&own, &curves(Preset::Quiet, &[])).unwrap();
    let files = CurveFiles { own: Some(&own), daemon: &first.place };
    let mut edits = Edits::open(&mut first.app, files);
    assert_eq!(first.app.curves.fan(0).curve, Preset::Cool.curve(), "it sees what the first one set");
    edits.hand_on(&mut first.app, files, Instant::now());
    edits.last(&first.app, files).unwrap();
    assert_eq!(first.place.read().unwrap().unwrap().fan(0).curve, Preset::Cool.curve());
    first.app.curves.fan_mut(0).curve = Preset::Balanced.curve();
    edits.last(&first.app, files).unwrap();
    assert_eq!(first.place.read().unwrap().unwrap().fan(0).curve, Preset::Balanced.curve());
}

#[test]
fn the_daemon_knows_before_the_request_goes_out() {
    let mut r = Rig::new();
    r.app.set_control(controls(), false);
    for (code, before, after) in [(KeyCode::Char('+'), vec![0], vec![]), (KeyCode::Char('x'), vec![0], vec![])] {
        r.place.write(&theirs()).unwrap();
        r.app.curves.fan_mut(0).follow = true;
        r.edits = r.with(|_, app, files| Edits::open(app, files));
        assert_eq!(follow(&r.daemons()), before);
        let request = r.app.on_key(KeyEvent::new(code, KeyModifiers::NONE));
        assert!(request.is_some());
        let place = r.place.clone();
        let mut then = None;
        r.with(|edits, app, files| {
            edits.carry_out(app, files, request, |_| then = Some(follow(&place.read().unwrap().unwrap())));
        });
        assert_eq!(then, Some(after), "as it was sent");
    }
}

#[test]
fn a_fan_switched_off_is_off_for_the_daemon_though_the_users_file_cannot_be_read() {
    let mut r = Rig::prepared(|own, _| fs::write(own, BROKEN).unwrap());
    assert!(r.app.curves_problem.as_deref().is_some_and(|p| p.contains("the daemon's curves")));
    assert!(r.key(KeyCode::Char('a')));
    assert!(follow(&r.daemons()).is_empty(), "at once");
    r.end().unwrap();
    assert_eq!(fs::read_to_string(&r.own).unwrap(), BROKEN);
}

#[test]
fn what_the_daemons_file_did_not_take_is_tried_again_while_it_is_open() {
    // Not to be read, for others can write its folder; and only not to be written.
    for mode in [0o777, 0o555] {
        let mut r = Rig::new();
        let folder = |r: &Rig, mode: u32| {
            fs::set_permissions(r.root.join("Support/anemo"), fs::Permissions::from_mode(mode)).unwrap();
        };
        folder(&r, mode);
        assert!(r.key(KeyCode::Char('a')), "the fan goes to the Mac all the same");
        assert!(r.app.notice.take().is_some_and(|n| n.contains("the daemon does not know of this yet")));
        assert!(r.with(|edits, app, files| edits.last(app, files)).is_err(), "as it ends it says so");
        folder(&r, 0o755);
        let tried = r.edits.tried.unwrap();
        r.hand_on(tried + AGAIN / 2);
        assert_eq!(follow(&r.daemons()), [0], "not at every turn of the loop");
        r.hand_on(tried + AGAIN);
        assert!(follow(&r.daemons()).is_empty());
        assert!(r.app.notice.is_none());
    }
}

#[test]
fn a_fan_set_to_mac_is_off_for_the_daemon_though_the_screen_did_not_show_it_followed() {
    let mut r = Rig::prepared(|own, place| {
        config::save(own, &curves(Preset::Quiet, &[])).unwrap();
        fs::write(place.file(), BROKEN).unwrap();
    });
    // Mended since it was opened: it has fan 0 follow, which nothing here says.
    r.place.write(&theirs()).unwrap();
    assert!(follow(&r.app.curves).is_empty());
    assert!(r.key(KeyCode::Char('a')));
    assert_eq!(r.daemons().fan(0), FanCurve { curve: Preset::Balanced.curve(), follow: false });
}

#[test]
fn a_daemons_file_that_cannot_be_read_is_not_written() {
    let mut r = Rig::prepared(|_, place| fs::write(place.file(), BROKEN).unwrap());
    assert!(r.app.notice.as_deref().is_some_and(|n| n.contains("the daemon follows no curve")));
    assert_eq!(r.app.curves, owns());
    r.preset(0, Preset::Cool);
    assert!(r.end().is_err());
    assert_eq!(fs::read_to_string(r.place.file()).unwrap(), BROKEN);
    assert_eq!(r.saved().fan(0).curve, Preset::Cool.curve(), "the user's own is");
}

#[test]
fn taking_over_goes_by_the_files_as_they_are_then_with_the_edits_made_here() {
    let mut r = Rig::new().waiting();
    r.app.point = 3;
    r.preset(1, Preset::Cool);
    r.hand_on(Instant::now());
    assert_eq!(r.daemons(), theirs(), "it only reads yet");
    // The other has fan 1 follow instead of fan 0, and quits.
    r.place.write(&curves(Preset::Balanced, &[1])).unwrap();
    assert_eq!(r.take_over(SOON), [1]);
    assert_eq!((r.app.curves.fan(1).curve, r.app.point), (Preset::Cool.curve(), 0));
    r.end().unwrap();
    let daemons = r.daemons();
    assert_eq!((follow(&daemons), daemons.fan(1).curve), (vec![1], Preset::Cool.curve()));
    assert!(r.take_over(STARTING).is_empty(), "long after it started it is the user's to ask");
    // The same without a daemon.
    let mut r = Rig::alone().waiting();
    r.preset(1, Preset::Cool);
    config::save(&r.own, &curves(Preset::Quiet, &[1])).unwrap();
    assert_eq!(r.take_over(SOON), [1]);
    r.end().unwrap();
    let saved = r.saved();
    assert_eq!((follow(&saved), saved.fan(1).curve), (vec![1], Preset::Cool.curve()));
}

#[test]
fn saving_leaves_what_another_anemo_saved_meanwhile() {
    let mut r = Rig::alone().waiting();
    config::save(&r.own, &curves(Preset::Quiet, &[1])).unwrap();
    r.preset(1, Preset::Cool);
    r.with(Edits::save);
    let saved = r.saved();
    assert_eq!((follow(&saved), saved.fan(1).curve), (vec![1], Preset::Cool.curve()));
    // Once saved it is no edit any more: the other's next word on it counts.
    config::save(&r.own, &curves(Preset::Balanced, &[0])).unwrap();
    r.preset(0, Preset::Cool);
    r.with(Edits::save);
    let saved = r.saved();
    assert_eq!(saved.fan(1), curves(Preset::Balanced, &[0]).fan(1));
    assert_eq!(saved.fan(0).curve, Preset::Cool.curve());
}

#[test]
fn a_file_of_the_users_that_cannot_be_read_is_never_written_again() {
    // Found so on taking over, and on saving.
    for takes_over in [true, false] {
        let mut r = Rig::alone().waiting();
        r.preset(1, Preset::Cool);
        fs::write(&r.own, BROKEN).unwrap();
        if takes_over {
            assert!(r.take_over(SOON).is_empty(), "nothing is followed on a guess");
        } else {
            r.with(Edits::save);
        }
        assert!(r.app.notice.as_deref().is_some_and(|n| n.contains("curves are not saved any more")));
        assert!(r.app.curves_problem.as_deref().is_some_and(|p| p.contains("edits not saved")));
        r.preset(0, Preset::Cool);
        r.end().unwrap();
        assert_eq!(fs::read_to_string(&r.own).unwrap(), BROKEN);
        // Mended by hand meanwhile: still the user's, and not what is in memory here.
        config::save(&r.own, &curves(Preset::Balanced, &[])).unwrap();
        r.end().unwrap();
        assert_eq!(r.saved(), curves(Preset::Balanced, &[]));
    }
}

#[test]
fn a_file_of_the_users_that_is_gone_is_written_whole() {
    let mut r = Rig::new();
    fs::remove_file(&r.own).unwrap();
    r.preset(1, Preset::Cool);
    r.with(Edits::save);
    let saved = r.saved();
    assert_eq!(
        (saved.fan(0), saved.fan(1).curve),
        (owns().fan(0), Preset::Cool.curve()),
        "as it was, not the daemon's"
    );
}

#[test]
fn it_takes_over_whatever_kept_it_from_the_fans_last() {
    let last: [fn() -> Message; 3] = [
        || Message::ReadOnly(ReadOnly::OtherAnemo),
        || Message::ReadOnly(ReadOnly::NoGuard),
        || Message::NoLease("the folder is a link".into()),
    ];
    for (why, together) in last.into_iter().flat_map(|why| [(why, false), (why, true)]) {
        let mut r = Rig::new().waiting();
        r.preset(0, Preset::Cool);
        r.hand_on(Instant::now());
        // The other switches fan 0 off after that, and gives it another curve.
        std::thread::sleep(Duration::from_millis(20));
        let mut later = curves(Preset::Balanced, &[1]);
        later.fan_mut(0).curve = Preset::Quiet.curve();
        r.place.write(&later).unwrap();
        let mut take_in =
            |messages: Vec<Message>| r.with(|edits, app, files| edits.take_in(app, files, messages, SOON));
        let control = || Message::Control(controls().unwrap());
        let requests = if together {
            take_in(vec![why(), control()])
        } else {
            assert!(take_in(vec![why()]).is_empty(), "it only reads yet");
            take_in(vec![control()])
        };
        assert!(take_in(vec![control()]).is_empty(), "once");
        assert_eq!(r.followed(&requests), [1]);
        r.end().unwrap();
        assert_eq!((&r.app.curves, r.daemons()), (&later, later.clone()));
    }
}

#[test]
fn a_view_and_an_anemo_in_control_from_the_start_take_nothing_over() {
    for (control, says) in [(controls(), controls().ok()), (Err(ReadOnly::View), None)] {
        let mut r = Rig::new();
        r.app.set_control(control, false);
        let shown = r.app.curves.clone();
        r.place.write(&curves(Preset::Cool, &[1])).unwrap();
        let snapshot = r.app.snapshot().unwrap().clone();
        let sample = Message::Sample { snapshot, missed: 0, control: says };
        assert!(r.with(|edits, app, files| edits.take_in(app, files, [sample], SOON)).is_empty());
        assert_eq!(r.app.curves, shown);
    }
}

#[test]
fn a_view_changes_nothing_of_the_daemons() {
    let mut r = Rig::new();
    r.app.set_control(Err(ReadOnly::View), false);
    r.preset(0, Preset::Cool);
    r.end().unwrap();
    assert_eq!(r.daemons(), theirs());
}

#[test]
fn a_fan_followed_from_now_on_is_followed_by_the_curve_on_the_screen() {
    // The daemon's file says nothing of fan 1, which shows the user's own curve.
    let only_0 = |_: &Path, place: &Place| {
        let mut only = theirs();
        only.fans.remove(&1);
        place.write(&only).unwrap();
    };
    let mut r = Rig::prepared(only_0);
    for code in [KeyCode::Char('j'), KeyCode::Char('c'), KeyCode::Enter] {
        r.key(code);
    }
    assert_eq!(r.daemons().fan(1), FanCurve { curve: Preset::Quiet.curve(), follow: true });
    // Given to the Mac, such a fan stays unsaid: its curve is still the user's own.
    let mut r = Rig::prepared(only_0);
    assert!(r.key(KeyCode::Char('A')));
    r.end().unwrap();
    assert!(!r.daemons().fans.contains_key(&1) && follow(&r.daemons()).is_empty());
    let files = CurveFiles { own: Some(&r.own), daemon: &r.place };
    Edits::open(&mut r.app, files);
    assert_eq!(r.app.curves.fan(1).curve, Preset::Quiet.curve());
    // Followed by the daemon's curve on the screen, not the user's own under it.
    let mut r = Rig::prepared(|_, place| place.write(&curves(Preset::Cool, &[])).unwrap());
    for code in [KeyCode::Char('c'), KeyCode::Enter] {
        r.key(code);
    }
    r.end().unwrap();
    for file in [r.daemons(), r.saved()] {
        assert_eq!(file.fan(0), FanCurve { curve: Preset::Cool.curve(), follow: true });
    }
}

#[test]
fn off_is_off_in_both_files() {
    // The user's own file has both followed; the daemon's, and so the screen, neither.
    let mut r = Rig::prepared(|_, place| place.write(&curves(Preset::Balanced, &[])).unwrap());
    assert!(r.key(KeyCode::Char('A')));
    assert!(r.edits.unsaved(&r.app, Duration::from_secs(1)), "it is saved without waiting for the end");
    r.with(Edits::save);
    assert!(follow(&r.saved()).is_empty(), "nothing is followed once the daemon is gone");
    assert_eq!(r.saved().fan(0).curve, Preset::Quiet.curve());
}

#[test]
fn a_save_that_fails_is_tried_again_less_often_and_one_of_nothing_new_writes_nothing() {
    let mut r = Rig::alone();
    r.preset(0, Preset::Cool);
    r.hand_on(Instant::now());
    let folder = r.own.parent().unwrap().to_owned();
    fs::set_permissions(&folder, fs::Permissions::from_mode(0o555)).unwrap();
    r.with(Edits::save);
    assert!(r.app.notice.as_deref().is_some_and(|n| n.contains("cannot save the curves")));
    assert!(!r.edits.unsaved(&r.app, Duration::from_secs(9)) && r.edits.unsaved(&r.app, Duration::from_secs(10)));
    fs::set_permissions(&folder, fs::Permissions::from_mode(0o755)).unwrap();
    r.with(Edits::save);
    assert_eq!(r.saved().fan(0).curve, Preset::Cool.curve());
    assert!(!r.edits.unsaved(&r.app, Duration::from_secs(60)));
    // What the file says already is not written again.
    let mut r = Rig::prepared(|own, _| config::save(own, &curves(Preset::Quiet, &[])).unwrap());
    fs::remove_file(&r.own).unwrap();
    r.key(KeyCode::Char('A'));
    r.with(Edits::save);
    assert!(!r.own.exists());
}

#[test]
fn of_an_edit_made_while_waiting_and_a_later_one_of_the_other_the_later_counts() {
    let mut r = Rig::new().waiting();
    for fan in [0, 1] {
        r.preset(fan, Preset::Cool);
    }
    r.hand_on(Instant::now());
    // The other changes fan 1 after that.
    std::thread::sleep(Duration::from_millis(20));
    let mut later = theirs();
    later.fan_mut(1).curve = Preset::Quiet.curve();
    r.place.write(&later).unwrap();
    r.take_over(SOON);
    r.end().unwrap();
    let daemons = r.daemons();
    assert_eq!(daemons.fan(1).curve, Preset::Quiet.curve());
    assert_eq!(daemons.fan(0).curve, Preset::Cool.curve(), "which it left alone");
    // One made here after the other's.
    let mut r = Rig::new().waiting();
    r.place.write(&later).unwrap();
    std::thread::sleep(Duration::from_millis(20));
    r.preset(1, Preset::Cool);
    r.hand_on(Instant::now());
    r.take_over(SOON);
    r.end().unwrap();
    assert_eq!(r.daemons().fan(1).curve, Preset::Cool.curve());
    // Without a daemon the user's own file has it: saved here first, then by the other.
    let mut r = Rig::alone().waiting();
    r.preset(1, Preset::Cool);
    r.with(Edits::save);
    config::save(&r.own, &curves(Preset::Balanced, &[1])).unwrap();
    r.take_over(SOON);
    assert_eq!(r.app.curves.fan(1).curve, Preset::Balanced.curve());
}

#[test]
fn a_view_says_that_the_daemon_goes_by_its_own_curves() {
    let mut r = Rig::new();
    r.app.set_control(Err(ReadOnly::View), false);
    r.preset(0, Preset::Cool);
    r.with(Edits::save);
    assert!(r.app.notice.as_deref().is_some_and(|n| n.contains("the daemon goes by its curves")));
    let mut r = Rig::alone();
    r.app.set_control(Err(ReadOnly::View), false);
    r.preset(0, Preset::Cool);
    r.with(Edits::save);
    assert!(r.app.notice.is_none());
}

#[test]
fn an_off_pressed_while_waiting_gets_to_the_daemon_though_its_file_did_not_read_on_taking_over() {
    let mut r = Rig::new().waiting();
    // Off, on the curve page: it asks for nothing yet.
    r.key(KeyCode::Char('c'));
    assert!(!r.key(KeyCode::Char('a')));
    let folder = r.root.join("Support/anemo");
    let chmod = |mode| fs::set_permissions(&folder, fs::Permissions::from_mode(mode)).unwrap();
    chmod(0o777);
    assert!(r.take_over(SOON).is_empty(), "nothing is followed on a guess");
    assert!(r.app.notice.as_deref().is_some_and(|n| n.contains("the daemon's curves cannot be read")));
    assert!(follow(&r.app.curves).is_empty(), "the screen stays as it was");
    let now = Instant::now();
    r.hand_on(now);
    assert!(r.with(|edits, app, files| edits.last(app, files)).is_err(), "were it to end now, it would say so");
    chmod(0o755);
    assert_eq!(follow(&r.daemons()), [0]);
    r.hand_on(now + AGAIN);
    assert!(follow(&r.daemons()).is_empty());
    assert_eq!(r.with(|edits, app, files| edits.last(app, files)), Ok(()));
}
