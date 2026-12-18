//! The help popup: the keys, and what a `~` means.

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Clear, Paragraph};

use super::panel;
use crate::app::App;

const KEYS: [(&str, &str); 7] = [
    ("q  Esc", "quit"),
    ("?", "this help"),
    ("Tab  1 2", "page: overview, sensors"),
    ("w", "chart window: 1m, 5m, 10m"),
    ("j k  ↓ ↑", "sensors: scroll"),
    ("^d ^u  PgDn PgUp", "sensors: scroll by ten lines"),
    ("g G  Home End", "sensors: first, last"),
];

pub fn render(frame: &mut Frame, area: Rect, app: &App) {
    let theme = &app.theme;
    let mut lines: Vec<Line> = KEYS
        .iter()
        .map(|(keys, what)| {
            Line::from(vec![Span::styled(format!("{keys:>17}  "), theme.heading()), Span::styled(*what, theme.text())])
        })
        .collect();
    lines.push(Line::raw(""));
    lines.push(Line::styled(" 71.6~  held for 30 s: left out of the figures", theme.dim()));
    let width = 56.min(area.width);
    let height = (lines.len() as u16 + 2).min(area.height);
    let popup = Rect { x: area.x + (area.width - width) / 2, y: area.y + (area.height - height) / 2, width, height };
    frame.render_widget(Clear, popup);
    frame.render_widget(Paragraph::new(lines).block(panel(theme, "Keys")), popup);
}
