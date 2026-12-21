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
