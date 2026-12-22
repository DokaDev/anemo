//! The sensors page: every temperature sensor, by group, in a grid that fills the width, with
//! room inside the border and between cells. Each group opens with a heading (its icon, name,
//! how many sensors, average and hottest live value, then a rule to the edge) and its sensors
//! follow: the key, a bar for how hot, and the value, coloured by heat. A blank line comes before
//! the next group. A value marked `~` has held for `sample::STALE_AFTER` and is left out of the
//! group's figures. It scrolls (j/k, the wheel).
//!
//! ```text
//!  󰻠 CPU · P cores · 48 sensors · avg 68.2° · max 83.0° ──────────────────────
//!  Tp04 ▅  64.2°   Tp05 ▆  70.8°   Tp06 ▆  73.2°   Tp0C ▅  64.3°
//!
//!  󰘚 CPU · E cores · 13 sensors · avg 61.6° · max 71.2° ──────────────────────
//! ```

#[cfg(test)]
mod tests;

use anemo_core::sample::{GroupSummary, SensorReading, Snapshot};
use anemo_core::sensor::Group;
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Padding, Paragraph};

use super::{group_label, panel};
use crate::app::App;
use crate::format;
use crate::theme::Theme;

/// SMC keys are four characters.
const KEY_W: usize = 4;
/// `Tp0c ▇  87.8°`: the key, the bar, the value right-aligned in five, and its mark.
pub(super) const CELL_W: usize = KEY_W + 1 + 1 + 1 + 5 + 1;
/// The room between cells.
const GAP: usize = 3;
/// The bar, by eighths, over this range of °C.
const BARS: [&str; 8] = ["▁", "▂", "▃", "▄", "▅", "▆", "▇", "█"];
const BAR_COOL: f64 = 20.0;
const BAR_HOT: f64 = 100.0;
/// The fewest rows the page keeps under the fan strip: the border and ten lines, so `^d`, which
/// moves by ten, passes over none.
pub(super) const ROWS: u16 = 2 + 10;

pub fn render(frame: &mut Frame, area: Rect, app: &App, snapshot: &Snapshot) {
    let theme = &app.theme;
    let title = format!("{}Sensors · {}", app.icons.sensors(), snapshot.sensors.len());
    let block = panel(theme, title).padding(Padding::horizontal(1));
    let inner = block.inner(area);
    frame.render_widget(block, area);
    list(frame, inner, app, snapshot);
}

/// The sensors themselves, in the whole of `inner`.
pub(super) fn list(frame: &mut Frame, inner: Rect, app: &App, snapshot: &Snapshot) {
    let theme = &app.theme;
    let width = usize::from(inner.width);
    let per_row = ((width + GAP) / (CELL_W + GAP)).max(1);
    let mut lines = Vec::new();
    for group in snapshot.groups() {
        if !lines.is_empty() {
            lines.push(Line::default());
        }
        let sensors: Vec<&SensorReading> = snapshot.sensors.iter().filter(|s| s.group == group).collect();
        lines.push(heading(group, &snapshot.summary(group), sensors.len(), width, app));
        for row in sensors.chunks(per_row) {
            let mut spans = Vec::new();
            for (i, s) in row.iter().enumerate() {
                if i > 0 {
                    spans.push(Span::raw(" ".repeat(GAP)));
                }
                spans.extend(cell(s, theme));
            }
            lines.push(Line::from(spans));
        }
    }
    let max = u16::try_from(lines.len()).unwrap_or(u16::MAX).saturating_sub(inner.height);
    app.set_scroll_max(max);
    frame.render_widget(Paragraph::new(lines).scroll((app.scroll.min(max), 0)), inner);
}

/// The group's icon in its chart colour, its name, how many sensors, the average and the
/// hottest live value, then a rule to the edge.
fn heading(group: Group, summary: &GroupSummary, count: usize, width: usize, app: &App) -> Line<'static> {
    let theme = &app.theme;
    let mut spans = vec![
        Span::styled(app.icons.group(group), Style::new().fg(theme.group_series(group))),
        Span::styled(group_label(group), theme.heading()),
        Span::styled(format!(" · {count} {}", if count == 1 { "sensor" } else { "sensors" }), theme.dim()),
    ];
    for (word, value, bold) in [("avg", summary.avg, false), ("max", summary.max, true)] {
        if let Some(c) = value {
            let style = Style::new().fg(theme.heat(c));
            spans.push(Span::styled(format!(" · {word} "), theme.dim()));
            spans.push(Span::styled(format::celsius(c), if bold { style.add_modifier(Modifier::BOLD) } else { style }));
        }
    }
    let used: usize = spans.iter().map(Span::width).sum();
    if width > used + 2 {
        spans.push(Span::styled(format!(" {}", "─".repeat(width - used - 1)), theme.border()));
    }
    Line::from(spans)
}

/// A sensor: its key, a bar for how hot and its value, coloured by heat; a held value is dim and
/// marked `~`, an unread one is a dash.
fn cell(s: &SensorReading, theme: &Theme) -> [Span<'static>; 3] {
    let key = Span::styled(format!("{:<KEY_W$} ", s.key), theme.dim());
    let value = |c: f64| format!("{:>5}", format!("{c:.1}"));
    match (s.celsius, s.stale) {
        (Some(c), false) => {
            let heat = Style::new().fg(theme.heat(c));
            [key, Span::styled(format!("{} ", bar(c)), heat), Span::styled(format!("{}°", value(c)), heat)]
        }
        (Some(c), true) => [
            key,
            Span::styled(format!("{} ", bar(c)), theme.dim()),
            Span::styled(format!("{}~", value(c)), theme.dim().add_modifier(Modifier::ITALIC)),
        ],
        (None, _) => [key, Span::raw("  "), Span::styled(format!("{:>5} ", "—"), theme.dim())],
    }
}

/// The bar for a temperature: an eighth more per eighth of the way from cool to hot.
fn bar(celsius: f64) -> &'static str {
    let place = ((celsius - BAR_COOL) / (BAR_HOT - BAR_COOL)).clamp(0.0, 1.0);
    BARS[((place * 8.0) as usize).min(BARS.len() - 1)]
}
