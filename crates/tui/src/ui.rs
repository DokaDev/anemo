//! Drawing a frame from the app state. A header with the pages, then the page.
//!
//! ```text
//!  anemo  1 Overview  2 Sensors  Mac15,7 · Apple M3 Pro       every 1s · last 5m · ? help
//! ╭ Fans ─────────────────────╮╭ Fan speed · rpm  ● Fan 0 ● Fan 1 ───────────────╮
//! │ Fan 0 ████▌──── 2,683 rpm ││ (one line per fan, over the window)              │
//! ╰───────────────────────────╯╰─────────────────────────────────────────────────╯
//! ╭ Temperatures ─────────────╮╭ Temperature · °C  ● CPU P ● CPU E ● GPU … ──────╮
//! │ ● CPU · P cores   87.8° … ││ (the hottest sensor of each group, over time)    │
//! ╰───────────────────────────╯╰─────────────────────────────────────────────────╯
//! ```
//!
//! The sensors page is one panel: every sensor, by group, coloured by heat; it scrolls.

mod chart;
mod fans;
mod help;
mod sensors;
mod temps;
#[cfg(test)]
mod tests;

use anemo_core::sample::Snapshot;
use anemo_core::sensor::Group;
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Paragraph};

use crate::app::{App, Page};
use crate::format;
use crate::theme::Theme;

/// The width of the left column (fans, temperature figures) on a wide terminal.
const LEFT: u16 = 46;

pub fn render(frame: &mut Frame, app: &App) {
    let area = frame.area();
    let [header, body] = Layout::vertical([Constraint::Length(1), Constraint::Min(0)]).areas(area);
    render_header(frame, header, app);
    match (app.snapshot(), app.page) {
        (None, _) => frame.render_widget(Paragraph::new("reading the SMC…").style(app.theme.dim()), body),
        (Some(snapshot), Page::Overview) => render_overview(frame, body, app, snapshot),
        (Some(snapshot), Page::Sensors) => sensors::render(frame, body, app, snapshot),
    }
    if app.help {
        help::render(frame, area, app);
    }
}

/// Fans and their chart above, temperatures and theirs below; the charts take the room left.
fn render_overview(frame: &mut Frame, area: Rect, app: &App, snapshot: &Snapshot) {
    let fans_h = (snapshot.fans.len().max(1) as u16) * 2 + 2;
    let top_h = (area.height * 2 / 5).max(fans_h.max(9)).min(area.height);
    let [top, bottom] = Layout::vertical([Constraint::Length(top_h), Constraint::Min(0)]).areas(area);
    let left = LEFT.min(area.width / 2);
    let [fans_area, speed_area] = Layout::horizontal([Constraint::Length(left), Constraint::Min(0)]).areas(top);
    let [temps_area, temp_chart_area] =
        Layout::horizontal([Constraint::Length(left), Constraint::Min(0)]).areas(bottom);
    fans::render(frame, fans_area, app, snapshot);
    chart::fan_speeds(frame, speed_area, app, snapshot);
    temps::render(frame, temps_area, app, snapshot);
    chart::temperatures(frame, temp_chart_area, app, snapshot);
}

fn page_label(page: Page) -> &'static str {
    match page {
        Page::Overview => "Overview",
        Page::Sensors => "Sensors",
    }
}

fn render_header(frame: &mut Frame, area: Rect, app: &App) {
    let theme = &app.theme;
    let machine = [app.machine.model.as_deref(), app.machine.chip.as_deref()]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join(" · ");
    let mut left = vec![Span::styled(" anemo ", theme.badge()), Span::raw(" ")];
    for (n, page) in Page::ALL.iter().enumerate() {
        let style = if *page == app.page { theme.heading() } else { theme.dim() };
        left.push(Span::styled(format!(" {} {} ", n + 1, page_label(*page)), style));
    }
    left.push(Span::styled(format!("  {machine}"), theme.text()));
    let left = Line::from(left);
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
