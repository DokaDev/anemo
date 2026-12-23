use std::fs;
use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _, symlink};

use super::*;
use crate::config::FanCurve;
use crate::system_curves::Place;
use crate::tests::Folder;

const NOW: u64 = 1_767_225_600;

/// A folder that stands for `/`, and goes when this is dropped.
struct Scratch {
    top: Folder,
    file: SettingsFile,
    owner: u32,
}

impl Scratch {
    fn new() -> Scratch {
        let top = Folder::new();
        fs::create_dir_all(top.join("Support")).unwrap();
        let owner = fs::metadata(&top).unwrap().uid();
        Scratch { file: SettingsFile::below(&top, owner), top, owner }
    }

    fn written() -> Scratch {
        let s = Scratch::new();
        s.file.write(&settings()).unwrap();
        s
    }
}

fn fixed(rpm: f64) -> Setting {
    Setting::Fixed(Rpm::new(rpm).unwrap())
}

/// One fan of each kind, with a curve of odd numbers.
fn settings() -> Settings {
    let odd = from_pairs(&[[20.000000000000004, 0.1 + 0.2], [21.000000000000004, 0.3000000000000001]]).unwrap();
    let s = Settings::default().with_fan(0, fixed(1350.0), Some(odd), NOW).unwrap();
    let s = s.with_fan(1, Setting::Custom, Some(Preset::Cool.curve()), NOW + 1).unwrap();
    s.with_fan(9, Setting::Mac, Some(Preset::Quiet.curve()), NOW + 2).unwrap()
}

/// A file of one fan, with these lines.
fn one(lines: &str) -> String {
    format!("revision = 1\n[fans.0]\n{lines}\npoints = [[50.0, 0.0], [60.0, 1.0]]\n")
}

#[test]
fn a_speed_is_whole_and_within_bounds() {
    assert_eq!(Rpm::new(1350.4).unwrap().get(), 1350.0);
    assert_eq!(Rpm::new(0.0).unwrap().get(), 0.0);
    assert_eq!(Rpm::new(20_000.0).unwrap().get(), 20_000.0);
    for rpm in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY, -1.0, 20_000.1, 1e300] {
        assert_eq!(Rpm::new(rpm), None, "{rpm}");
    }
}

#[test]
fn settings_survive_a_write_and_a_read() {
    let s = Scratch::new();
    assert_eq!(s.file.read(), Ok(None), "no folder yet");
    s.file.write(&settings()).unwrap();
    assert_eq!(s.file.read(), Ok(Some(settings())));
    s.file.write(&Settings::default()).unwrap();
    assert_eq!(s.file.read(), Ok(Some(Settings::default())), "replaced whole");
    let dir = s.file.path().parent().unwrap().to_owned();
    assert_eq!(fs::read_dir(&dir).unwrap().count(), 1, "nothing is left beside it");
    fs::remove_file(s.file.path()).unwrap();
    assert_eq!(s.file.read(), Ok(None));
}

#[test]
fn the_file_is_beside_the_curves_of_0_4() {
    assert_eq!(SettingsFile::system().path(), Path::new("/Library/Application Support/anemo/settings.toml"));
    assert_eq!(SettingsFile::system().path().parent(), Place::system().file().parent());
    let s = Scratch::new();
    assert_eq!(s.file.path().parent(), Place::below(&s.top, s.owner).file().parent());
    let system = SettingsFile::system();
    assert_eq!((system.top.as_path(), system.owner), (Path::new("/"), 0));
}

#[test]
fn a_file_that_others_could_have_written_is_refused() {
    let s = Scratch::written();
    let (path, dir) = (s.file.path(), s.file.path().parent().unwrap().to_owned());
    let chmod = |path: &Path, mode| fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
    for (what, open, shut) in [(&path, 0o664, 0o644), (&dir, 0o775, 0o755)] {
        chmod(what, open);
        assert!(s.file.read().unwrap_err().contains("can be written by others"), "{what:?}");
        chmod(what, shut);
    }
    chmod(&dir, 0o775);
    assert!(s.file.write(&Settings::default()).is_err(), "nor is it written there");
    chmod(&dir, 0o755);
    let other = SettingsFile { owner: s.owner + 1, ..s.file.clone() };
    assert!(other.read().unwrap_err().contains("does not belong to root"));
    assert!(other.write(&Settings::default()).is_err());
    assert_eq!(s.file.read(), Ok(Some(settings())));

    let target = s.top.join("target");
    fs::rename(&path, &target).unwrap();
    symlink(&target, &path).unwrap();
    assert!(s.file.read().is_err(), "a link");
}

#[test]
fn a_broken_file_is_refused_without_quoting_it() {
    let s = Scratch::written();
    let points = "points = [[50.0, 0.0], [60.0, 1.0]]";
    let long = format!("revision = 1\n[fans.0]\nmode = \"mac\"\npoints = [{}]", "[50.0, 0.5],".repeat(4000));
    for text in [
        "secret [",
        "",
        "revision = \"secret\"",
        "revision = -1",
        "revision = 1\nfans = \"secret\"",
        &one("rpm = 1350"),
        &one("mode = \"fixed\""),
        &one("mode = \"fixed\"\nrpm = nan"),
        &one("mode = \"fixed\"\nrpm = inf"),
        &one("mode = \"fixed\"\nrpm = -1"),
        &one("mode = \"fixed\"\nrpm = 1350.5"),
        &one("mode = \"fixed\"\nrpm = 20001"),
        &one("mode = \"fixed\"\nrpm = 99999999999999999999"),
        &one("mode = \"mac\"\nrpm = 1350"),
        &one("mode = \"mac\"\nsince = -1"),
        "revision = 1\n[fans.0]\nmode = \"mac\"",
        "revision = 1\n[fans.0]\nmode = \"mac\"\npoints = [[nan, 0.0], [60.0, 1.0]]",
        "revision = 1\n[fans.0]\nmode = \"mac\"\npoints = [[50.0, nan], [60.0, 1.0]]",
        "revision = 1\n[fans.0]\nmode = \"mac\"\npoints = [[50.0, 0.5], [60.0, 0.4]]",
        &long,
        &format!("revision = 1\n[fans.10]\nmode = \"mac\"\n{points}"),
        &format!("revision = 1\n[fans.256]\nmode = \"mac\"\n{points}"),
        &format!("revision = 1\n[fans.-1]\nmode = \"mac\"\n{points}"),
        &format!("revision = 1\n[fans.00]\nmode = \"mac\"\n{points}"),
        &format!("revision = 1\n[fans.\"+1\"]\nmode = \"mac\"\n{points}"),
        &format!("revision = 1\n[fans.secret]\nmode = \"mac\"\n{points}"),
    ] {
        fs::write(s.file.path(), text).unwrap();
        let why = s.file.read().unwrap_err();
        assert!(why.ends_with("settings.toml does not hold valid settings"), "{text}: {why}");
    }
    fs::write(s.file.path(), "x".repeat(70_000)).unwrap();
    assert!(s.file.read().unwrap_err().contains("too large"));
}

#[test]
fn an_unknown_mode_in_the_file_is_an_error_and_other_unknown_things_are_not() {
    let auto = parse(&one("mode = \"auto\"\nprofile = \"quiet\""));
    assert_eq!(auto, Err("has a mode that this version does not know"));
    let known = parse(&format!("later = [1]\n{}", one("mode = \"custom\"\nlater = { a = 1 }"))).unwrap();
    assert_eq!(known.fan(0).setting, Setting::Custom);
}

#[test]
fn a_change_counts_once_and_keeps_the_rest() {
    let old = settings();
    let new = old.with_fan(0, fixed(1400.0), None, NOW + 9).unwrap();
    assert_eq!(new.revision(), old.revision() + 1);
    assert_eq!(new.fan(0), FanState { setting: fixed(1400.0), since: Some(NOW + 9), ..old.fan(0) });
    assert_eq!((new.fan(1), new.fan(9)), (old.fan(1), old.fan(9)));

    assert_eq!(new.with_fan(0, fixed(1400.0), None, NOW + 20), Some(new.clone()), "said twice");
    // A fan never set is not listed for being left to the Mac.
    assert_eq!(old.with_fan(2, Setting::Mac, None, NOW + 9), Some(old.clone()));

    let bent = old.with_fan(1, Setting::Custom, Some(Preset::Quiet.curve()), NOW + 9).unwrap();
    assert_eq!(bent.revision(), old.revision() + 1);
    assert_eq!(bent.fan(1).since, old.fan(1).since, "the same setting, with another curve");
    assert_eq!(bent.fan(1).curve, Preset::Quiet.curve());

    assert_eq!(old.with_fan(MAX_FANS, Setting::Mac, None, NOW), None);
}

#[test]
fn all_to_the_mac_keeps_the_curves() {
    let (old, new) = (settings(), settings().with_all_mac(NOW + 9));
    assert_eq!(new.revision(), old.revision() + 1, "one change for all");
    for (index, fan) in old.fans() {
        assert_eq!(new.fan(index).setting, Setting::Mac);
        assert_eq!(new.fan(index).curve, fan.curve);
    }
    assert_eq!(new.fan(9).since, old.fan(9).since, "it was there already");
    assert_eq!(new.with_all_mac(NOW + 20), new);
}

#[test]
fn a_file_of_0_4_moves_over() {
    let s = Scratch::new();
    let place = Place::below(&s.top, s.owner);
    let moved = || Settings::default().with_curves(&place.read().unwrap().unwrap(), NOW);
    let curve = |follow, preset: Preset| FanCurve { follow, curve: preset.curve() };

    place.write(&Curves { fans: [(0, curve(true, Preset::Cool)), (1, curve(false, Preset::Quiet))].into() }).unwrap();
    let before = fs::read(place.file()).unwrap();
    let both = moved();
    assert_eq!(both.fan(0), FanState { setting: Setting::Custom, curve: Preset::Cool.curve(), since: Some(NOW) });
    assert_eq!(both.fan(1), FanState { setting: Setting::Mac, curve: Preset::Quiet.curve(), since: None });
    assert_eq!(both.fan(2), FanState::default());
    s.file.write(&both).unwrap();
    assert_eq!(s.file.read(), Ok(Some(both)));
    assert_eq!(fs::read(place.file()).unwrap(), before, "the old file stays, for going back");

    // Followed with the curve every fan starts with: that is still followed.
    place.write(&Curves { fans: [(1, curve(true, Preset::Balanced))].into() }).unwrap();
    assert_eq!(moved().fan(1).setting, Setting::Custom);
    assert_eq!(moved().fans().count(), 1);

    // A fan that no Mac has does not keep the others from moving.
    place.write(&Curves { fans: [(0, curve(true, Preset::Cool)), (200, curve(true, Preset::Cool))].into() }).unwrap();
    assert_eq!(moved().fans().map(|(index, _)| index).collect::<Vec<_>>(), [0]);

    place.write(&Curves::default()).unwrap();
    assert_eq!(moved(), Settings::default());
}

#[test]
fn curves_brought_in_leave_a_fixed_fan_fixed() {
    let its = |follow| FanCurve { follow, curve: Preset::Quiet.curve() };
    let with = |fans: &[(u8, bool)]| {
        let curves = Curves { fans: fans.iter().map(|(index, follow)| (*index, its(*follow))).collect() };
        settings().with_curves(&curves, NOW + 9)
    };
    let old = settings();

    let new = with(&[(0, false), (1, false), (9, false)]);
    assert_eq!(new.revision(), old.revision() + 1, "one change for all");
    assert_eq!(new.fan(0), FanState { curve: Preset::Quiet.curve(), ..old.fan(0) }, "Fixed, with another curve kept");
    let left = FanState { setting: Setting::Mac, curve: Preset::Quiet.curve(), since: Some(NOW + 9) };
    assert_eq!(new.fan(1), left, "Custom before, not followed any more");
    assert_eq!(new.fan(9), old.fan(9));

    let new = with(&[(0, true), (1, true), (9, true)]);
    let followed = FanState { setting: Setting::Custom, curve: Preset::Quiet.curve(), since: Some(NOW + 9) };
    assert_eq!((new.fan(0), new.fan(9)), (followed.clone(), followed.clone()));
    assert_eq!(new.fan(1), FanState { since: old.fan(1).since, ..followed }, "Custom before too");

    // Not in the file at all: what is kept of a curve stays.
    let new = with(&[]);
    assert_eq!((new.fan(0), new.fan(9)), (old.fan(0), old.fan(9)));
    assert_eq!(new.fan(1), FanState { setting: Setting::Mac, since: Some(NOW + 9), ..old.fan(1) });
}
