use super::*;

fn reading(actual: f64) -> FanReading {
    FanReading {
        index: 0,
        actual: Some(actual),
        target: Some(actual),
        min: Some(1350.0),
        max: Some(5349.0),
        mode: Some(FanMode::Auto),
    }
}

#[test]
fn modes_come_from_their_raw_values() {
    assert_eq!(FanMode::from_raw(0), FanMode::Auto);
    assert_eq!(FanMode::from_raw(1), FanMode::Manual);
    assert_eq!(FanMode::from_raw(3), FanMode::System);
    assert_eq!(FanMode::from_raw(2), FanMode::Other(2));
}

#[test]
fn the_fraction_runs_from_min_to_max() {
    assert_eq!(reading(1350.0).fraction(), Some(0.0));
    assert_eq!(reading(5349.0).fraction(), Some(1.0));
    let half = reading(3349.5).fraction().unwrap();
    assert!((half - 0.5).abs() < 1e-9);
}

#[test]
fn the_fraction_is_clamped_and_needs_a_range() {
    // Just below the minimum, as a fan reads while it settles.
    assert_eq!(reading(1324.0).fraction(), Some(0.0));
    assert_eq!(reading(6000.0).fraction(), Some(1.0));
    let mut r = reading(1500.0);
    r.max = r.min;
    assert_eq!(r.fraction(), None);
    r.max = None;
    assert_eq!(r.fraction(), None);
}
