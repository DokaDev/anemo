//! The time-series charts: each fan's speed, and the hottest sensor of each group, over the
//! chosen window, newest at the right edge ("now").

#[cfg(test)]
mod tests;

use std::time::Duration;

use anemo_core::history::Ring;
use anemo_core::sample::Snapshot;
use anemo_core::sensor::Group;
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Color, Style};
use ratatui::symbols::Marker;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Axis, Chart, Dataset, GraphType};

use super::{group_short, panel_titled};
use crate::app::App;
use crate::format;
use crate::theme::Theme;

struct Series {
    name: String,
    color: Color,
    points: Vec<(f64, f64)>,
}

/// A history as chart points: x is seconds before now (negative), samples `step` apart; only
/// those within `window`, and gaps left out.
fn points(ring: &Ring, step: f64, window: f64) -> Vec<(f64, f64)> {
    let n = ring.len();
    ring.tail(n)
        .enumerate()
        .filter_map(|(i, v)| {
            let age = (n - 1 - i) as f64 * step;
            if age > window {
                return None;
            }
            v.map(|y| (-age, y))
        })
        .collect()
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
                color: app.theme.fan_series(index),
                points: points(app.fan_history(index)?, step, window),
            })
        })
        .collect();
    // Up to the highest maximum among the fans, in whole thousands, so a fan at full speed
    // touches the top.
    let highest = snapshot.fans.iter().filter_map(|f| f.max).chain(values(&series)).fold(0.0, f64::max);
    let top = if highest > 0.0 { (highest / 1000.0).ceil() * 1000.0 } else { 6000.0 };
    let labels = [0.0, top / 2.0, top].map(format::kilo).to_vec();
    draw(frame, area, &app.theme, "Fan speed · rpm", &series, (0.0, top), labels, app.window());
}

pub fn temperatures(frame: &mut Frame, area: Rect, app: &App, snapshot: &Snapshot) {
    let (step, window) = (app.interval.as_secs_f64(), app.window().as_secs_f64());
    let series: Vec<Series> = Group::ALL
        .iter()
        .filter(|g| **g != Group::Other && snapshot.summary(**g).total > 0)
        .filter_map(|g| {
            Some(Series {
                name: group_short(*g).to_owned(),
                color: app.theme.group_series(*g),
                points: points(app.group_history(*g)?, step, window),
            })
        })
        .collect();
    let (lo, hi) = temperature_bounds(values(&series));
    let labels = [lo, (lo + hi) / 2.0, hi].map(|v| format!("{v:.0}°")).to_vec();
    draw(frame, area, &app.theme, "Temperature · °C, hottest per group", &series, (lo, hi), labels, app.window());
}

fn values(series: &[Series]) -> impl Iterator<Item = f64> + '_ {
    series.iter().flat_map(|s| s.points.iter().map(|p| p.1))
}

/// The y range for temperatures: the data with 5° of room, in tens, at least 30° tall.
fn temperature_bounds(values: impl Iterator<Item = f64>) -> (f64, f64) {
    let (min, max) = values.fold((f64::INFINITY, f64::NEG_INFINITY), |(lo, hi), v| (lo.min(v), hi.max(v)));
    if !min.is_finite() {
        return (20.0, 100.0);
    }
    let lo = (((min - 5.0) / 10.0).floor() * 10.0).max(0.0);
    let hi = (((max + 5.0) / 10.0).ceil() * 10.0).max(lo + 30.0);
    (lo, hi)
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
    let datasets: Vec<Dataset> = series
        .iter()
        .map(|s| {
            Dataset::default()
                .name(s.name.clone())
                .marker(Marker::Braille)
                .graph_type(GraphType::Line)
                .style(Style::new().fg(s.color))
                .data(&s.points)
        })
        .collect();
    let x_labels =
        vec![format!("-{}", format::span(window)), format!("-{}", format::span(window / 2)), "now".to_owned()];
    // The legend goes in the title, where it covers no data.
    let chart = Chart::new(datasets)
        .block(panel_titled(legend_title(theme, title, series)).border_style(theme.border()))
        .style(theme.text())
        .x_axis(Axis::default().bounds([-window.as_secs_f64(), 0.0]).labels(x_labels).style(theme.dim()))
        .y_axis(Axis::default().bounds([lo, hi]).labels(y_labels).style(theme.dim()))
        .legend_position(None);
    frame.render_widget(chart, area);
}

/// ` Title  ● Fan 0  ● Fan 1 `: the title, then each series' name after a dot of its colour.
fn legend_title(theme: &Theme, title: &str, series: &[Series]) -> Line<'static> {
    let mut spans = vec![Span::styled(format!(" {title} "), theme.title())];
    for s in series {
        spans.push(Span::styled(" ● ", Style::new().fg(s.color)));
        spans.push(Span::styled(s.name.clone(), theme.text()));
    }
    spans.push(Span::raw(" "));
    Line::from(spans)
}
