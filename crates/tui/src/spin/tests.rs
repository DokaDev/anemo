use std::time::{Duration, Instant};

use anemo_core::fan::{FanMode, FanReading};

use super::{BLADES, FASTEST, FRAME, MOST_A_STEP, SHAPES, SLOWEST, Spin, start, turns_per_second};

fn fan(index: u8, actual: Option<f64>) -> FanReading {
    FanReading { index, actual, target: None, min: Some(1350.0), max: Some(5350.0), mode: Some(FanMode::Auto) }
}

fn close(a: f64, b: f64) -> bool {
    (a - b).abs() < 1e-9
}

#[test]
fn the_pace_runs_from_slowest_at_the_minimum_to_fastest_at_the_maximum() {
    assert!(close(turns_per_second(&fan(0, Some(1350.0))), SLOWEST));
    assert!(close(turns_per_second(&fan(0, Some(5350.0))), FASTEST));
    assert!(close(turns_per_second(&fan(0, Some(3350.0))), (SLOWEST + FASTEST) / 2.0));
    // Below the minimum (as it settles) and above the maximum stay in bounds.
    assert!(close(turns_per_second(&fan(0, Some(1300.0))), SLOWEST));
    assert!(close(turns_per_second(&fan(0, Some(6000.0))), FASTEST));
    let mut last = 0.0;
    for rpm in (1350..=5350).step_by(100) {
        let pace = turns_per_second(&fan(0, Some(f64::from(rpm))));
        assert!(pace >= last, "{rpm} rpm turns slower than less");
        last = pace;
    }
}

#[test]
fn a_stopped_or_unread_fan_does_not_turn() {
    assert_eq!(turns_per_second(&fan(0, Some(0.0))), 0.0);
    assert_eq!(turns_per_second(&fan(0, None)), 0.0);
    assert_eq!(turns_per_second(&fan(0, Some(-5.0))), 0.0);
}

#[test]
fn a_fan_of_unknown_range_still_turns_within_bounds() {
    let mut f = fan(0, Some(3000.0));
    f.min = None;
    let pace = turns_per_second(&f);
    assert!((SLOWEST..=FASTEST).contains(&pace), "{pace}");
    f.max = Some(1000.0);
    f.min = Some(2000.0); // a range that makes no sense
    let pace = turns_per_second(&f);
    assert!((SLOWEST..=FASTEST).contains(&pace), "{pace}");
}

#[test]
fn a_frame_on_time_at_the_fastest_turns_less_than_the_most_a_step() {
    // So frames on time are never held back, and the most is a third of a blade.
    let per_frame = FASTEST * FRAME.as_secs_f64();
    assert!(per_frame < MOST_A_STEP, "{per_frame} turns a frame");
    assert!(MOST_A_STEP <= 1.0 / f64::from(BLADES) / 3.0 + 1e-12);
}

#[test]
fn a_late_frame_turns_no_more_than_the_most_a_step() {
    // A stall between frames at the fastest pace: up to the time cap, the step stays within a
    // third of a blade, so the blades never seem to jump back.
    for late_ms in [80, 111, 140, 200, 250, 1000] {
        let mut spin = Spin::default();
        let t0 = Instant::now();
        let fans = [fan(0, Some(5350.0))];
        spin.advance(t0, &fans);
        spin.advance(t0 + Duration::from_millis(late_ms), &fans);
        assert!(spin.turn(0) <= MOST_A_STEP + 1e-12, "{late_ms} ms: {}", spin.turn(0));
    }
}

#[test]
fn the_first_step_only_notes_the_time() {
    let mut spin = Spin::default();
    let t0 = Instant::now();
    spin.advance(t0, &[fan(0, Some(5350.0))]);
    assert_eq!(spin.turn(0), 0.0);
    assert!(spin.turning(0));
}

#[test]
fn a_turning_fan_turns_by_its_pace_and_time() {
    let mut spin = Spin::default();
    let t0 = Instant::now();
    let fans = [fan(0, Some(5350.0)), fan(1, Some(1350.0))];
    spin.advance(t0, &fans);
    let (start0, start1) = (spin.turn(0), spin.turn(1));
    spin.advance(t0 + FRAME, &fans);
    let frame = FRAME.as_secs_f64();
    assert!(close(spin.turn(0) - start0, FASTEST * frame), "{}", spin.turn(0));
    assert!(close(spin.turn(1) - start1, SLOWEST * frame), "{}", spin.turn(1));
}

#[test]
fn the_turn_wraps_within_one_turn() {
    let mut spin = Spin::default();
    let t0 = Instant::now();
    let fans = [fan(0, Some(5350.0))];
    spin.advance(t0, &fans);
    for step in 1..=100 {
        spin.advance(t0 + FRAME * step, &fans);
        let turn = spin.turn(0);
        assert!((0.0..1.0).contains(&turn), "{turn}");
    }
}

#[test]
fn a_long_gap_eases_no_more_than_one_step() {
    // After a sleep the pace eases by one step's worth, not by the whole gap: from the slowest,
    // a 30 s gap toward the fastest leaves the pace short of it.
    let mut spin = Spin::default();
    let t0 = Instant::now();
    spin.advance(t0, &[fan(0, Some(1350.0))]);
    let fast = [fan(0, Some(5350.0))];
    spin.advance(t0 + Duration::from_secs(30), &fast);
    let before = spin.turn(0);
    spin.advance(t0 + Duration::from_secs(30) + Duration::from_millis(10), &fast);
    let pace = (spin.turn(0) - before) / 0.01;
    assert!(pace > SLOWEST && pace < FASTEST - 0.1, "{pace}");
}

#[test]
fn a_time_that_goes_back_turns_nothing() {
    let mut spin = Spin::default();
    let t0 = Instant::now() + Duration::from_secs(1);
    let fans = [fan(0, Some(5350.0))];
    spin.advance(t0, &fans);
    spin.advance(t0 - Duration::from_millis(500), &fans);
    assert_eq!(spin.turn(0), 0.0);
}

#[test]
fn the_pace_eases_toward_a_new_speed() {
    let mut spin = Spin::default();
    let t0 = Instant::now();
    spin.advance(t0, &[fan(0, Some(1350.0))]);
    let fast = [fan(0, Some(5350.0))];
    // One frame on, the pace has moved toward the fastest but is not there yet.
    spin.advance(t0 + FRAME, &fast);
    let turned = spin.turn(0);
    assert!(turned > SLOWEST * FRAME.as_secs_f64() && turned < FASTEST * FRAME.as_secs_f64(), "{turned}");
    // A few seconds on, it is there: a frame turns as far as the fastest pace does.
    let mut t = t0 + FRAME;
    for _ in 0..60 {
        t += FRAME;
        spin.advance(t, &fast);
    }
    let before = spin.turn(0);
    spin.advance(t + FRAME, &fast);
    let step = (spin.turn(0) - before).rem_euclid(1.0);
    assert!(close(step, FASTEST * FRAME.as_secs_f64()), "{step}");
}

#[test]
fn a_fan_that_stops_comes_to_rest() {
    let mut spin = Spin::default();
    let t0 = Instant::now();
    spin.advance(t0, &[fan(0, Some(3000.0))]);
    let stopped = [fan(0, Some(0.0))];
    let mut t = t0;
    for _ in 0..100 {
        t += FRAME;
        spin.advance(t, &stopped);
    }
    assert!(!spin.turning(0), "the drawing still turns, and the screen never rests");
    let rest = spin.turn(0);
    spin.advance(t + FRAME, &stopped);
    assert_eq!(spin.turn(0), rest);
}

#[test]
fn an_unknown_fan_neither_turns_nor_is_turned() {
    let spin = Spin::default();
    assert_eq!(spin.turn(7), 0.0);
    assert!(!spin.turning(7));
}

#[test]
fn neighbours_start_half_a_blade_apart() {
    let mut spin = Spin::default();
    spin.advance(Instant::now(), &[fan(0, Some(2000.0)), fan(1, Some(2000.0))]);
    assert_eq!(spin.turn(0), 0.0);
    assert!(close(spin.turn(1), 0.5 / f64::from(BLADES)));
    for index in 0..=u8::MAX {
        assert!((0.0..1.0).contains(&start(index)), "{index}");
    }
}

#[test]
fn a_stepped_drawing_moves_with_the_one_cell_one_and_never_seems_to_turn_back() {
    let mut spin = Spin::default();
    let fans = [fan(0, Some(1350.0)), fan(1, Some(5000.0))];
    let mut now = Instant::now();
    spin.advance(now, &fans);
    let blade = 1.0 / f64::from(BLADES);
    let mut turned = [0, 0];
    for _ in 0..200 {
        let before = [0, 1].map(|i| (spin.shape(i), spin.stepped(i)));
        now += FRAME;
        spin.advance(now, &fans);
        for (i, (shape, turn)) in before.into_iter().enumerate() {
            // The drawing looks the same a blade on: how far it seems to have turned.
            let step = (spin.stepped(i as u8) - turn).rem_euclid(blade);
            let step = if blade - step < 1e-9 { 0.0 } else { step };
            if spin.shape(i as u8) == shape {
                assert!(step.abs() < 1e-9, "it moved without a new shape: {step}");
            } else {
                assert!((step - blade / 4.0).abs() < 1e-9, "from shape {shape}: {step}");
                turned[i] += 1;
            }
        }
    }
    assert!(turned.iter().all(|n| *n > SHAPES), "both went all the way round: {turned:?}");
}
