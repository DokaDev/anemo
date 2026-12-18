//! The sensors page: every temperature sensor, by group, in a grid that fills the width,
//! coloured by heat, under a heading with the group's count and hottest live value. A value
//! marked `~` has held for `sample::STALE_AFTER` and is left out of the group's figures. It
//! scrolls (j/k).

use anemo_core::sample::{SensorReading, Snapshot};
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

/// `Tp0a 75.9  `: the key, a space and a value padded to six.
const CELL_W: u16 = 11;

pub fn render(frame: &mut Frame, area: Rect, app: &App, snapshot: &Snapshot) {
    let theme = &app.theme;
    let block = panel(theme, format!("Sensors · {}", snapshot.sensors.len()))
        .title_bottom(Line::styled(" j/k scroll · g/G ends ", theme.dim()).right_aligned());
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let per_row = usize::from((inner.width / CELL_W).max(1));
    let mut lines = Vec::new();
    for group in Group::ALL {
        let sensors: Vec<&SensorReading> = snapshot.sensors.iter().filter(|s| s.group == group).collect();
        if sensors.is_empty() {
            continue;
        }
        let mut heading = vec![
            Span::styled(group_label(group), theme.heading()),
            Span::styled(format!(" · {}", sensors.len()), theme.dim()),
        ];
        if let Some(max) = snapshot.summary(group).max {
            heading.push(Span::styled(" · max ", theme.dim()));
            heading.push(Span::styled(format::celsius(max), Style::new().fg(theme.heat(max))));
        }
        lines.push(Line::from(heading));
        for row in sensors.chunks(per_row) {
            lines.push(Line::from(row.iter().flat_map(|s| cell(s, theme)).collect::<Vec<_>>()));
        }
    }
    let max = u16::try_from(lines.len()).unwrap_or(u16::MAX).saturating_sub(inner.height);
    app.set_scroll_max(max);
    frame.render_widget(Paragraph::new(lines).scroll((app.scroll.min(max), 0)), inner);
}

fn cell(s: &SensorReading, theme: &Theme) -> [Span<'static>; 2] {
    let value = match (s.celsius, s.stale) {
        (Some(c), false) => Span::styled(format!("{:<6}", format!("{c:.1}")), Style::new().fg(theme.heat(c))),
        (Some(c), true) => {
            Span::styled(format!("{:<6}", format!("{c:.1}~")), theme.dim().add_modifier(Modifier::ITALIC))
        }
        (None, _) => Span::styled(format!("{:<6}", "—"), theme.dim()),
    };
    [Span::styled(format!("{} ", s.key), theme.dim()), value]
}
