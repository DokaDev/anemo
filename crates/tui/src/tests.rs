use crossterm::Command;

use super::{MouseOff, MouseOn, give_back_mouse};

fn ansi(command: impl Command) -> String {
    let mut out = String::new();
    command.write_ansi(&mut out).unwrap();
    out
}

#[test]
fn the_mouse_is_asked_for_presses_and_drags_only() {
    // Normal and button-event tracking in SGR form; not any-event tracking (1003), which would
    // report every move of the pointer.
    assert_eq!(ansi(MouseOn), "\x1b[?1000h\x1b[?1002h\x1b[?1006h");
}

#[test]
fn giving_the_mouse_back_stops_every_report_anything_asked_for() {
    let off = ansi(MouseOff);
    for mode in ["1000", "1002", "1003", "1006", "1015"] {
        assert!(off.contains(&format!("\x1b[?{mode}l")), "{mode} stays on: {off:?}");
    }
    let mut written = Vec::new();
    give_back_mouse(&mut written).unwrap();
    assert_eq!(String::from_utf8(written).unwrap(), off);
}
