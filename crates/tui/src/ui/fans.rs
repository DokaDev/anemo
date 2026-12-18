//! The fans panel: a gauge from each fan's minimum to its maximum, its speed and mode.

use anemo_core::fan::{FanMode, FanReading};
use anemo_core::sample::Snapshot;
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

use super::panel;
use crate::app::App;
use crate::format;
use crate::theme::Theme;

/// `Fan 0 ` before the gauge, ` 5,777 rpm` after it.
const NAME_W: usize = 6;
const SPEED_W: usize = 11;
/// A cell partly filled, by eighths.
const PARTIAL: [&str; 8] = ["", "▏", "▎", "▍", "▌", "▋", "▊", "▉"];

pub fn render(frame: &mut Frame, area: Rect, app: &App, snapshot: &Snapshot) {
    let theme = &app.theme;
    let block = panel(theme, "Fans");
    let inner = block.inner(area);
    frame.render_widget(block, area);
    if snapshot.fans.is_empty() {
        frame.render_widget(Paragraph::new("the SMC reports no fans").style(theme.dim()), inner);
        return;
    }
    let lines: Vec<Line> =
        snapshot.fans.iter().flat_map(|fan| fan_lines(fan, usize::from(inner.width), theme)).collect();
    frame.render_widget(Paragraph::new(lines), inner);
}

fn fan_lines(fan: &FanReading, width: usize, theme: &Theme) -> [Line<'static>; 2] {
    let speed = fan.actual.map_or_else(|| "—".to_owned(), format::rpm);
    let spinning = fan.actual.is_some_and(|a| a > 0.0);
    let mut first = vec![Span::styled(format!("{:<NAME_W$}", format!("Fan {}", fan.index)), theme.text())];
    first.extend(gauge(width.saturating_sub(NAME_W + SPEED_W), fan.fraction(), spinning, theme));
    first.push(Span::styled(format!(" {speed:>6}"), theme.text().add_modifier(Modifier::BOLD)));
    first.push(Span::styled(" rpm", theme.dim()));

    let mode = mode(fan.mode, theme);
    let range = match (fan.min, fan.max) {
        (Some(min), Some(max)) => Some(format!(" · {}–{}", format::rpm(min), format::rpm(max))),
        _ => None,
    };
    let away_from_target = matches!((fan.target, fan.actual), (Some(t), Some(a)) if (t - a).abs() > 100.0);
    let target = fan
        .target
        .filter(|_| fan.mode == Some(FanMode::Manual) || away_from_target)
        .map(|t| format!(" · target {}", format::rpm(t)));
    // Whole parts only, never a cut number; the target before the range, since it is the figure
    // that matters when there is one.
    let room = width.saturating_sub(NAME_W + mode.width());
    let fits = |parts: &[&Option<String>]| {
        parts.iter().map(|p| p.as_ref().map_or(0, |s| s.chars().count())).sum::<usize>() <= room
    };
    let shown: Vec<String> = if fits(&[&target, &range]) {
        [range, target].into_iter().flatten().collect()
    } else if target.is_some() && fits(&[&target]) {
        target.into_iter().collect()
    } else if range.is_some() && target.is_none() && fits(&[&range]) {
        range.into_iter().collect()
    } else {
        Vec::new()
    };
    let mut second = vec![Span::raw(" ".repeat(NAME_W)), mode];
    second.extend(shown.into_iter().map(|s| Span::styled(s, theme.dim())));
    [Line::from(first), Line::from(second)]
}

fn mode(mode: Option<FanMode>, theme: &Theme) -> Span<'static> {
    match mode {
        Some(FanMode::Auto) => Span::styled("auto", theme.dim()),
        Some(FanMode::System) => Span::styled("system", theme.dim()),
        Some(FanMode::Manual) => Span::styled("manual", theme.manual()),
        Some(FanMode::Other(v)) => Span::styled(format!("mode {v}"), theme.manual()),
        None => Span::styled("mode ?", theme.dim()),
    }
}

/// A gauge `width` cells wide, filled to `fraction` by eighths of a cell. Each filled cell takes
/// the colour of its place on the ramp, so a full gauge runs from cool to hot. A fan that spins
/// at its minimum shows a sliver rather than a bare track; an unknown fraction is a dotted track.
pub(crate) fn gauge(width: usize, fraction: Option<f64>, spinning: bool, theme: &Theme) -> Vec<Span<'static>> {
    let Some(fraction) = fraction else {
        return (0..width).map(|_| Span::styled("·", theme.dim())).collect();
    };
    let mut eighths = (fraction.clamp(0.0, 1.0) * width as f64 * 8.0).round() as usize;
    if spinning && width > 0 {
        eighths = eighths.max(1);
    }
    let (full, part) = (eighths / 8, eighths % 8);
    (0..width)
        .map(|i| {
            let colour = Style::new().fg(theme.fan_level((i as f64 + 0.5) / width as f64));
            if i < full {
                Span::styled("█", colour)
            } else if i == full && part > 0 {
                Span::styled(PARTIAL[part], colour)
            } else {
                Span::styled("─", theme.dim())
            }
        })
        .collect()
}
