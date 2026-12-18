use std::time::Duration;

use super::*;

#[test]
fn thousands_get_commas() {
    assert_eq!(thousands(0), "0");
    assert_eq!(thousands(999), "999");
    assert_eq!(thousands(1350), "1,350");
    assert_eq!(thousands(1_234_567), "1,234,567");
}

#[test]
fn rpm_rounds_and_never_goes_negative() {
    assert_eq!(rpm(1349.6), "1,350");
    assert_eq!(rpm(-3.0), "0");
}

#[test]
fn temperatures_keep_one_decimal() {
    assert_eq!(celsius(87.84), "87.8°");
    assert_eq!(celsius(5.0), "5.0°");
}

#[test]
fn spans_read_short() {
    assert_eq!(span(Duration::from_secs(30)), "30s");
    assert_eq!(span(Duration::from_secs(60)), "1m");
    assert_eq!(span(Duration::from_secs(150)), "2m30s");
    assert_eq!(span(Duration::from_secs(600)), "10m");
}

#[test]
fn intervals_drop_a_needless_fraction() {
    assert_eq!(interval(Duration::from_secs(1)), "1s");
    assert_eq!(interval(Duration::from_millis(500)), "0.5s");
}

#[test]
fn axis_labels_use_k() {
    assert_eq!(kilo(0.0), "0");
    assert_eq!(kilo(500.0), "500");
    assert_eq!(kilo(1500.0), "1.5k");
    assert_eq!(kilo(6000.0), "6k");
}
