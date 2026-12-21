use anemo_core::curve::{Point, Preset};

use super::*;

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("anemo-config-{}-{name}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    dir.join("anemo").join("curves.toml")
}

#[test]
fn a_missing_file_is_the_defaults() {
    let curves = load(&scratch("missing")).unwrap();
    assert_eq!(curves, Curves::default());
    assert_eq!(curves.fan(0), FanCurve { curve: Preset::Balanced.curve(), follow: false });
}

#[test]
fn curves_survive_a_save_and_a_load() {
    let path = scratch("round");
    let mut curves = Curves::default();
    curves.fan_mut(0).curve = Preset::Cool.curve();
    curves.fan_mut(0).follow = true;
    curves.fan_mut(1).curve = Curve::new(vec![Point::new(50.0, 0.0), Point::new(80.0, 0.7)]).unwrap();
    save(&path, &curves).unwrap();
    assert_eq!(load(&path).unwrap(), curves);
    let text = fs::read_to_string(&path).unwrap();
    assert!(text.starts_with("# anemo's fan curves"));
    assert!(text.contains("[fans.0]"));
    assert!(!partial_path(&path).exists(), "the temporary file is renamed away");
    // A leftover temporary file (or a link planted there) is replaced, not written through.
    let target = path.parent().unwrap().join("elsewhere");
    fs::write(&target, "untouched").unwrap();
    std::os::unix::fs::symlink(&target, partial_path(&path)).unwrap();
    save(&path, &curves).unwrap();
    assert_eq!(fs::read_to_string(&target).unwrap(), "untouched");
    assert_eq!(load(&path).unwrap(), curves);
    let _ = fs::remove_dir_all(path.parent().unwrap().parent().unwrap());
}

#[test]
fn a_curve_that_breaks_the_rules_is_an_error_in_words() {
    let err = parse("[fans.0]\npoints = [[60.0, 0.5], [50.0, 0.2]]\n").unwrap_err();
    assert!(err.contains("fan 0 breaks the rules"), "{err}");
    let err = parse("[fans.zero]\npoints = [[50.0, 0.0], [60.0, 1.0]]\n").unwrap_err();
    assert!(err.contains("not a fan number"), "{err}");
    assert!(parse("not toml at all [").is_err());
}

#[test]
fn follow_defaults_to_off() {
    let curves = parse("[fans.1]\npoints = [[50.0, 0.0], [60.0, 1.0]]\n").unwrap();
    assert!(!curves.fan(1).follow);
}

#[test]
fn the_file_is_in_the_home_of_the_user_who_was_asked_for_root() {
    let at = |home: &str| path(Some(home.into()));
    assert_eq!(at("/Volumes/x/me"), Some("/Volumes/x/me/.config/anemo/curves.toml".into()));
    // No home came along, or one that says nothing by itself: the usual one.
    assert_eq!(at(""), path(None));
    assert_eq!(at("me"), path(None));
}

#[test]
fn curves_this_version_does_not_understand_are_not_written() {
    let path = scratch("other-version");
    save(&path, &Curves::default()).unwrap();
    let before = fs::read_to_string(&path).unwrap();
    for text in ["fans = 3", "not toml [", "[fans.0]\npoints = []\n"] {
        assert!(write_text(&path, text).is_err(), "{text}");
        assert_eq!(fs::read_to_string(&path).unwrap(), before);
    }
    let newer = render(&Curves { fans: [(1, FanCurve::default())].into() });
    write_text(&path, &newer).unwrap();
    assert_eq!(fs::read_to_string(&path).unwrap(), newer);
    let _ = fs::remove_dir_all(path.parent().unwrap().parent().unwrap());
}

#[test]
fn a_save_after_an_upgrade_goes_through_the_link_to_the_new_version() {
    use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _, symlink};
    let path = scratch("upgrade");
    let dir = path.parent().unwrap();
    fs::create_dir_all(dir).unwrap();
    let meta = fs::metadata(dir).unwrap();
    let user = Invoker { uid: meta.uid(), gid: meta.gid() };
    let link = dir.join("anemo");
    // Stands in for a version of anemo.
    let install = |version: &str, script: &str| {
        let file = dir.join(version);
        fs::write(&file, format!("#!/bin/sh\n{script}\n")).unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o755)).unwrap();
        let _ = fs::remove_file(&link);
        symlink(&file, &link).unwrap();
        file
    };
    let old = install("v1", "exit 9");
    install("v2", "[ \"$1\" = --curves-write ] && exec /bin/cat > \"$2\"");
    fs::remove_file(old).unwrap();
    user.write(&link, &path, "saved").unwrap();
    assert_eq!(fs::read_to_string(&path).unwrap(), "saved");
    // One that does not know the flag: an error, and the file as it was.
    install("v3", "echo unknown argument >&2; exit 2");
    assert!(user.write(&link, &path, "lost").is_err());
    assert_eq!(fs::read_to_string(&path).unwrap(), "saved");
    let _ = fs::remove_dir_all(dir.parent().unwrap());
}
