use std::time::{Duration, Instant};

use super::*;
use crate::smc::fake::FakeSmc;

fn key(s: &str) -> Key {
    Key::parse(s).unwrap()
}

fn reading<'a>(snap: &'a Snapshot, k: &str) -> &'a SensorReading {
    snap.sensors.iter().find(|s| s.key == key(k)).unwrap_or_else(|| panic!("no {k}"))
}

#[test]
fn discovery_finds_the_sensors_in_group_order_without_placeholders() {
    let sampler = Sampler::discover(FakeSmc::m3_pro()).unwrap();
    let keys: Vec<String> = sampler.sensors.iter().map(|s| s.key.to_string()).collect();
    assert_eq!(keys, ["Tp0a", "Tp0b", "Tp0c", "Te05", "Te0H", "Tg0U", "Tg0V", "TH0x", "TB0T", "TG0B", "TaLP", "TaXX"],);
    assert_eq!(sampler.fans.len(), 2);
}

#[test]
fn keys_of_other_types_are_not_sensors() {
    let smc = FakeSmc::m3_pro();
    smc.set_raw("TaCH", "ch8*", b"abcd");
    let sampler = Sampler::discover(smc).unwrap();
    assert!(sampler.sensors.iter().all(|s| s.key != key("TaCH")));
}

#[test]
fn a_sample_reads_fans_with_their_range_and_mode() {
    let mut sampler = Sampler::discover(FakeSmc::m3_pro()).unwrap();
    let snap = sampler.sample(Instant::now());
    let fan1 = &snap.fans[1];
    assert_eq!(fan1.index, 1);
    assert!((fan1.actual.unwrap() - 1495.2).abs() < 0.01);
    assert_eq!(fan1.target, Some(1458.0));
    assert_eq!((fan1.min, fan1.max), (Some(1458.0), Some(5777.0)));
    assert_eq!(fan1.mode, Some(FanMode::Auto));
}

#[test]
fn a_missing_fan_key_leaves_only_that_field_empty() {
    let smc = FakeSmc::m3_pro();
    smc.remove("F0Md");
    let mut sampler = Sampler::discover(smc).unwrap();
    let fan0 = &sampler.sample(Instant::now()).fans[0];
    assert_eq!(fan0.mode, None);
    assert_eq!(fan0.min, Some(1350.0));
}

#[test]
fn no_fnum_means_no_fans() {
    let smc = FakeSmc::m3_pro();
    smc.remove("FNum");
    let mut sampler = Sampler::discover(smc).unwrap();
    assert_eq!(sampler.fans.len(), 0);
    assert!(sampler.sample(Instant::now()).fans.is_empty());
}

#[test]
fn sentinels_read_as_no_temperature_and_ioft_decodes() {
    let mut sampler = Sampler::discover(FakeSmc::m3_pro()).unwrap();
    let snap = sampler.sample(Instant::now());
    assert_eq!(reading(&snap, "TaXX").celsius, None);
    let tg0b = reading(&snap, "TG0B").celsius.unwrap();
    assert!((tg0b - 33.6).abs() < 0.01);
}

#[test]
fn a_sensor_that_holds_its_value_goes_stale_and_comes_back_when_it_moves() {
    let smc = FakeSmc::m3_pro();
    let mut sampler = Sampler::discover(smc).unwrap();
    let t0 = Instant::now();
    sampler.sample(t0);
    let just_before = sampler.sample(t0 + STALE_AFTER - Duration::from_millis(1));
    assert!(!reading(&just_before, "Tp0c").stale);
    let after = sampler.sample(t0 + STALE_AFTER);
    assert!(reading(&after, "Tp0c").stale);
    assert_eq!(reading(&after, "Tp0c").live(), None);
    // A sentinel has no temperature, so it is never called stale.
    assert!(!reading(&after, "TaXX").stale);

    sampler.smc.set_flt("Tp0c", 88.0);
    let moved = sampler.sample(t0 + STALE_AFTER + Duration::from_secs(1));
    assert!(!reading(&moved, "Tp0c").stale);
    assert_eq!(reading(&moved, "Tp0c").live(), Some(88.0));
}

#[test]
fn a_group_summary_covers_live_sensors_only() {
    let mut sampler = Sampler::discover(FakeSmc::m3_pro()).unwrap();
    let t0 = Instant::now();
    sampler.sample(t0);
    let snap = sampler.sample(t0 + Duration::from_secs(1));
    let p = snap.summary(Group::CpuPerformance);
    assert_eq!((p.live, p.total), (3, 3));
    assert!((p.max.unwrap() - 87.8).abs() < 0.01);
    assert_eq!(p.hottest, Some(key("Tp0c")));
    assert!((p.avg.unwrap() - (75.9 + 83.8 + 87.8) / 3.0).abs() < 0.01);

    let other = snap.summary(Group::Other);
    assert_eq!((other.live, other.total), (1, 2));

    // Every P sensor but Tp0a holds its value; Tp0a moves, so it is the only live one.
    sampler.smc.set_flt("Tp0a", 76.0);
    let later = sampler.sample(t0 + STALE_AFTER + Duration::from_secs(1));
    let p = later.summary(Group::CpuPerformance);
    assert_eq!((p.live, p.total), (1, 3));
    assert_eq!(p.max, Some(76.0));
}

#[test]
fn an_empty_group_has_no_figures() {
    let mut sampler = Sampler::discover(FakeSmc::new()).unwrap();
    let snap = sampler.sample(Instant::now());
    let gpu = snap.summary(Group::Gpu);
    assert_eq!((gpu.max, gpu.avg, gpu.hottest, gpu.live, gpu.total), (None, None, None, 0, 0));
}

#[test]
fn fans_whose_speed_does_not_answer_are_left_out() {
    // A misread FNum: four fans claimed, two real.
    let smc = FakeSmc::m3_pro();
    smc.set_u8("FNum", 4);
    let mut sampler = Sampler::discover(smc).unwrap();
    let snap = sampler.sample(Instant::now());
    assert_eq!(snap.fans.iter().map(|f| f.index).collect::<Vec<_>>(), [0, 1]);
}

#[test]
fn the_battery_and_the_ssd_never_go_stale() {
    let mut sampler = Sampler::discover(FakeSmc::m3_pro()).unwrap();
    let t0 = Instant::now();
    sampler.sample(t0);
    let snap = sampler.sample(t0 + STALE_AFTER * 2);
    for k in ["TB0T", "TG0B", "TH0x"] {
        assert!(!reading(&snap, k).stale, "{k}");
    }
    let battery = snap.summary(Group::Battery);
    assert_eq!((battery.live, battery.total), (2, 2));
    assert_eq!(snap.summary(Group::Storage).max, Some(38.0));
}

#[test]
fn a_glitch_neither_restarts_nor_ends_a_hold() {
    let mut sampler = Sampler::discover(FakeSmc::m3_pro()).unwrap();
    let t0 = Instant::now();
    sampler.sample(t0);
    sampler.smc.set_flt("Tp0c", -3.1);
    let glitch = sampler.sample(t0 + Duration::from_secs(20));
    assert_eq!(reading(&glitch, "Tp0c").celsius, None);
    assert!(!reading(&glitch, "Tp0c").stale);
    sampler.smc.set_flt("Tp0c", 87.8);
    let back = sampler.sample(t0 + STALE_AFTER);
    assert!(reading(&back, "Tp0c").stale, "held since t0, through the glitch");
}

#[test]
fn groups_lists_the_groups_with_sensors_in_order() {
    let mut sampler = Sampler::discover(FakeSmc::m3_pro()).unwrap();
    assert_eq!(sampler.sample(Instant::now()).groups(), Group::ALL);
    let empty = Sampler::discover(FakeSmc::new()).unwrap().sample(Instant::now());
    assert!(empty.groups().is_empty());
}
