use super::*;

fn ring(samples: &[Option<f64>]) -> Ring {
    let mut ring = Ring::new(100);
    for s in samples {
        ring.push(*s);
    }
    ring
}

#[test]
fn runs_count_back_from_now_and_split_at_gaps() {
    let r = ring(&[Some(1.0), Some(2.0), None, Some(4.0), Some(5.0)]);
    assert_eq!(runs(&r, 1.0, 60.0), [vec![(-4.0, 1.0), (-3.0, 2.0)], vec![(-1.0, 4.0), (-0.0, 5.0)]]);
    assert_eq!(runs(&r, 2.0, 60.0)[0][0], (-8.0, 1.0));
}

#[test]
fn runs_stop_at_the_window() {
    let r = ring(&(0..10).map(|v| Some(f64::from(v))).collect::<Vec<_>>());
    assert_eq!(runs(&r, 1.0, 2.0), [vec![(-2.0, 7.0), (-1.0, 8.0), (-0.0, 9.0)]]);
}

#[test]
fn gaps_at_the_ends_make_no_empty_runs() {
    assert_eq!(runs(&ring(&[None, Some(1.0), None]), 1.0, 60.0), [vec![(-1.0, 1.0)]]);
    assert!(runs(&ring(&[None, None]), 1.0, 60.0).is_empty());
}

#[test]
fn rpm_bounds_fit_the_data_so_close_fans_part() {
    // Two fans at idle on an M3 Pro.
    assert_eq!(rpm_bounds([1339.0, 1460.0].into_iter()), (1000.0, 2000.0));
    assert_eq!(rpm_bounds([1350.0, 5349.0].into_iter()), (1000.0, 6000.0));
    assert_eq!(rpm_bounds([0.0, 100.0].into_iter()), (0.0, 1000.0));
    assert_eq!(rpm_bounds(std::iter::empty()), (0.0, 6000.0));
}

#[test]
fn temperature_bounds_leave_room_in_tens() {
    assert_eq!(temperature_bounds([55.9, 87.8].into_iter()), (50.0, 100.0));
    assert_eq!(temperature_bounds([40.0].into_iter()), (30.0, 60.0));
    assert_eq!(temperature_bounds([3.0, 4.0].into_iter()), (0.0, 30.0));
    assert_eq!(temperature_bounds(std::iter::empty()), (20.0, 100.0));
}

#[test]
fn the_legend_keeps_whole_entries_only() {
    let theme = Theme::new(crate::theme::Depth::TrueColor);
    let series = |name: &str, value: &str| Series {
        name: name.into(),
        value: value.into(),
        color: Color::Reset,
        runs: Vec::new(),
    };
    let all = [series("CPU P", "85.8°"), series("CPU E", "71.9°")];
    let text = |line: Line| line.spans.iter().map(|s| s.content.to_string()).collect::<String>();
    assert_eq!(text(legend_title(&theme, "Hottest °C", &all, 80)), " Hottest °C  ● CPU P 85.8° ● CPU E 71.9° ");
    assert_eq!(text(legend_title(&theme, "Hottest °C", &all, 30)), " Hottest °C  ● CPU P 85.8° ");
    assert_eq!(text(legend_title(&theme, "Hottest °C", &all, 10)), " Hottest °C  ");
}
