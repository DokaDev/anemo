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
use crate::app::ReadOnly;
use crate::theme::{Depth, Theme};

/// An anemo that controls two fans, both on their curves as the user's file has it, with that
/// file and a daemon's.
struct Rig {
    app: App,
    edits: Edits,
    root: PathBuf,
    own: PathBuf,
    place: Place,
}

impl Drop for Rig {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn curves(follow: &[u8]) -> Curves {
    let fan = |i: u8| (i, FanCurve { follow: follow.contains(&i), ..FanCurve::default() });
    Curves { fans: [fan(0), fan(1)].into() }
}

fn controls() -> Result<ControlStatus, ReadOnly> {
    let fans = [0, 1].map(|fan| (fan, FanControl::Following { target: 2000.0 })).to_vec();
    Ok(ControlStatus { fans, guard: None, unlock_not_back: false })
}

impl Rig {
    fn new(name: &str) -> Rig {
        let root = std::env::temp_dir().join(format!("anemo-edits-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("Support")).unwrap();
        let place = Place::below(&root, fs::metadata(&root).unwrap().uid());
        let own = root.join("user").join("curves.toml");
        config::save(&own, &curves(&[0, 1])).unwrap();
        let mut app = App::new(Machine::default(), Duration::from_secs(1), Theme::new(Depth::TrueColor));
        app.on_snapshot(Sampler::discover(FakeSmc::m3_pro()).unwrap().sample(Instant::now()), 0);
        app.set_control(controls(), false);
        app.curves = config::load(&own).unwrap();
        Rig { edits: Edits::new(&app), app, root, own, place }
    }

    /// The same, which only waits for the lease yet.
    fn waiting(name: &str) -> Rig {
        let mut r = Rig::new(name);
        r.app.set_control(Err(ReadOnly::OtherAnemo), false);
        r
    }

    fn with<T>(&mut self, does: impl FnOnce(&mut Edits, &mut App, CurveFiles<'_>) -> T) -> T {
        let files = CurveFiles { own: Some(&self.own), daemon: Some((&self.place, &|| true)) };
        does(&mut self.edits, &mut self.app, files)
    }

    /// A key, as the event loop takes it.
    fn key(&mut self, code: KeyCode) -> Option<Request> {
        let request = self.app.on_key(KeyEvent::new(code, KeyModifiers::NONE));
        request.iter().for_each(|request| self.edits.asked(&self.app, request));
        self.with(Edits::hand_on);
        request
    }

    fn save(&mut self) {
        self.with(Edits::save);
    }

    /// It gets the lease, this long after it started. The fans it has follow.
    fn take_over(&mut self, up: Duration) -> Vec<u8> {
        self.app.set_control(controls(), false);
        let requests = self.with(|edits, app, files| edits.take_over(app, files, up));
        requests.iter().map(|r| if let Request::Follow { fan, .. } = r { *fan } else { panic!("{r:?}") }).collect()
    }

    /// Another preset for a fan, as `p` on the curve page has it.
    fn preset(&mut self, fan: u8) {
        self.app.curves.fan_mut(fan).curve = Preset::Cool.curve();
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
fn taking_over_follows_the_curves_as_they_are_saved_by_then() {
    let mut r = Rig::waiting("then");
    r.app.point = 3;
    config::save(&r.own, &curves(&[1])).unwrap();
    assert_eq!(r.take_over(SOON), [1], "fan 0 was given back meanwhile");
    assert_eq!((&r.app.curves, r.app.point), (&curves(&[1]), 0));
    r.save();
    assert_eq!(r.saved(), curves(&[1]), "nor does a save bring the old ones back");
    assert!(r.take_over(STARTING).is_empty(), "long after it started it is the user's to ask");
}

#[test]
fn an_edit_not_saved_yet_is_kept_for_its_fan_and_only_for_it() {
    let mut r = Rig::waiting("merge");
    r.preset(1);
    // The other sets fan 0 to Mac, and quits.
    config::save(&r.own, &curves(&[1])).unwrap();
    assert_eq!(r.take_over(SOON), [1]);
    assert_eq!(r.app.curves.fan(1).curve, Preset::Cool.curve());
    r.save();
    let saved = r.saved();
    assert_eq!((follow(&saved), saved.fan(1).curve), (vec![1], Preset::Cool.curve()));
    assert_eq!(r.daemons(), saved);
}

#[test]
fn saving_leaves_what_another_anemo_saved_of_the_other_fans() {
    let mut r = Rig::waiting("save");
    config::save(&r.own, &curves(&[1])).unwrap();
    r.preset(1);
    r.save();
    let saved = r.saved();
    assert_eq!((follow(&saved), saved.fan(1).curve), (vec![1], Preset::Cool.curve()));
    // Once saved it is no edit any more: the other's next word on it counts.
    config::save(&r.own, &curves(&[0])).unwrap();
    r.app.curves.fan_mut(0).curve = Preset::Quiet.curve();
    r.save();
    let saved = r.saved();
    assert_eq!((saved.fan(1), saved.fan(0).curve), (curves(&[0]).fan(1), Preset::Quiet.curve()));
}

#[test]
fn a_file_that_cannot_be_read_on_taking_over_is_never_written_again() {
    let mut r = Rig::waiting("broken");
    r.preset(1);
    fs::write(&r.own, "broken [").unwrap();
    assert!(r.take_over(SOON).is_empty(), "nothing is followed on a guess");
    assert!(r.app.notice.as_deref().is_some_and(|n| n.contains("curves are not saved any more")));
    assert!(r.app.curves_problem.as_deref().is_some_and(|p| p.contains("edits not saved")));
    r.preset(0);
    r.save();
    r.save();
    assert_eq!(fs::read_to_string(&r.own).unwrap(), "broken [");
    // Mended by hand meanwhile: still the user's, and not what is in memory here.
    config::save(&r.own, &curves(&[])).unwrap();
    r.save();
    assert_eq!(r.saved(), curves(&[]));
}

#[test]
fn nor_is_one_that_cannot_be_read_when_it_is_to_be_saved() {
    let mut r = Rig::new("broken-later");
    fs::write(&r.own, "broken [").unwrap();
    r.preset(1);
    r.save();
    assert_eq!(fs::read_to_string(&r.own).unwrap(), "broken [");
    assert!(r.app.curves_problem.is_some() && r.app.notice.is_some());
}

#[test]
fn a_fan_taken_off_its_curve_is_off_it_for_the_daemon_before_anything_else() {
    let mut r = Rig::new("off");
    r.with(Edits::hand_on);
    assert_eq!(follow(&r.daemons()), [0, 1], "as it starts to control them");
    // Fixed, by a step; then Mac for the other. The request goes out only after this.
    assert!(matches!(r.key(KeyCode::Char('+')), Some(Request::Step { fan: 0, .. })));
    assert_eq!(follow(&r.daemons()), [1]);
    r.key(KeyCode::Char('j'));
    assert!(matches!(r.key(KeyCode::Char('a')), Some(Request::Release { fan: 1 })));
    assert!(follow(&r.daemons()).is_empty());
    // Nothing changed: the file is not written for nothing.
    fs::remove_file(r.place.file()).unwrap();
    r.with(Edits::hand_on);
    assert_eq!(r.place.read(), Ok(None));
    // Saving hands on what else changed, a point of a curve, say.
    r.preset(0);
    r.save();
    assert_eq!((r.daemons(), r.saved()), (r.app.curves.clone(), r.app.curves.clone()));
}

#[test]
fn with_the_users_file_unusable_the_daemon_gets_only_what_was_done_here() {
    let mut r = Rig::new("unusable");
    r.place.write(&curves(&[0, 1])).unwrap();
    // As it starts: the defaults, which are nobody's.
    fs::write(&r.own, "broken [").unwrap();
    r.app.curves = Curves::default();
    r.app.curves_problem = Some("broken".into());
    r.edits = Edits::new(&r.app);
    let before = fs::read_to_string(r.place.file()).unwrap();
    r.with(Edits::hand_on);
    r.save();
    assert_eq!(fs::read_to_string(r.place.file()).unwrap(), before);
    // A fan set to Mac, though the curves here never had it follow: it may not come back.
    assert!(matches!(r.key(KeyCode::Char('a')), Some(Request::Release { fan: 0 })));
    assert_eq!(follow(&r.daemons()), [1]);
    // Followed again, by the user's word.
    r.edits.asked(&r.app, &Request::Follow { fan: 0, curve: Preset::Cool.curve() });
    r.app.curves.fan_mut(0).follow = true;
    r.with(Edits::hand_on);
    assert_eq!(follow(&r.daemons()), [0, 1]);
    r.edits.asked(&r.app, &Request::ReleaseAll);
    r.with(Edits::hand_on);
    assert!(follow(&r.daemons()).is_empty());
    // With the daemon's unreadable as well there is nothing to put it onto.
    fs::write(r.place.file(), "broken [").unwrap();
    r.edits.asked(&r.app, &Request::Follow { fan: 1, curve: Preset::Cool.curve() });
    r.with(Edits::hand_on);
    assert_eq!(fs::read_to_string(r.place.file()).unwrap(), "broken [");
    assert!(r.app.notice.as_deref().is_some_and(|n| n.contains("the daemon does not get these curves")));
    assert_eq!(fs::read_to_string(&r.own).unwrap(), "broken [");
}

#[test]
fn only_an_anemo_in_control_hands_curves_on_and_only_to_a_daemon() {
    let mut r = Rig::waiting("whose");
    r.with(Edits::hand_on);
    r.preset(0);
    r.save();
    assert_eq!(r.place.read(), Ok(None), "it only reads yet");
    r.app.set_control(controls(), false);
    let files = CurveFiles { own: Some(&r.own), daemon: Some((&r.place, &|| false)) };
    r.edits.hand_on(&mut r.app, files);
    r.edits.save(&mut r.app, files);
    assert!(!r.root.join("Support/anemo").exists(), "nothing is made without one");
    assert_eq!(r.with(|edits, app, files| edits.for_daemon(app, files)), Ok(()));
    assert_eq!(r.daemons(), r.app.curves, "as it ends");
}

#[test]
fn a_daemons_file_that_cannot_be_written_stays_and_the_screen_says_so() {
    let mut r = Rig::new("unsafe");
    r.place.write(&curves(&[])).unwrap();
    let before = fs::read_to_string(r.place.file()).unwrap();
    fs::set_permissions(r.root.join("Support"), fs::Permissions::from_mode(0o777)).unwrap();
    r.with(Edits::hand_on);
    assert_eq!(fs::read_to_string(r.place.file()).unwrap(), before);
    assert!(r.app.notice.as_deref().is_some_and(|n| n.contains("the daemon does not get these curves")));
}

#[test]
fn a_file_that_is_gone_is_written_whole() {
    let mut r = Rig::new("gone");
    fs::remove_file(&r.own).unwrap();
    r.preset(1);
    r.save();
    assert_eq!(
        (r.saved(), follow(&r.saved())),
        (r.app.curves.clone(), vec![0, 1]),
        "the other fan's curve is not lost"
    );
}
