use super::bar;

#[test]
fn the_bar_rises_by_eighths_from_cool_to_hot() {
    assert_eq!(bar(-10.0), "▁");
    assert_eq!(bar(20.0), "▁");
    assert_eq!(bar(60.0), "▅");
    assert_eq!(bar(99.0), "█");
    assert_eq!(bar(150.0), "█");
    let mut last = "";
    for c in (20..=100).step_by(10) {
        let b = bar(f64::from(c));
        assert!(b >= last, "{c} °C: {b} after {last}");
        last = b;
    }
}
