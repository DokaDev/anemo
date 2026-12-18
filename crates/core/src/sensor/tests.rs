use super::*;

fn group(s: &str) -> Option<Group> {
    classify(Key::parse(s).unwrap())
}

#[test]
fn apple_silicon_prefixes_name_their_group() {
    assert_eq!(group("Tp0a"), Some(Group::CpuPerformance));
    assert_eq!(group("Te05"), Some(Group::CpuEfficiency));
    assert_eq!(group("Tg0U"), Some(Group::Gpu));
    assert_eq!(group("TH0x"), Some(Group::Storage));
    assert_eq!(group("TB0T"), Some(Group::Battery));
    assert_eq!(group("TG0B"), Some(Group::Battery));
}

#[test]
fn other_temperatures_are_other() {
    for k in ["TaLP", "TCMb", "TW0P", "Tf14", "Ts0P", "TR0Z"] {
        assert_eq!(group(k), Some(Group::Other), "{k}");
    }
}

#[test]
fn placeholders_and_non_temperatures_are_not_sensors() {
    assert_eq!(group("Tz11"), None);
    assert_eq!(group("F0Ac"), None);
    assert_eq!(group("ftP0"), None);
    assert_eq!(group("#KEY"), None);
}

#[test]
fn sentinels_are_not_plausible() {
    assert!(plausible(32.6));
    assert!(plausible(6.0));
    assert!(!plausible(0.0));
    assert!(!plausible(-3.1));
    assert!(!plausible(130.0));
}

#[test]
fn slow_coarse_groups_do_not_go_stale() {
    assert!(Group::CpuPerformance.can_go_stale());
    assert!(Group::Gpu.can_go_stale());
    assert!(Group::Other.can_go_stale());
    assert!(!Group::Storage.can_go_stale());
    assert!(!Group::Battery.can_go_stale());
}
