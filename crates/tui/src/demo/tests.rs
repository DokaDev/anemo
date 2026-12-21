use ratatui::buffer::Buffer;
use ratatui::layout::Rect;

use super::stamp;
use crate::cli::{Parsed, parse};

#[test]
fn demo_is_written_over_the_badge_at_any_width() {
    for width in [3, 40, 80] {
        let mut buffer = Buffer::empty(Rect::new(0, 0, width, 2));
        buffer.set_string(0, 0, " anemo  1 Overview", ratatui::style::Style::new());
        stamp(&mut buffer);
        let row: String = (0..width).map(|x| buffer[(x, 0)].symbol().to_owned()).collect();
        assert!(row.starts_with(&" DEMO  "[..usize::from(width.min(7))]), "{row:?}");
    }
}

#[test]
fn the_version_says_that_it_is_a_demo() {
    let said = parse(["--version".to_owned()]);
    assert!(matches!(&said, Parsed::Exit(v) if v.ends_with("(demo: simulated Mac, no real fans)")), "{said:?}");
}
