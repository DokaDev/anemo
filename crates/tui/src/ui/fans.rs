//! The fans panel: a gauge from each fan's minimum to its maximum, its speed and mode, what
//! anemo does with it, and which fan the fan keys act on (`▸`); below, when there is room, each
//! fan drawn turning (`fan_art`).

use anemo_core::control::FanControl;
use anemo_core::fan::{FanMode, FanReading};
use anemo_core::sample::Snapshot;
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

use super::{fan_art, panel};
use crate::app::App;
use crate::format;
use crate::theme::Theme;

/// `▸Fan 0 ` before the gauge, ` 5,777 rpm` after it.
const NAME_W: usize = 7;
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
    let lines: Vec<Line> = snapshot
        .fans
        .iter()
        .enumerate()
        .flat_map(|(i, fan)| {
            fan_lines(fan, app.fan_control(fan.index), i == app.selected, usize::from(inner.width), theme)
        })
        .collect();
    let lines_h = u16::try_from(lines.len()).unwrap_or(u16::MAX);
    let [lines_area, art_area] = Layout::vertical([Constraint::Length(lines_h), Constraint::Min(0)]).areas(inner);
    frame.render_widget(Paragraph::new(lines), lines_area);
    if let Some(turning) = fan_art::render(frame, art_area, app, &snapshot.fans) {
        app.set_spin_area(Some(turning));
    }
}

fn fan_lines(
    fan: &FanReading,
    control: Option<FanControl>,
    selected: bool,
    width: usize,
    theme: &Theme,
) -> [Line<'static>; 2] {
    let speed = fan.actual.map_or_else(|| "—".to_owned(), format::rpm);
    let spinning = fan.actual.is_some_and(|a| a > 0.0);
    let (marker, name_style) = if selected { ("▸", theme.heading()) } else { (" ", theme.text()) };
    let mut first = vec![
        Span::styled(marker, theme.heading()),
        Span::styled(format!("{:<w$}", format!("Fan {}", fan.index), w = NAME_W - 1), name_style),
    ];
    first.extend(gauge(width.saturating_sub(NAME_W + SPEED_W), fan.fraction(), spinning, theme));
    first.push(Span::styled(format!(" {speed:>6}"), theme.text().add_modifier(Modifier::BOLD)));
    first.push(Span::styled(" rpm", theme.dim()));

    let held_by_anemo = control.is_some_and(FanControl::owned);
    let mode = match control {
        Some(FanControl::Taking { .. }) => Span::styled("taking", theme.manual()),
        Some(FanControl::Held { .. }) if fan.mode == Some(FanMode::Manual) => Span::styled("held", theme.manual()),
        Some(FanControl::Following { .. }) if fan.mode == Some(FanMode::Manual) => {
            Span::styled("curve", theme.manual())
        }
        Some(FanControl::Following { .. }) => Span::styled("retaking", theme.manual()),
        // The system took it back (a sleep); anemo takes it again shortly.
        Some(FanControl::Held { .. }) => Span::styled("retaking", theme.manual()),
        Some(FanControl::NotBack) => Span::styled("NOT BACK", theme.error()),
        _ => mode(fan.mode, theme),
    };
    let range = match (fan.min, fan.max) {
        (Some(min), Some(max)) => Some(format!(" · {}–{}", format::rpm(min), format::rpm(max))),
        _ => None,
    };
    // anemo's target when it holds or is taking the fan, else the system's when it matters.
    let away_from_target = matches!((fan.target, fan.actual), (Some(t), Some(a)) if (t - a).abs() > 100.0);
    let target = control
        .and_then(FanControl::target)
        .or_else(|| fan.target.filter(|_| fan.mode == Some(FanMode::Manual) || away_from_target))
        .map(|t| format!(" · target {}", format::rpm(t)));
    // Why it is not anemo's, in short; the status line says it in full.
    let (failure, failure_style) = match control {
        Some(FanControl::Failed(_)) => (Some(" · not held".to_owned()), theme.error()),
        _ if fan.mode == Some(FanMode::Manual) && !held_by_anemo => {
            (Some(" · held elsewhere".to_owned()), theme.manual())
        }
        _ => (None, theme.dim()),
    };
    // Whole parts only, never a cut number, by priority: why it is not anemo's, then the
    // target, then the range. They read in the other order.
    let mut room = width.saturating_sub(NAME_W + mode.width());
    let mut keep = |part: &Option<String>| {
        let w = part.as_ref().map_or(0, |p| p.chars().count());
        let fits = part.is_some() && w <= room;
        if fits {
            room -= w;
        }
        fits
    };
    let (show_failure, show_target, show_range) = (keep(&failure), keep(&target), keep(&range));
    let mut second = vec![Span::raw(" ".repeat(NAME_W)), mode];
    if show_range {
        second.extend(range.map(|r| Span::styled(r, theme.dim())));
    }
    if show_target {
        second.extend(target.map(|t| Span::styled(t, theme.dim())));
    }
    if show_failure {
        second.extend(failure.map(|f| Span::styled(f, failure_style)));
    }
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
