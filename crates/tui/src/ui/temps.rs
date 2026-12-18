//! The temperatures panel: each group's hottest live sensor, its average and how many sensors
//! are live. The dot is the group's colour in the temperature chart.

use anemo_core::sample::{GroupSummary, Snapshot};
use anemo_core::sensor::Group;
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

use super::{group_label, panel};
use crate::app::App;
use crate::format;
use crate::theme::Theme;

pub fn render(frame: &mut Frame, area: Rect, app: &App, snapshot: &Snapshot) {
    let theme = &app.theme;
    let block = panel(theme, "Temperatures");
    let inner = block.inner(area);
    frame.render_widget(block, area);
    let lines: Vec<Line> =
        Group::ALL.iter().map(|g| snapshot.summary(*g)).filter(|s| s.total > 0).map(|s| line(&s, theme)).collect();
    if lines.is_empty() {
        frame.render_widget(Paragraph::new("no temperature sensors found").style(theme.dim()), inner);
        return;
    }
    frame.render_widget(Paragraph::new(lines), inner);
}

fn line(s: &GroupSummary, theme: &Theme) -> Line<'static> {
    let dot = if s.group == Group::Other { "· " } else { "● " };
    let max = match s.max {
        Some(c) => Span::styled(
            format!("{:>7}", format::celsius(c)),
            Style::new().fg(theme.heat(c)).add_modifier(Modifier::BOLD),
        ),
        None => Span::styled(format!("{:>7}", "—"), theme.dim()),
    };
    let avg = s.avg.map_or_else(String::new, |a| format!("  avg {}", format::celsius(a)));
    Line::from(vec![
        Span::styled(dot, Style::new().fg(theme.group_series(s.group))),
        Span::styled(format!("{:<14}", group_label(s.group)), theme.text()),
        max,
        Span::styled(format!("{avg:<13}"), theme.dim()),
        Span::styled(format!("{:>2}/{}", s.live, s.total), theme.dim()),
    ])
}
