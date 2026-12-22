use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Style};

use super::stamp;
use crate::cli::{Parsed, parse};

/// What `stamp` makes of `rows`, whose `!` are in the colour of what is wrong.
fn stamped(rows: &[&str]) -> Vec<String> {
    let wrong = Style::new().fg(Color::Red);
    let width = rows[0].chars().count() as u16;
    let mut buffer = Buffer::empty(Rect::new(0, 0, width, rows.len() as u16));
    for (y, row) in (0..).zip(rows) {
        buffer.set_string(0, y, row, Style::new());
        for x in (0..).zip(row.chars()).filter(|(_, c)| *c == '!').map(|(x, _)| x) {
            buffer[(x, y)].set_style(wrong);
        }
    }
    stamp(&mut buffer, wrong);
    (0..buffer.area.height).map(|y| (0..width).map(|x| buffer[(x, y)].symbol()).collect()).collect()
}

#[test]
fn demo_is_written_over_the_badge_of_the_header() {
    assert_eq!(
        stamped(&[" anemo   1 Overview", "                   "]),
        [" DEMO    1 Overview", "                   "]
    );
}

#[test]
fn without_a_header_demo_hides_nothing_or_the_least() {
    let free = stamped(&["▸⣷ Fan 0  1,349 rpm      ", " ! Fan 1  1,495 rpm      "]);
    assert_eq!(free, ["▸⣷ Fan 0  1,349 rpm DEMO ", " ! Fan 1  1,495 rpm      "]);
    // No room: over words, not a speed, nor what is wrong.
    assert_eq!(stamped(&["⣷ Fan 0 1,349 rpm  ! Fan 1 1,495 rpm"]), ["⣷ Fan 0 1,349 rDEMO! Fan 1 1,495 rpm"]);
    assert_eq!(stamped(&["!1,349 1,495"])[0].chars().next(), Some('!'));
    for width in 1..=4 {
        assert_eq!(stamped(&[&"1,349"[..width]]), [&"DEMO"[..width]]);
    }
}

#[test]
fn the_version_says_that_it_is_a_demo() {
    let said = parse(["--version".to_owned()]);
    assert!(matches!(&said, Parsed::Exit(v) if v.ends_with("(demo: simulated Mac, no real fans)")), "{said:?}");
}
