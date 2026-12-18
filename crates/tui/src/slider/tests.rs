use anemo_core::fan::{FanMode, FanReading};
use ratatui::layout::Rect;

use super::{Slider, Slides, shared_range};

fn slider(x: u16, width: u16, low: f64, high: f64) -> Slider {
    Slider {
        slides: Slides::Fan { position: 0, index: 0 },
        lines: Rect::new(1, 2, 44, 2),
        bar: Rect::new(x, 2, width, 1),
        low,
        high,
    }
}

fn fan(index: u8, min: Option<f64>, max: Option<f64>) -> FanReading {
    FanReading { index, actual: Some(2000.0), target: None, min, max, mode: Some(FanMode::Auto) }
}

#[test]
fn the_ends_of_the_bar_are_the_ends_of_the_range() {
    let s = slider(8, 25, 1350.0, 5349.0);
    assert_eq!(s.rpm_at(8), 1350.0);
    assert_eq!(s.rpm_at(32), 5349.0, "the maximum, not rounded past it");
    // The middle column is half way, in tens.
    assert_eq!(s.rpm_at(20), 3350.0);
}

#[test]
fn a_column_off_the_bar_is_its_nearest_end() {
    let s = slider(8, 25, 1350.0, 5349.0);
    assert_eq!(s.rpm_at(0), 1350.0);
    assert_eq!(s.rpm_at(200), 5349.0);
}

#[test]
fn speeds_rise_with_the_column_in_tens() {
    let s = slider(8, 25, 1458.0, 5349.0);
    let mut last = 0.0;
    for column in 8..33 {
        let rpm = s.rpm_at(column);
        assert!(rpm > last, "column {column}: {rpm} after {last}");
        assert!(rpm == 1458.0 || rpm == 5349.0 || rpm % 10.0 == 0.0, "{rpm}");
        assert!((1458.0..=5349.0).contains(&rpm));
        last = rpm;
    }
    assert_eq!(s.rpm_at(8), 1458.0, "the minimum, not rounded past it");
}

#[test]
fn a_bar_one_column_wide_is_its_top() {
    let s = slider(8, 1, 1350.0, 5349.0);
    assert_eq!(s.rpm_at(8), 5349.0);
    assert_eq!(s.rpm_at(3), 5349.0);
}

#[test]
fn presses_hit_the_lines_and_the_bar() {
    let s = slider(8, 25, 1350.0, 5349.0);
    assert!(s.on_lines(1, 2) && s.on_lines(44, 3));
    assert!(!s.on_lines(45, 2) && !s.on_lines(1, 4));
    assert!(s.on_bar(8, 2) && s.on_bar(32, 2));
    assert!(!s.on_bar(7, 2) && !s.on_bar(33, 2) && !s.on_bar(10, 3));
}

#[test]
fn the_fans_share_the_highest_minimum_to_the_lowest_maximum() {
    let fans = [fan(0, Some(1350.0), Some(5349.0)), fan(1, Some(1458.0), Some(5777.0))];
    assert_eq!(shared_range(&fans), Some((1458.0, 5349.0)));
}

#[test]
fn no_shared_range_without_two_fans_known_ranges_that_meet() {
    assert_eq!(shared_range(&[fan(0, Some(1350.0), Some(5349.0))]), None);
    assert_eq!(shared_range(&[]), None);
    assert_eq!(shared_range(&[fan(0, Some(1350.0), Some(5349.0)), fan(1, None, Some(5777.0))]), None);
    assert_eq!(shared_range(&[fan(0, Some(1000.0), Some(2000.0)), fan(1, Some(3000.0), Some(4000.0))]), None);
    assert_eq!(shared_range(&[fan(0, Some(1000.0), Some(2000.0)), fan(1, Some(2000.0), Some(4000.0))]), None);
}
