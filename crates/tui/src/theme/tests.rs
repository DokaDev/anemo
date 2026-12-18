use super::*;

#[test]
fn the_ramp_holds_its_ends() {
    assert_eq!(ramp(20.0), CYAN);
    assert_eq!(ramp(35.0), CYAN);
    assert_eq!(ramp(95.0), RED);
    assert_eq!(ramp(120.0), RED);
    assert_eq!(ramp(f64::NAN), CYAN);
}

#[test]
fn the_ramp_hits_its_stops_and_blends_between_them() {
    assert_eq!(ramp(50.0), GREEN);
    assert_eq!(ramp(65.0), YELLOW);
    assert_eq!(ramp(80.0), ORANGE);
    // Halfway from green (80, 250, 123) to yellow (241, 250, 140).
    assert_eq!(ramp(57.5), (161, 250, 132));
}

#[test]
fn fan_levels_run_from_cool_to_hot() {
    let theme = Theme::new(Depth::TrueColor);
    assert_eq!(theme.fan_level(0.0), Color::Rgb(CYAN.0, CYAN.1, CYAN.2));
    assert_eq!(theme.fan_level(1.0), Color::Rgb(RED.0, RED.1, RED.2));
    assert_eq!(theme.fan_level(7.0), theme.fan_level(1.0));
}

#[test]
fn xterm_colours_are_the_nearest() {
    assert_eq!(to_xterm256((0, 0, 0)), 16);
    assert_eq!(to_xterm256((255, 0, 0)), 196);
    assert_eq!(to_xterm256((255, 255, 255)), 231);
    assert_eq!(to_xterm256((128, 128, 128)), 244);
    assert_eq!(to_xterm256(RED), 203);
}

#[test]
fn indexed_depth_maps_every_colour() {
    let theme = Theme::new(Depth::Indexed);
    assert!(matches!(theme.heat(70.0), Color::Indexed(_)));
    assert!(matches!(theme.text().fg, Some(Color::Indexed(_))));
}

#[test]
fn truecolor_comes_from_colorterm() {
    assert_eq!(Depth::from_colorterm(Some("truecolor")), Depth::TrueColor);
    assert_eq!(Depth::from_colorterm(Some("24bit")), Depth::TrueColor);
    assert_eq!(Depth::from_colorterm(Some("yes")), Depth::Indexed);
    assert_eq!(Depth::from_colorterm(None), Depth::Indexed);
}
