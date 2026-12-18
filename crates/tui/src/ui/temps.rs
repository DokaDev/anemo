//! The temperatures panel: each group's hottest live sensor, its average (for Other, which
//! sensor that is) and how many sensors are live. The dot (or the group's icon) is the group's
//! colour in the chart.

use anemo_core::sample::{GroupSummary, Snapshot};
use anemo_core::sensor::Group;
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

use super::{group_label, panel};
use crate::app::{App, charted};
use crate::format;

/// The dot, the label and the hottest value: always shown.
const FIXED_W: usize = 2 + 14 + 7;
/// The average (or, for Other, the hottest key), padded.
const DETAIL_W: usize = 13;

pub fn render(frame: &mut Frame, area: Rect, app: &App, snapshot: &Snapshot) {
    let theme = &app.theme;
    let block = panel(theme, format!("{}Temperatures", app.icons.sensors()));
    let inner = block.inner(area);
    frame.render_widget(block, area);
    let lines: Vec<Line> =
        snapshot.groups().into_iter().map(|g| line(&snapshot.summary(g), usize::from(inner.width), app)).collect();
    if lines.is_empty() {
        frame.render_widget(Paragraph::new("no temperature sensors found").style(theme.dim()), inner);
        return;
    }
    frame.render_widget(Paragraph::new(lines), inner);
}

fn line(s: &GroupSummary, width: usize, app: &App) -> Line<'static> {
    let theme = &app.theme;
    // The group's icon in its chart colour, else a dot of it.
    let dot = match app.icons.group(s.group) {
        "" if charted(s.group) => "● ",
        "" => "· ",
        icon => icon,
    };
    let max = match s.max {
        Some(c) => Span::styled(
            format!("{:>7}", format::celsius(c)),
            Style::new().fg(theme.heat(c)).add_modifier(Modifier::BOLD),
        ),
        None => Span::styled(format!("{:>7}", "—"), theme.dim()),
    };
    // Other mixes unrelated parts, so which sensor is hottest says more than an average.
    let detail = if s.group == Group::Other {
        s.hottest.map(|k| format!("  at {k}"))
    } else {
        s.avg.map(|a| format!("  avg {}", format::celsius(a)))
    }
    .unwrap_or_default();
    let count = format!(" {:>3}/{}", s.live, s.total);
    let mut spans = vec![
        Span::styled(dot, Style::new().fg(theme.group_series(s.group))),
        Span::styled(format!("{:<14}", group_label(s.group)), theme.text()),
        max,
    ];
    // Whole parts only, never a cut number: the detail goes first, then the count.
    let room = width.saturating_sub(FIXED_W);
    let count_w = count.chars().count();
    if DETAIL_W + count_w <= room {
        spans.push(Span::styled(format!("{detail:<DETAIL_W$}"), theme.dim()));
        spans.push(Span::styled(count, theme.dim()));
    } else if count_w <= room {
        spans.push(Span::styled(count, theme.dim()));
    }
    Line::from(spans)
}
