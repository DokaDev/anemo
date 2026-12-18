use super::*;

#[test]
fn points_count_back_from_now_and_skip_gaps() {
    let mut ring = Ring::new(10);
    for v in [Some(1.0), None, Some(3.0), Some(4.0)] {
        ring.push(v);
    }
    assert_eq!(points(&ring, 1.0, 60.0), [(-3.0, 1.0), (-1.0, 3.0), (-0.0, 4.0)]);
    assert_eq!(points(&ring, 2.0, 60.0)[0], (-6.0, 1.0));
}

#[test]
fn points_stop_at_the_window() {
    let mut ring = Ring::new(10);
    for v in 0..10 {
        ring.push(Some(f64::from(v)));
    }
    assert_eq!(points(&ring, 1.0, 2.0), [(-2.0, 7.0), (-1.0, 8.0), (-0.0, 9.0)]);
}

#[test]
fn temperature_bounds_leave_room_in_tens() {
    assert_eq!(temperature_bounds([55.9, 87.8].into_iter()), (50.0, 100.0));
    assert_eq!(temperature_bounds([40.0].into_iter()), (30.0, 60.0));
    assert_eq!(temperature_bounds([3.0, 4.0].into_iter()), (0.0, 30.0));
    assert_eq!(temperature_bounds(std::iter::empty()), (20.0, 100.0));
}
