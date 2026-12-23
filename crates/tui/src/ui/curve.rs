//! The curve page: the selected fan's curve as a chart (temperature across, place in the
//! fan's range up), its points with the one the keys move picked out, where the hottest CPU or
//! GPU sensor (averaged as curves read it) is now and what the curve asks for there; beside it
//! what anemo does with the fan and the points as figures. The keys are on the status line.

use anemo_core::control::FanControl;
use anemo_core::curve::{HIGHEST, LOWEST, MAX_POINTS};
use anemo_core::fan::FanReading;
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::symbols::Marker;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Axis, Chart, Dataset, GraphType, Paragraph};

use super::{fans, panel, panel_titled};
use crate::app::{App, TOO_OFTEN, control_error, preset_of};
use crate::format;
use crate::mode::{Mode, Shown};
use crate::theme::{PINK, PURPLE, YELLOW};

/// The side panel's width.
const SIDE: u16 = 38;
/// The rows the side panel takes at its fullest: the border, eight lines above the points (the
/// range, the curves file, the state, followed at start, now and its note, a blank, the heading)
/// and every point.
pub(super) const ROWS: u16 = 2 + 8 + MAX_POINTS as u16;

pub fn render(frame: &mut Frame, area: Rect, app: &App) {
    let theme = &app.theme;
    let Some(fan) = app.selected_fan() else {
        frame.render_widget(Paragraph::new("the SMC reports no fans").style(theme.dim()), area);
        return;
    };
    let index = fan.index;
    let fan_curve = app.curves.fan(index);
    let curve = &fan_curve.curve;
    let points = curve.points();
    let now = app.curve_now();
    let [chart_area, side] =
        Layout::horizontal([Constraint::Min(0), Constraint::Length(SIDE.min(area.width / 2))]).areas(area);

    // The chart: the curve flat to the ends, its points, the picked point, now.
    let pct = |f: f64| f * 100.0;
    let mut line = vec![(LOWEST, pct(points[0].fraction))];
    line.extend(points.iter().map(|p| (p.celsius, pct(p.fraction))));
    line.push((HIGHEST, pct(points[points.len() - 1].fraction)));
    let dots: Vec<(f64, f64)> = points.iter().map(|p| (p.celsius, pct(p.fraction))).collect();
    let picked: Vec<(f64, f64)> = points.get(app.point).map(|p| vec![(p.celsius, pct(p.fraction))]).unwrap_or_default();
    let (now_line, now_dot) = match now {
        Some((c, f, _)) => (vec![(c, 0.0), (c, 100.0)], vec![(c, pct(f))]),
        None => (Vec::new(), Vec::new()),
    };
    let heat = now.map_or(theme.dim(), |(c, _, _)| Style::new().fg(theme.heat(c)));
    let datasets = vec![
        Dataset::default().marker(Marker::Braille).graph_type(GraphType::Line).style(heat).data(&now_line),
        Dataset::default()
            .marker(Marker::Braille)
            .graph_type(GraphType::Line)
            .style(Style::new().fg(theme.rgb(PINK)))
            .data(&line),
        Dataset::default()
            .marker(Marker::Dot)
            .graph_type(GraphType::Scatter)
            .style(Style::new().fg(theme.rgb(PURPLE)))
            .data(&dots),
        Dataset::default()
            .marker(Marker::Dot)
            .graph_type(GraphType::Scatter)
            .style(Style::new().fg(theme.rgb(YELLOW)).add_modifier(Modifier::BOLD))
            .data(&picked),
        Dataset::default().marker(Marker::Dot).graph_type(GraphType::Scatter).style(heat).data(&now_dot),
    ];
    let preset = preset_of(curve).map_or_else(|| "custom".to_owned(), |p| format!("{p:?}"));
    let mut title = vec![
        Span::styled(format!(" Fan {index} curve "), theme.title()),
        Span::styled(format!("· {preset} "), theme.dim()),
        Span::styled(" ● ", Style::new().fg(theme.rgb(YELLOW))),
        Span::styled("point ", theme.dim()),
        Span::styled(" │ ", heat),
        Span::styled("now ", theme.dim()),
    ];
    // The icon only when the whole legend still fits inside the corners.
    let icon = app.icons.curve();
    let room = usize::from(chart_area.width).saturating_sub(2);
    if !icon.is_empty() && Line::from(title.clone()).width() + Line::raw(icon).width() <= room {
        title[0] = Span::styled(format!(" {icon}Fan {index} curve "), theme.title());
    }
    let chart = Chart::new(datasets)
        .block(panel_titled(Line::from(title)).border_style(theme.border()))
        .style(theme.text())
        .x_axis(
            Axis::default()
                .bounds([LOWEST, HIGHEST])
                .labels([
                    format!("{LOWEST:.0}°"),
                    format!("{:.0}°", (LOWEST + HIGHEST) / 2.0),
                    format!("{HIGHEST:.0}°"),
                ])
                .style(theme.dim()),
        )
        .y_axis(Axis::default().bounds([0.0, 100.0]).labels(["min", "50%", "max"]).style(theme.dim()))
        .legend_position(None);
    frame.render_widget(chart, chart_area);

    // Beside it: the fan, what anemo does with it, now, the points, the keys.
    let rpm = |f: f64| match (fan.min, fan.max) {
        (Some(min), Some(max)) => format::rpm(min + f * (max - min)),
        _ => "—".into(),
    };
    let mut lines = Vec::new();
    if let (Some(min), Some(max)) = (fan.min, fan.max) {
        lines.push(Line::styled(format!(" {}–{} rpm", format::rpm(min), format::rpm(max)), theme.dim()));
    }
    if app.curves_problem.is_some() {
        lines.push(Line::styled(" curves file not used: see below", theme.manual()));
    }
    let along = app.along_with(index).map(|other| format!(" along with fan {other}"));
    let kept = fans::kept_fixed(fan, app);
    let state = match (app.read_only(), app.fan_control(index)) {
        _ if kept => kept_line(fan, app),
        (Some(_), _) if app.is_the_daemons(index) => Line::styled(" the anemo daemon has it follow", theme.dim()),
        (Some(_), _) => Line::styled(" read-only: nothing follows it here", theme.dim()),
        (None, Some(FanControl::Following { target })) => Line::from(vec![
            Span::styled(along.unwrap_or_else(|| " following".into()), theme.manual()),
            Span::styled(format!(" · at {} rpm", format::rpm(target)), theme.dim()),
        ]),
        (None, Some(FanControl::Taking { .. })) => {
            Line::styled(format!(" taking the fan…{}", along.unwrap_or_default()), theme.manual())
        }
        (None, Some(FanControl::Held { target })) => Line::from(vec![
            Span::styled(format!(" held at {} rpm", format::rpm(target)), theme.manual()),
            Span::styled(" · Enter follows", theme.dim()),
        ]),
        (None, Some(FanControl::NotBack)) => {
            Line::styled(format!(" NOT BACK: {}", super::if_it_stays(app)), theme.error())
        }
        (None, Some(FanControl::Failed(e))) if e != TOO_OFTEN => {
            Line::styled(format!(" not held: {}", control_error(e)), theme.error())
        }
        (None, Some(FanControl::System)) if app.shown(fan) == Shown::Parked => {
            Line::styled(" at its minimum · Enter follows it", theme.manual())
        }
        (None, Some(FanControl::System | FanControl::Failed(_))) => match fans::set_to(fan, app) {
            Some(mode) => Line::styled(format!(" set to {}, with the Mac for now", mode.label()), theme.manual()),
            None => Line::styled(" not following · Enter follows it", theme.dim()),
        },
        (None, None) => Line::styled(" anemo cannot control this fan", theme.dim()),
    };
    lines.push(state);
    let daemons = app.remote.as_ref().is_some_and(|remote| remote.fan(index).is_some());
    if kept || daemons && fan_curve.follow {
        lines.push(Line::styled(" stays with no window open", theme.dim()));
    } else if fan_curve.follow {
        lines.push(Line::styled(" followed as anemo starts", theme.dim()));
    }
    if let Some((c, f, r)) = now {
        lines.push(Line::from(vec![
            Span::styled(" now ", theme.dim()),
            Span::styled(format::celsius(c), Style::new().fg(theme.heat(c)).add_modifier(Modifier::BOLD)),
            Span::styled(format!(" → {:.0}% · {} rpm", f * 100.0, format::rpm(r)), theme.dim()),
        ]));
        lines.push(Line::styled("   (hottest CPU/GPU, 5 s average)", theme.dim()));
    }
    lines.push(Line::raw(""));
    lines.push(Line::styled("   #     °C   place      rpm", theme.dim()));
    for (i, p) in points.iter().enumerate() {
        let (marker, style) = if i == app.point {
            ("▸", Style::new().fg(theme.rgb(YELLOW)).add_modifier(Modifier::BOLD))
        } else {
            (" ", theme.text())
        };
        lines.push(Line::from(vec![
            Span::styled(format!(" {marker}"), Style::new().fg(theme.rgb(YELLOW))),
            Span::styled(
                format!("{:>2}  {:>5.0}  {:>5.0}%  {:>7}", i + 1, p.celsius, p.fraction * 100.0, rpm(p.fraction)),
                style,
            ),
        ]));
    }
    let block = panel(theme, format!("{}Fan {index}", app.icons.fans()));
    frame.render_widget(Paragraph::new(lines).block(block), side);
}

/// ` Fixed at 2,000 rpm · 3 days`: the daemon keeps the fan so.
fn kept_line(fan: &FanReading, app: &App) -> Line<'static> {
    let at = match app.shown(fan) {
        Shown::In(Mode::Fixed, Some(rpm)) => format!(" at {} rpm", format::rpm(rpm)),
        _ => String::new(),
    };
    let since = app.remote.as_ref().and_then(|remote| remote.fan(fan.index)?.since);
    let since = since.map(|since| format!(" · {}", fans::ago_long(since))).unwrap_or_default();
    Line::styled(format!(" Fixed{at}{since}"), fans::fixed_style(fan, app).unwrap_or_default())
}
