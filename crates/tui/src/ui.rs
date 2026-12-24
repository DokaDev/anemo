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
mod compact;
mod curve;
mod fan_art;
mod fans;
pub(crate) mod help;
mod says;
mod sensors;
mod strip;
mod temps;
#[cfg(test)]
mod tests;

use anemo_core::sample::Snapshot;
use anemo_core::sensor::Group;
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Clear, Paragraph};

use anemo_core::control::{FanControl, GUARD_CELSIUS, GUARD_HYSTERESIS, Guard};

use self::says::{kept_at_max, low_and_hot, offered, read_only, refused, waits};
use crate::app::remote::Remote;
use crate::app::{App, Page, ReadOnly, elsewhere_words};
use crate::format;
use crate::mode::Shown;
use crate::theme::Theme;

/// The fewest columns of the curve page: its points, cut before their speeds, beside a chart that
/// still shows a curve.
const CURVE_COLS: u16 = 44;
/// Those of the sensors page with its header and the line for each fan, and the fewest rows of its
/// list: two of them and what the keys do.
const SENSORS_COLS: u16 = 56;
const SENSORS_ROWS: u16 = 3;

/// The width of the left column (fans, temperature figures) on a wide terminal.
const LEFT: u16 = 46;

pub fn render(frame: &mut Frame, app: &App) {
    // What draws a fan that turns, a bar for the mouse or the picked fan says so.
    app.begin_frame();
    let area = frame.area();
    match (app.snapshot(), app.page) {
        (None, _) => {
            app.set_shows_pick();
            let body = if compact::is_full(area) { with_header(frame, area, app) } else { area };
            frame.render_widget(Paragraph::new("reading the SMC…").style(app.theme.dim()), body);
        }
        (Some(snapshot), Page::Overview) if !compact::is_full(area) => compact::render(frame, area, app, snapshot),
        (Some(snapshot), Page::Overview) => {
            let body = with_header(frame, area, app);
            render_overview(frame, body, app, snapshot);
        }
        (Some(snapshot), Page::Sensors) => render_sensors(frame, area, app, snapshot),
        (Some(_), Page::Curve) if area.width < CURVE_COLS || area.height < compact::FULL_ROWS => {
            compact::too_small(frame, area, app, "the curve page", (CURVE_COLS, compact::FULL_ROWS));
        }
        (Some(snapshot), Page::Curve) => {
            let body = with_header(frame, area, app);
            let [body, status] = Layout::vertical([Constraint::Min(0), Constraint::Length(1)]).areas(body);
            let page = strip::render(frame, body, app, snapshot, curve::ROWS);
            app.set_shows_pick();
            curve::render(frame, page, app);
            render_status(frame, status, app, page == body);
        }
    }
    offer(frame, area, app);
    if app.help {
        app.cover(help::render(frame, area, app));
        // Not even the help hides what is wrong.
        if let Some(said) = said_alone(app).filter(|s| s.wrong.is_some() && !area.is_empty()) {
            let last = Rect { y: area.bottom() - 1, height: 1, ..area };
            if area.height > 1 {
                frame.render_widget(Clear, last);
                frame.render_widget(said.line(area.width), last);
            } else {
                // The way back is said at the start of the row.
                frame.render_widget(Span::styled("!", said.style), Rect { x: area.right() - 1, width: 1, ..last });
            }
        }
    }
}

/// The offer to install the daemon, in the last row whatever the page and its size: a key is waited for.
/// What did not go back, or does not read, keeps that row, and the offer has the one above.
fn offer(frame: &mut Frame, area: Rect, app: &App) {
    let Some(said) = offered(app) else { return };
    let lost = app.snapshot().is_some_and(|s| s.cpu_lost) && !compact::is_full(area);
    // Above it only where the fans keep their rows.
    let (up, least) = if pressing(app).is_some() || lost { (2, 4) } else { (1, 1) };
    let left = u16::from(compact::is_full(area));
    let Some(words) = said.words(usize::from(area.width - left.min(area.width))) else { return };
    if area.height >= least {
        let row = Rect { y: area.bottom() - up, height: 1, ..area };
        frame.render_widget(Clear, row);
        frame.render_widget(Line::styled(format!("{}{words}", " ".repeat(usize::from(left))), said.style), row);
    }
}

/// The header above, and what is left below it.
fn with_header(frame: &mut Frame, area: Rect, app: &App) -> Rect {
    let [header, body] = Layout::vertical([Constraint::Length(1), Constraint::Min(0)]).areas(area);
    render_header(frame, header, app);
    body
}

/// Every sensor below a line for each fan; in a small pane without the header and the border.
fn render_sensors(frame: &mut Frame, area: Rect, app: &App, snapshot: &Snapshot) {
    let status = Constraint::Length(1);
    if area.width >= SENSORS_COLS && area.height >= compact::FULL_ROWS {
        let [body, status] = Layout::vertical([Constraint::Min(0), status]).areas(with_header(frame, area, app));
        let page = strip::render(frame, body, app, snapshot, sensors::ROWS);
        sensors::render(frame, page, app, snapshot);
        render_status(frame, status, app, page == body);
    } else if usize::from(area.width) >= sensors::CELL_W && area.height >= SENSORS_ROWS {
        let [body, status] = Layout::vertical([Constraint::Min(0), status]).areas(area);
        let page = strip::render(frame, body, app, snapshot, sensors::ROWS);
        sensors::list(frame, page, app, snapshot);
        let said = if page == body { said_alone(app) } else { said(app) };
        let hint = || Line::styled("j/k scroll · 1 goes back", app.theme.dim());
        frame.render_widget(said.map_or_else(hint, |s| s.line(area.width)), status);
    } else {
        compact::too_small(frame, area, app, "the sensors page", (sensors::CELL_W as u16, SENSORS_ROWS));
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
    app.set_shows_pick();
    render_status(frame, status, app, false);
}

/// Something to say.
struct Said {
    /// In full.
    long: String,
    /// In fewer and fewer words, each a whole sentence.
    short: Vec<String>,
    /// When it is something wrong: with which fans, if with any, and what, in a few words.
    wrong: Option<(Vec<u8>, &'static str)>,
    style: Style,
}

/// The most pressing there is to say below the fans: what did not go back, the guard, the last notice,
/// a fan another program holds.
fn said(app: &App) -> Option<Said> {
    let standing = || refused(app).filter(|_| app.remote.is_some()).or_else(|| waits(app));
    pressing(app)
        .or_else(|| answered(app))
        .or_else(|| low_and_hot(app))
        .or_else(|| noticed(app))
        .or_else(|| elsewhere(app))
        .or_else(standing)
}

/// The same where no fan is to be seen: what its own line would say of it comes before a notice.
fn said_alone(app: &App) -> Option<Said> {
    let of_a_fan = || elsewhere(app).or_else(|| of_fans(app)).map(|s| Said { style: app.theme.error(), ..s });
    pressing(app)
        .or_else(of_a_fan)
        .or_else(|| answered(app))
        .or_else(|| low_and_hot(app))
        .or_else(|| noticed(app))
        .or_else(|| waits(app))
}

fn wrong(app: &App, long: String, fan: Option<u8>, what: &'static str) -> Said {
    Said { long, short: Vec::new(), wrong: Some((Vec::from_iter(fan), what)), style: app.theme.error() }
}

/// A fan or the unlock that did not go back, and the guard. The action comes early, so it shows on
/// 80 columns.
fn pressing(app: &App) -> Option<Said> {
    let (icons, control) = (app.icons, app.control());
    let wrong = |long, fan, what| wrong(app, long, fan, what);
    let not_back = control.and_then(|c| c.fans.iter().find(|(_, f)| *f == FanControl::NotBack)).map(|(i, _)| *i);
    if let Some(fan) = not_back {
        let long = format!("{}fan {fan} did not go back · {} if it stays", icons.alert(), if_it_stays(app));
        return Some(wrong(long, Some(fan), "NOT BACK"));
    }
    if let Some(&fan) = app.daemons().and_then(|d| d.stuck.first()) {
        let long = format!("{}fan {fan} did not go back · the anemo daemon tries on", icons.alert());
        return Some(wrong(long, Some(fan), "NOT BACK"));
    }
    if app.unlock_stays {
        let long = format!("{}Ftst did not go back · {} if it stays", icons.alert(), if_it_stays(app));
        return Some(wrong(long, None, "Ftst NOT BACK"));
    }
    if let Some(said) = kept_at_max(app) {
        return Some(said);
    }
    if let Some(guard) = control.and_then(|c| c.guard) {
        let (why, short) = match guard {
            Guard::Hot(c) => (format!("{} reached", format::celsius(c)), "too hot"),
            Guard::Blind => ("no CPU temperature reads".into(), "no CPU °C"),
        };
        let below = format::celsius(GUARD_CELSIUS - GUARD_HYSTERESIS);
        let long = format!("{}{why}: fans at max until below {below} · a/A give them back", icons.hot());
        return Some(wrong(long, None, short));
    }
    if app.daemons().is_some_and(|d| d.hot) {
        return Some(wrong(format!("{}too hot: the anemo daemon has the fans at max", icons.hot()), None, "too hot"));
    }
    None
}

fn noticed(app: &App) -> Option<Said> {
    if let Some(offer) = offered(app) {
        return Some(offer);
    }
    // Why a key does nothing here, as it is said where that stands, too.
    if let Some(why) = app.read_only().filter(|why| says::is_why(app, *why)) {
        return Some(read_only(app, why));
    }
    // What stands there anyway, and says more, takes its place.
    let long = app.notice.clone().filter(|notice| !says::stands(app, notice))?;
    let short = if app.remote.is_some() { says::shorter(&long) } else { Vec::new() };
    Some(Said { long, short, wrong: None, style: app.theme.manual() })
}

/// The daemon did not do what the last key asked for, or not all of it: said before a warning that asks
/// for that key.
fn answered(app: &App) -> Option<Said> {
    noticed(app).filter(|_| app.notice.as_deref().is_some_and(says::is_answer))
}

/// A fan another program holds.
fn elsewhere(app: &App) -> Option<Said> {
    let fan = app.held_elsewhere().filter(|_| !says::is_looking(app))?;
    // A view says the same of the daemon as ever: it does not need one.
    if app.read_only() == Some(ReadOnly::View) && app.remote.as_ref().is_some_and(Remote::none_for_a_moment) {
        return None;
    }
    if let Some(why) = app.read_only().filter(|_| says::whose_is_unknown(app)) {
        return Some(Said { wrong: Some((vec![fan], "no daemon")), style: app.theme.manual(), ..read_only(app, why) });
    }
    let long = match app.read_only().filter(|why| *why == ReadOnly::OtherAnemo) {
        Some(why) => format!("{}{}", app.icons.read_only(), why.words()),
        None => elsewhere_words(fan, app.other_anemo.as_ref(), app.read_only().is_none()),
    };
    Some(Said { long, short: Vec::new(), wrong: Some((vec![fan], "elsewhere")), style: app.theme.manual() })
}

/// What else a fan's own line says is wrong with it: it is not held, or stays at its minimum.
fn of_fans(app: &App) -> Option<Said> {
    if let Some(said) = refused(app) {
        return Some(said);
    }
    let parked = app.snapshot()?.fans.iter().filter(|f| app.shown(f) == Shown::Parked);
    let fans: Vec<u8> = parked.map(|f| f.index).collect();
    let long = match fans[..] {
        [] => return None,
        [fan] => app.stays(fan)?,
        _ => format!("{} stay at their minimum: the Mac runs no fan now", fans_named(&fans)),
    };
    Some(Said { long, short: Vec::new(), wrong: Some((fans, "at minimum")), style: app.theme.error() })
}

/// `fan 1`, or `fans 0, 1`.
fn fans_named(fans: &[u8]) -> String {
    format!("fan{} {}", if fans.len() > 1 { "s" } else { "" }, numbers(fans))
}

/// `0, 1`.
fn numbers(fans: &[u8]) -> String {
    fans.iter().map(u8::to_string).collect::<Vec<_>>().join(", ")
}

/// What a small pane says when nothing else is to be: another fan app, and why anemo only reads,
/// but for a view, which is meant to.
fn aside(app: &App) -> Option<Said> {
    match app.read_only() {
        Some(ReadOnly::View | ReadOnly::NoFans) | None => {
            let long = app.other_app.then(|| OTHER_APP.to_owned())?;
            Some(Said { long, short: Vec::new(), wrong: None, style: app.theme.manual() })
        }
        Some(_) if says::is_looking(app) => None,
        Some(why) => Some(read_only(app, why)),
    }
}

/// What a full page says of another fan app.
const OTHER_APP: &str = "Macs Fan Control runs and may fight anemo";

/// The bottom line of a full page: what there is to say, else what the keys do. `alone`: no fan's
/// line is on the page.
fn render_status(frame: &mut Frame, area: Rect, app: &App, alone: bool) {
    let theme = &app.theme;
    let cols = usize::from(area.width).saturating_sub(1);
    let line = if let Some(said) = if alone { said_alone(app) } else { said(app) } {
        Line::styled(format!(" {}", said.on_a_page(cols)), said.style)
    } else if let (Page::Curve, Some(problem)) = (app.page, &app.curves_problem) {
        Line::styled(format!(" {problem}"), theme.manual())
    } else if app.page == Page::Curve {
        Line::styled(" h/l pick · H/L ±1° · j/k ±5% · n/d · p preset · Enter follow · a auto · [ ] fan", theme.dim())
    } else if app.page == Page::Sensors {
        Line::styled(" j/k scroll · ^d/^u ten lines · g/G ends · m mouse", theme.dim())
    } else if says::is_looking(app) && app.read_only() == Some(ReadOnly::Connecting) {
        Line::default()
    } else if let Some(why) = app.read_only() {
        Line::styled(format!(" {}", read_only(app, why).on_a_page(cols)), theme.dim())
    } else {
        let mut spans = Vec::new();
        if app.other_app {
            spans.push(Span::styled(format!(" {OTHER_APP} ·"), theme.manual()));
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
    let mut right = Line::from(vec![
        Span::styled(
            format!("every {} · last {} · ", format::interval(app.interval), format::span(app.window())),
            theme.dim(),
        ),
        Span::styled("?", theme.heading()),
        Span::styled(" help ", theme.dim()),
    ]);
    // Whole, or not at all.
    let left_w: usize = left.iter().map(Span::width).sum();
    // Before it, when it is so, that the daemon is of another version.
    if let Some(version) = app.remote.as_ref().and_then(|remote| remote.other_version()) {
        let other = Span::styled(format!("daemon {version} · "), theme.manual());
        if left_w + other.width() + right.width() <= usize::from(area.width) {
            right.spans.insert(0, other);
        }
    }
    let right = if left_w + right.width() <= usize::from(area.width) { right } else { Line::default() };
    let right_w = right.width() as u16;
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
