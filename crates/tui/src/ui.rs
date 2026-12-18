//! Drawing a frame from the app state.
//!
//! ```text
//!  anemo  Mac15,7 · Apple M3 Pro                     every 1s · last 5m · ? help
//! ╭ Fans ─────────────────────╮╭ Fan speed · rpm ────────────────────────────────╮
//! │ Fan 0 ████▌──── 2,683 rpm ││ (one line per fan, over the window)              │
//! ╰───────────────────────────╯╰─────────────────────────────────────────────────╯
//! ╭ Temperatures ─────────────╮╭ Temperature · °C ───────────────────────────────╮
//! │ ● CPU · P cores   87.8° … ││ (the hottest sensor of each group, over time)    │
//! ╰───────────────────────────╯╰─────────────────────────────────────────────────╯
//! ╭ Sensors · 216 ─────────────────────────────────────────────────────────────╮
//! │ every sensor, by group, coloured by heat; scrolls                            │
//! ```

mod chart;
mod fans;
mod help;
mod sensors;
mod temps;
#[cfg(test)]
mod tests;

use anemo_core::sensor::Group;
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Paragraph};

use crate::app::App;
use crate::format;
use crate::theme::Theme;

/// The width of the left column (fans, temperature figures) on a wide terminal.
const LEFT: u16 = 46;

pub fn render(frame: &mut Frame, app: &App) {
    let area = frame.area();
    let [header, body] = Layout::vertical([Constraint::Length(1), Constraint::Min(0)]).areas(area);
    render_header(frame, header, app);
    match app.snapshot() {
        None => frame.render_widget(Paragraph::new("reading the SMC…").style(app.theme.dim()), body),
        Some(snapshot) => {
            let fans_h = (snapshot.fans.len().max(1) as u16) * 2 + 2;
            let groups = Group::ALL.iter().filter(|g| snapshot.summary(**g).total > 0).count().max(1) as u16;
            let [top, mid, bottom] = Layout::vertical([
                Constraint::Length(fans_h.max(9)),
                Constraint::Length((groups + 2).max(11)),
                Constraint::Min(3),
            ])
            .areas(body);
            let left = LEFT.min(area.width / 2);
            let [fans_area, speed_area] = Layout::horizontal([Constraint::Length(left), Constraint::Min(0)]).areas(top);
            let [temps_area, temp_chart_area] =
                Layout::horizontal([Constraint::Length(left), Constraint::Min(0)]).areas(mid);
            fans::render(frame, fans_area, app, snapshot);
            chart::fan_speeds(frame, speed_area, app, snapshot);
            temps::render(frame, temps_area, app, snapshot);
            chart::temperatures(frame, temp_chart_area, app, snapshot);
            sensors::render(frame, bottom, app, snapshot);
        }
    }
    if app.help {
        help::render(frame, area, app);
    }
}

fn render_header(frame: &mut Frame, area: Rect, app: &App) {
    let theme = &app.theme;
    let machine = [app.machine.model.as_deref(), app.machine.chip.as_deref()]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join(" · ");
    let left =
        Line::from(vec![Span::styled(" anemo ", theme.badge()), Span::raw(" "), Span::styled(machine, theme.text())]);
    let right = Line::from(vec![
        Span::styled(
            format!("every {} · last {} · ", format::interval(app.interval), format::span(app.window())),
            theme.dim(),
        ),
        Span::styled("?", theme.heading()),
        Span::styled(" help ", theme.dim()),
    ]);
    let right_w = (right.width() as u16).min(area.width);
    let [left_area, right_area] = Layout::horizontal([Constraint::Min(0), Constraint::Length(right_w)]).areas(area);
    frame.render_widget(Paragraph::new(left), left_area);
    frame.render_widget(Paragraph::new(right), right_area);
}

/// A bordered panel with rounded corners and a title.
pub(crate) fn panel(theme: &Theme, title: impl Into<String>) -> Block<'static> {
    panel_titled(Line::styled(format!(" {} ", title.into()), theme.title())).border_style(theme.border())
}

/// A panel whose title is a styled line of its own. Set the border style after.
pub(crate) fn panel_titled(title: Line<'static>) -> Block<'static> {
    Block::bordered().border_type(BorderType::Rounded).title(title)
}

pub(crate) fn group_label(group: Group) -> &'static str {
    match group {
        Group::CpuPerformance => "CPU · P cores",
        Group::CpuEfficiency => "CPU · E cores",
        Group::Gpu => "GPU",
        Group::Storage => "SSD",
        Group::Battery => "Battery",
        Group::Other => "Other",
    }
}

/// The name of a group's line in the temperature chart's legend.
pub(crate) fn group_short(group: Group) -> &'static str {
    match group {
        Group::CpuPerformance => "CPU P",
        Group::CpuEfficiency => "CPU E",
        Group::Gpu => "GPU",
        Group::Storage => "SSD",
        Group::Battery => "Battery",
        Group::Other => "Other",
    }
}
