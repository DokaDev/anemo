use std::time::Duration;

use super::*;

fn curve(points: &[(f64, f64)]) -> Curve {
    Curve::new(points.iter().map(|(c, f)| Point::new(*c, *f)).collect()).unwrap()
}

#[test]
fn presets_are_valid_curves_in_order_of_coolness() {
    for p in Preset::ALL {
        assert!(Curve::new(p.curve().points().to_vec()).is_some(), "{p:?}");
    }
    assert_eq!(Preset::Cool.next(), Preset::Quiet);
    // At an everyday 88 °C on an M3 Pro: Quiet stays low, Cool runs high.
    let at = |p: Preset| p.curve().fraction_at(88.0);
    assert!(at(Preset::Quiet) < 0.1 && at(Preset::Quiet) < at(Preset::Balanced));
    assert!(at(Preset::Balanced) < at(Preset::Cool));
}

#[test]
fn a_curve_is_flat_beyond_its_ends_and_straight_between_points() {
    let c = curve(&[(45.0, 0.0), (60.0, 0.25), (75.0, 0.6), (90.0, 1.0)]);
    assert_eq!(c.fraction_at(20.0), 0.0);
    assert_eq!(c.fraction_at(45.0), 0.0);
    assert!((c.fraction_at(52.5) - 0.125).abs() < 1e-9);
    assert!((c.fraction_at(82.5) - 0.8).abs() < 1e-9);
    assert_eq!(c.fraction_at(90.0), 1.0);
    assert_eq!(c.fraction_at(120.0), 1.0);
    assert_eq!(c.fraction_at(f64::NAN), 0.0);
}

#[test]
fn curves_that_break_the_rules_are_refused() {
    let p = Point::new;
    assert!(Curve::new(vec![p(50.0, 0.0)]).is_none(), "one point");
    assert!(Curve::new(vec![p(50.0, 0.5), p(60.0, 0.4)]).is_none(), "a slower fan when hotter");
    assert!(Curve::new(vec![p(50.0, 0.0), p(50.5, 0.4)]).is_none(), "points too close");
    assert!(Curve::new(vec![p(10.0, 0.0), p(60.0, 0.4)]).is_none(), "too cold");
    assert!(Curve::new(vec![p(50.0, 0.0), p(60.0, 1.2)]).is_none(), "past the maximum");
    assert!(Curve::new((0..9).map(|i| p(30.0 + f64::from(i) * 5.0, 0.0)).collect()).is_none(), "nine points");
    assert!(Curve::new(vec![p(50.0, 0.0), p(60.0, 0.4)]).is_some());
}

#[test]
fn a_nudged_point_stays_between_its_neighbours() {
    let mut c = curve(&[(45.0, 0.0), (60.0, 0.25), (75.0, 0.6), (90.0, 1.0)]);
    c.nudge(1, -100.0, 0.0);
    assert_eq!(c.points()[1].celsius, 46.0, "1° above the point before");
    c.nudge(1, 0.0, 5.0);
    assert_eq!(c.points()[1].fraction, 0.6, "not above the point after");
    c.nudge(0, 0.0, -1.0);
    assert_eq!(c.points()[0].fraction, 0.0);
    c.nudge(3, 100.0, 0.0);
    assert_eq!(c.points()[3].celsius, HIGHEST);
    c.nudge(2, 3.0, -0.05);
    assert_eq!(c.points()[2], Point::new(78.0, 0.6), "the place stays at its neighbour's floor");
    assert!(Curve::new(c.points().to_vec()).is_some(), "still a valid curve");
}

#[test]
fn edits_keep_the_rules_on_a_curve_off_the_grid() {
    // As a hand-edited file may hold it: half degrees and places between hundredths.
    let mut c = curve(&[(50.5, 0.0), (52.5, 0.5), (53.5, 1.0)]);
    assert_eq!(c.insert_after(0), None, "the middle, 51.5, rounds to 52: too close to 52.5");
    let mut d = curve(&[(50.0, 0.0), (60.0, 0.333), (70.0, 0.335), (80.0, 1.0)]);
    d.nudge(1, 0.0, 0.01);
    assert!(d.points()[1].fraction <= 0.335, "rounded, then kept below the next point");
    assert!(Curve::new(d.points().to_vec()).is_some());
    let mut tight = curve(&[(50.0, 0.0), (51.0, 0.5), (52.0, 1.0)]);
    tight.nudge(1, 5.0, 0.0);
    assert_eq!(tight.points()[1].celsius, 51.0, "no room either way: it stays");
    c.nudge(1, -1.0, 0.0);
    assert!(Curve::new(c.points().to_vec()).is_some());
}

#[test]
fn points_are_added_halfway_and_removed_down_to_two() {
    let mut c = curve(&[(45.0, 0.0), (60.0, 0.25), (75.0, 0.6), (90.0, 1.0)]);
    assert_eq!(c.insert_after(0), Some(1));
    assert_eq!(c.points()[1].celsius, 53.0);
    assert!((c.points()[1].fraction - 0.13).abs() < 1e-9, "on the curve as it was");
    assert_eq!(c.insert_after(4), Some(4), "after the last: before it");
    assert_eq!(c.points().len(), 6);
    while c.remove(0) {}
    assert_eq!(c.points().len(), MIN_POINTS);
    assert!(Curve::new(c.points().to_vec()).is_some());
}

#[test]
fn no_point_is_added_without_room_or_past_the_limit() {
    let mut c = curve(&[(50.0, 0.0), (51.0, 0.5)]);
    assert_eq!(c.insert_after(0), None, "1° apart: no room");
    let mut full = Curve::new((0..8).map(|i| Point::new(30.0 + f64::from(i) * 10.0, 0.0)).collect()).unwrap();
    assert_eq!(full.insert_after(0), None);
    c.nudge(1, 10.0, 0.0);
    assert!(c.insert_after(0).is_some());
}

#[test]
fn smoothing_follows_a_reading_over_seconds_whatever_the_interval() {
    let s = Duration::from_secs;
    assert_eq!(smoothed(None, Some(80.0), s(1)), Some(80.0), "it starts at the reading");
    assert_eq!(smoothed(Some(80.0), None, s(1)), Some(80.0), "no reading keeps it");
    assert_eq!(smoothed(None, None, s(1)), None);
    let one = smoothed(Some(80.0), Some(100.0), s(5)).unwrap();
    assert!((one - (80.0 + 20.0 * (1.0 - (-1.0f64).exp()))).abs() < 1e-9, "63% of the way in one time constant");
    // Ten quarter-second steps land where one 2.5 s step does.
    let mut fine = Some(80.0);
    for _ in 0..10 {
        fine = smoothed(fine, Some(100.0), Duration::from_millis(250));
    }
    let coarse = smoothed(Some(80.0), Some(100.0), Duration::from_millis(2500)).unwrap();
    assert!((fine.unwrap() - coarse).abs() < 1e-9);
    assert_eq!(smoothed(Some(80.0), Some(100.0), Duration::ZERO), Some(80.0));
}
