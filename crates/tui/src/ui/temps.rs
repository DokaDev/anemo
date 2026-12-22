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

use super::{group_label, group_short, panel};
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
    if snapshot.sensors.is_empty() {
        frame.render_widget(Paragraph::new("no temperature sensors found").style(theme.dim()), inner);
        return;
    }
    column(frame, inner, app, snapshot);
}

/// The groups' temperatures in `area`, a line each.
pub(super) fn column(frame: &mut Frame, area: Rect, app: &App, snapshot: &Snapshot) {
    let width = usize::from(area.width);
    let lines = groups(snapshot, usize::from(area.height)).into_iter().map(|s| match width {
        FIXED_W.. => line(&s, width, app),
        _ => Line::from(short(&s, app)),
    });
    frame.render_widget(Paragraph::new(lines.collect::<Vec<_>>()), area);
}

/// The groups there is room for: in their order when that is all of them, else by need. Other is left
/// out then: its parts have nothing to do with each other.
fn groups(snapshot: &Snapshot, room: usize) -> Vec<GroupSummary> {
    let groups = snapshot.groups();
    if groups.len() <= room {
        return groups.into_iter().map(|g| snapshot.summary(g)).collect();
    }
    let mut groups = by_need(snapshot, |groups| groups.len() <= room);
    groups.truncate(room);
    groups
}

/// The charted groups for where there may be no room for all, by whether some of them `fit`: a kind of
/// core that does not read first, then the hottest, then what else does not read, then the others. The
/// hottest is first where there is room for it but not for both: cores that only rest do not read
/// either.
pub(super) fn by_need(snapshot: &Snapshot, fit: impl Fn(&[GroupSummary]) -> bool) -> Vec<GroupSummary> {
    let charted = snapshot.groups().into_iter().filter(|g| charted(*g));
    let mut groups: Vec<GroupSummary> = charted.map(|g| snapshot.summary(g)).collect();
    groups.sort_by(|a, b| b.max.unwrap_or(f64::MIN).total_cmp(&a.max.unwrap_or(f64::MIN)));
    let hottest = groups.first().filter(|s| s.max.is_some()).map(|s| s.group);
    groups.sort_by_key(|s| match s.max {
        None if is_cpu(s.group) => 0,
        Some(_) if Some(s.group) == hottest => 1,
        None => 2,
        Some(_) => 3,
    });
    if let Some(at) = groups.iter().position(|s| s.max.is_some())
        && !fit(&groups[..=at])
        && fit(&groups[at..=at])
    {
        groups[..=at].rotate_right(1);
    }
    groups
}

pub(super) fn is_cpu(group: Group) -> bool {
    matches!(group, Group::CpuPerformance | Group::CpuEfficiency)
}

/// `CPU P 87.8°`: for where a line is too much.
pub(super) fn short(s: &GroupSummary, app: &App) -> Vec<Span<'static>> {
    let theme = &app.theme;
    let max = match s.max {
        Some(c) => Span::styled(format::celsius(c), Style::new().fg(theme.heat(c)).add_modifier(Modifier::BOLD)),
        None => Span::styled("—", theme.dim()),
    };
    vec![Span::styled(format!("{} ", group_short(s.group)), Style::new().fg(theme.group_series(s.group))), max]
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
