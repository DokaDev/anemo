//! The time-series charts: each fan's speed, and the hottest sensor of each charted group,
//! over the chosen window, newest at the right edge ("now"). Each series' current value sits in
//! the title after a dot of its colour: lines that run close share braille cells, and a cell
//! shows only the last series drawn into it.

#[cfg(test)]
mod tests;

use std::time::Duration;

use anemo_core::history::Ring;
use anemo_core::sample::Snapshot;
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::symbols::Marker;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Axis, Chart, Dataset, GraphType};

use super::{group_short, panel_titled};
use crate::app::{App, charted};
use crate::format;
use crate::theme::Theme;

struct Series {
    name: String,
    /// The current value, as the legend shows it.
    value: String,
    color: Color,
    /// The points, split where samples are missing.
    runs: Vec<Vec<(f64, f64)>>,
}

/// A history as chart points: x is seconds before now (negative), samples `step` apart, only
/// those within `window`; split into runs at each gap, so no line crosses one.
fn runs(ring: &Ring, step: f64, window: f64) -> Vec<Vec<(f64, f64)>> {
    let wanted = (window / step).floor() as usize + 1;
    let samples: Vec<Option<f64>> = ring.tail(wanted).collect();
    let newest = samples.len().saturating_sub(1);
    let mut runs = Vec::new();
    let mut run = Vec::new();
    for (i, sample) in samples.into_iter().enumerate() {
        match sample {
            Some(y) => run.push((-((newest - i) as f64) * step, y)),
            None if !run.is_empty() => runs.push(std::mem::take(&mut run)),
            None => {}
        }
    }
    if !run.is_empty() {
        runs.push(run);
    }
    runs
}

fn values(series: &[Series]) -> impl Iterator<Item = f64> + '_ {
    series.iter().flat_map(|s| s.runs.iter().flatten().map(|p| p.1))
}

pub fn fan_speeds(frame: &mut Frame, area: Rect, app: &App, snapshot: &Snapshot) {
    let (step, window) = (app.interval.as_secs_f64(), app.window().as_secs_f64());
    let series: Vec<Series> = snapshot
        .fans
        .iter()
        .filter_map(|fan| {
            let index = usize::from(fan.index);
            Some(Series {
                name: format!("Fan {}", fan.index),
                value: fan.actual.map_or_else(|| "—".to_owned(), format::rpm),
                color: app.theme.fan_series(index),
                runs: runs(app.fan_history(index)?, step, window),
            })
        })
        .collect();
    let (lo, hi) = rpm_bounds(values(&series));
    let labels = [lo, (lo + hi) / 2.0, hi].map(format::kilo).to_vec();
    let title = format!("{}Fan rpm", app.icons.fan_chart());
    draw(frame, area, &app.theme, &title, &series, (lo, hi), labels, app.window());
}

pub fn temperatures(frame: &mut Frame, area: Rect, app: &App, snapshot: &Snapshot) {
    let series = groups(app, snapshot);
    let (lo, hi) = temperature_bounds(values(&series));
    let labels = [lo, (lo + hi) / 2.0, hi].map(|v| format!("{v:.0}°")).to_vec();
    let title = format!("{}Hottest °C", app.icons.hottest());
    draw(frame, area, &app.theme, &title, &series, (lo, hi), labels, app.window());
}

/// The same lines alone, for a pane with few rows: no border, no legend (the figures beside it have
/// its colours), and how far back it reaches in its corner.
pub fn bare_temperatures(frame: &mut Frame, area: Rect, app: &App, snapshot: &Snapshot) {
    let theme = &app.theme;
    let series = groups(app, snapshot);
    let (lo, hi) = temperature_bounds(values(&series));
    let labels = [lo, hi].map(|v| format!("{v:.0}°")).to_vec();
    let chart = Chart::new(datasets(&series))
        .style(theme.text())
        .x_axis(Axis::default().bounds([-app.window().as_secs_f64(), 0.0]))
        .y_axis(Axis::default().bounds([lo, hi]).labels(labels).style(theme.dim()))
        .legend_position(None);
    frame.render_widget(chart, area);
    let back = format!("-{}", format::span(app.window()));
    let left = 5;
    if area.height > 2 && area.width > left + back.len() as u16 {
        let corner = Rect::new(area.x + left, area.bottom() - 1, back.len() as u16, 1);
        frame.render_widget(Line::styled(back, theme.dim()), corner);
    }
}

/// The hottest sensor of each charted group over the window.
fn groups(app: &App, snapshot: &Snapshot) -> Vec<Series> {
    let (step, window) = (app.interval.as_secs_f64(), app.window().as_secs_f64());
    snapshot
        .groups()
        .into_iter()
        .filter(|g| charted(*g))
        .filter_map(|g| {
            Some(Series {
                name: group_short(g).to_owned(),
                value: snapshot.summary(g).max.map_or_else(|| "—".to_owned(), format::celsius),
                color: app.theme.group_series(g),
                runs: runs(app.group_history(g)?, step, window),
            })
        })
        .collect()
}

/// The y range for fan speeds: the window's data with 300 rpm of room, in steps of 500, at
/// least 1,000 tall, so fans a hundred rpm apart at idle land on different rows.
fn rpm_bounds(values: impl Iterator<Item = f64>) -> (f64, f64) {
    let (min, max) = min_max(values);
    if !min.is_finite() {
        return (0.0, 6000.0);
    }
    let lo = (((min - 300.0) / 500.0).floor() * 500.0).max(0.0);
    let hi = (((max + 300.0) / 500.0).ceil() * 500.0).max(lo + 1000.0);
    (lo, hi)
}

/// The y range for temperatures: the data with 5° of room, in tens, at least 30° tall.
fn temperature_bounds(values: impl Iterator<Item = f64>) -> (f64, f64) {
    let (min, max) = min_max(values);
    if !min.is_finite() {
        return (20.0, 100.0);
    }
    let lo = (((min - 5.0) / 10.0).floor() * 10.0).max(0.0);
    let hi = (((max + 5.0) / 10.0).ceil() * 10.0).max(lo + 30.0);
    (lo, hi)
}

fn min_max(values: impl Iterator<Item = f64>) -> (f64, f64) {
    values.fold((f64::INFINITY, f64::NEG_INFINITY), |(lo, hi), v| (lo.min(v), hi.max(v)))
}

fn datasets(series: &[Series]) -> Vec<Dataset<'_>> {
    let lines = series.iter().flat_map(|s| s.runs.iter().map(move |run| (s, run)));
    lines
        .map(|(s, run)| {
            Dataset::default()
                .marker(Marker::Braille)
                .graph_type(GraphType::Line)
                .style(Style::new().fg(s.color))
                .data(run)
        })
        .collect()
}

#[allow(clippy::too_many_arguments)]
fn draw(
    frame: &mut Frame,
    area: Rect,
    theme: &Theme,
    title: &str,
    series: &[Series],
    (lo, hi): (f64, f64),
    y_labels: Vec<String>,
    window: Duration,
) {
    let x_labels =
        vec![format!("-{}", format::span(window)), format!("-{}", format::span(window / 2)), "now".to_owned()];
    // The legend goes in the title, where it covers no data.
    let chart = Chart::new(datasets(series))
        .block(
            panel_titled(legend_title(theme, title, series, usize::from(area.width).saturating_sub(4)))
                .border_style(theme.border()),
        )
        .style(theme.text())
        .x_axis(Axis::default().bounds([-window.as_secs_f64(), 0.0]).labels(x_labels).style(theme.dim()))
        .y_axis(Axis::default().bounds([lo, hi]).labels(y_labels).style(theme.dim()))
        .legend_position(None);
    frame.render_widget(chart, area);
}

/// ` Fan rpm  ● Fan 0 1,352  ● Fan 1 1,459 `: the title, then each series' name and current
/// value after a dot of its colour, as many whole entries as fit in `width` (a title is cut,
/// never a number).
fn legend_title(theme: &Theme, title: &str, series: &[Series], width: usize) -> Line<'static> {
    let mut spans = vec![Span::styled(format!(" {title} "), theme.title())];
    let mut used = Line::from(spans.clone()).width() + 1;
    for s in series {
        let entry = [
            Span::styled(" ● ", Style::new().fg(s.color)),
            Span::styled(format!("{} ", s.name), theme.dim()),
            Span::styled(s.value.clone(), theme.text().add_modifier(Modifier::BOLD)),
        ];
        let entry_w: usize = entry.iter().map(Span::width).sum();
        if used + entry_w > width {
            break;
        }
        used += entry_w;
        spans.extend(entry);
    }
    spans.push(Span::raw(" "));
    Line::from(spans)
}
