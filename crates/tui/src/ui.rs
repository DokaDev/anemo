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
//! The sensors page is one panel: every sensor, by group, coloured by heat; it scrolls. Above it,
//! and above the curve page, a line for each fan (`strip`) when there is room.

mod chart;
mod curve;
mod fan_art;
mod fans;
pub(crate) mod help;
mod sensors;
mod strip;
mod temps;
#[cfg(test)]
mod tests;

use anemo_core::sample::Snapshot;
use anemo_core::sensor::Group;
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Paragraph};

use anemo_core::control::{FanControl, GUARD_CELSIUS, GUARD_HYSTERESIS, Guard};

use crate::app::{App, Page, ReadOnly, elsewhere_words};
use crate::format;
use crate::theme::Theme;

/// The width of the left column (fans, temperature figures) on a wide terminal.
const LEFT: u16 = 46;

pub fn render(frame: &mut Frame, app: &App) {
    // The fans panel or the strip says where it draws fans that turn; the panel, where its bars are.
    app.set_spin_area(None);
    app.set_sliders(Vec::new());
    app.set_choices(Vec::new());
    let area = frame.area();
    let [header, body] = Layout::vertical([Constraint::Length(1), Constraint::Min(0)]).areas(area);
    render_header(frame, header, app);
    match (app.snapshot(), app.page) {
        (None, _) => frame.render_widget(Paragraph::new("reading the SMC…").style(app.theme.dim()), body),
        (Some(snapshot), Page::Overview) => render_overview(frame, body, app, snapshot),
        (Some(snapshot), Page::Sensors) => {
            let [page, status] = Layout::vertical([Constraint::Min(0), Constraint::Length(1)]).areas(body);
            let page = strip::render(frame, page, app, snapshot, sensors::ROWS);
            sensors::render(frame, page, app, snapshot);
            render_status(frame, status, app);
        }
        (Some(snapshot), Page::Curve) => {
            let [page, status] = Layout::vertical([Constraint::Min(0), Constraint::Length(1)]).areas(body);
            let page = strip::render(frame, page, app, snapshot, curve::ROWS);
            curve::render(frame, page, app);
            render_status(frame, status, app);
        }
    }
    if app.help {
        let popup = help::render(frame, area, app);
        // Fans that turn wholly under the help need no frames; any part in view does.
        if app.spin_area().is_some_and(|fans| fans.intersection(popup) == fans) {
            app.set_spin_area(None);
        }
    }
}

/// Fans and their chart above, temperatures and theirs below, the charts taking the room
/// left; a status line at the bottom.
fn render_overview(frame: &mut Frame, area: Rect, app: &App, snapshot: &Snapshot) {
    let [area, status] = Layout::vertical([Constraint::Min(0), Constraint::Length(1)]).areas(area);
    // Each fan's two lines, and two for the fans together.
    let together = u16::from(app.shared_range().is_some());
    let fans_h = (snapshot.fans.len().max(1) as u16 + together) * 2 + 2;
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
    render_status(frame, status, app);
}

/// The overview's bottom line, the most pressing first: a fan or the unlock that did not go
/// back, the guard, the last notice, a fan another program holds, why anemo only reads, else what
/// the fan keys do. The action comes early, so it shows on 80 columns.
fn render_status(frame: &mut Frame, area: Rect, app: &App) {
    let theme = &app.theme;
    let control = app.control();
    let not_back = control.and_then(|c| c.fans.iter().find(|(_, f)| *f == FanControl::NotBack)).map(|(i, _)| *i);
    let icons = app.icons;
    let line = if let Some(fan) = not_back {
        Line::styled(
            format!(" {}fan {fan} did not go back · {} if it stays", icons.alert(), if_it_stays(app)),
            theme.error(),
        )
    } else if let Some(fan) = app.daemons().and_then(|d| d.stuck.first()) {
        Line::styled(format!(" {}fan {fan} did not go back · the anemo daemon tries on", icons.alert()), theme.error())
    } else if app.unlock_stays {
        Line::styled(
            format!(" {}Ftst did not go back · {} if it stays", icons.alert(), if_it_stays(app)),
            theme.error(),
        )
    } else if let Some(guard) = control.and_then(|c| c.guard) {
        let why = match guard {
            Guard::Hot(c) => format!("{} reached", format::celsius(c)),
            Guard::Blind => "no CPU temperature reads".into(),
        };
        let below = format::celsius(GUARD_CELSIUS - GUARD_HYSTERESIS);
        Line::styled(
            format!(" {}{why}: fans at max until below {below} · a/A give them back", icons.hot()),
            theme.error(),
        )
    } else if app.daemons().is_some_and(|d| d.hot) {
        Line::styled(format!(" {}too hot: the anemo daemon has the fans at max", icons.hot()), theme.error())
    } else if let Some(notice) = &app.notice {
        Line::styled(format!(" {notice}"), theme.manual())
    } else if let Some(fan) = app.held_elsewhere() {
        let words = match app.read_only().filter(|why| *why == ReadOnly::OtherAnemo) {
            Some(why) => format!(" {}{}", icons.read_only(), why.words()),
            None => format!(" {}", elsewhere_words(fan, app.other_anemo.as_ref(), app.read_only().is_none())),
        };
        Line::styled(words, theme.manual())
    } else if let (Page::Curve, Some(problem)) = (app.page, &app.curves_problem) {
        Line::styled(format!(" {problem}"), theme.manual())
    } else if app.page == Page::Curve {
        Line::styled(" h/l pick · H/L ±1° · j/k ±5% · n/d · p preset · Enter follow · a auto · [ ] fan", theme.dim())
    } else if app.page == Page::Sensors {
        Line::styled(" j/k scroll · ^d/^u ten lines · g/G ends · m mouse", theme.dim())
    } else if let Some(why) = app.read_only() {
        Line::styled(format!(" {}{}", icons.read_only(), why.words()), theme.dim())
    } else {
        let mut spans = Vec::new();
        if app.other_app {
            spans.push(Span::styled(" Macs Fan Control runs and may fight anemo ·", theme.manual()));
        }
        spans.push(Span::styled(
            " space Mac/Fixed/Curve · j/k fan · +/- 100 · x max · a Mac · A all Mac · c curve",
            theme.dim(),
        ));
        Line::from(spans)
    };
    frame.render_widget(Paragraph::new(line), area);
}

/// What helps when anemo cannot hand a fan back.
fn if_it_stays(app: &App) -> &'static str {
    if app.daemon { "restart the Mac" } else { "anemo --restore" }
}

fn page_label(page: Page) -> &'static str {
    match page {
        Page::Overview => "Overview",
        Page::Sensors => "Sensors",
        Page::Curve => "Curve",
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
        let icon = match page {
            Page::Overview => app.icons.overview(),
            Page::Sensors => app.icons.sensors(),
            Page::Curve => app.icons.curve(),
        };
        left.push(Span::styled(format!(" {} {icon}{} ", n + 1, page_label(*page)), style));
    }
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
    // The machine whole or not at all, with its icon only when that fits too: never a stub of
    // it, nor an icon whose space is cut against the right part.
    let room = usize::from(left_area.width).saturating_sub(left.iter().map(Span::width).sum());
    let with_icon = format!("  {}{machine}", app.icons.machine());
    let plain = format!("  {machine}");
    if let Some(text) = [with_icon, plain].into_iter().find(|t| Line::raw(t.as_str()).width() <= room) {
        left.push(Span::styled(text, theme.text()));
    }
    let left = Line::from(left);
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
