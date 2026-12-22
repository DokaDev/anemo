//! The overview in a pane too small for the full page, for an anemo left open beside other things.
//! Which of these it is goes by the pane's size alone:
//!
//! - low and wide: the fans, a graph of the temperatures and their figures side by side, the fans
//!   drawn turning when there is room, else a line each;
//! - narrow and tall: the fans drawn turning, with their speed below, then the temperatures;
//! - narrow and low: a line for each fan, then the temperatures;
//! - one or two rows: all of it in a line; and under [`LINE_COLS`], the speeds alone.
//!
//! Space runs out in this order: the graph, the temperatures, how a fan runs, its name. Its speed
//! stays to the last, and so does a sign of what is wrong: said in words where there is room, else
//! a red `!` in place of the fan's small drawing. Nothing here is for the mouse, and the fan keys
//! work where it shows which fan they act on (`▸`).

#[cfg(test)]
mod tests;

use anemo_core::control::FanControl;
use anemo_core::fan::FanReading;
use anemo_core::sample::Snapshot;
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Position, Rect};
use ratatui::style::Modifier;
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

use super::{Said, aside, chart, fan_art, fans, of_fans, said, said_alone, strip, temps};
use crate::app::App;
use crate::format;
use crate::mode::Shown;

/// The fewest columns and rows the full pages take. Narrower, and what is wrong with a fan is cut
/// off its line; lower, and there is no line for a temperature.
pub(super) const FULL_COLS: u16 = 78;
pub(super) const FULL_ROWS: u16 = 14;
/// From here on the fans and the temperatures stand side by side.
const SIDE_COLS: u16 = 56;
/// From here on a narrow pane has its fans drawn large.
const TALL_ROWS: u16 = 12;
/// The fewest columns of a line that says more than a speed: `▸⣷ 1,349 rpm`.
const LINE_COLS: u16 = 12;
/// A fan's line with how it runs, and with which other it goes along.
const FAN_W: u16 = 30;
const FAN_WIDE: u16 = 44;
/// A temperature's line, and one with its average and how many sensors.
const TEMP_W: u16 = 23;
const TEMP_WIDE: u16 = 43;
/// The fewest columns of the graph, and those that come before a wider temperature.
const GRAPH_W: u16 = 21;
const GRAPH_WIDE: u16 = 40;
const GAP: u16 = 2;
/// What stands beside a fan's drawing: `held elsewhere`.
const CARD_W: u16 = 14;
/// From here on the fans beside the graph are drawn, with two lines below, even without cards.
const DRAWN_ROWS: u16 = 8;

pub(super) fn is_full(area: Rect) -> bool {
    area.width >= FULL_COLS && area.height >= FULL_ROWS
}

pub(super) fn render(frame: &mut Frame, area: Rect, app: &App, snapshot: &Snapshot) {
    if area.is_empty() {
        return;
    }
    let said = said(app).or_else(|| of_fans(app)).or_else(|| aside(app));
    let (cols, rows) = (area.width, area.height);
    let fans = u16::try_from(snapshot.fans.len()).unwrap_or(u16::MAX);
    if fans == 0 {
        frame.render_widget(Line::styled("the SMC reports no fans", app.theme.dim()), Rect { height: 1, ..area });
        temps::column(frame, below(area, 1), app, snapshot);
    } else if cols < LINE_COLS {
        speeds(frame, area, app, snapshot, said);
    } else if rows < fans.max(2)
        // Wrong with no one fan, it has no fan's line to be marked in.
        || rows <= fans && said.as_ref().is_some_and(|s| matches!(s.wrong, Some((None, _))))
        || rows == 2 && row_of_fans(app, &snapshot.fans, 0).width() <= usize::from(cols)
    {
        line(frame, area, app, snapshot, said);
    } else {
        // What is said has the last row, when the fans leave one.
        let area = if let Some(said) = said.filter(|_| rows > fans) {
            let [area, last] = Layout::vertical([Constraint::Min(0), Constraint::Length(1)]).areas(area);
            frame.render_widget(Paragraph::new(said.line(cols)), last);
            area
        } else {
            area
        };
        app.set_shows_pick();
        let tall = if cols < SIDE_COLS { rows >= TALL_ROWS } else { rows >= FULL_ROWS };
        if tall {
            drawn(frame, area, app, snapshot);
        } else if cols >= SIDE_COLS && rows > 2 {
            side_by_side(frame, area, app, snapshot);
        } else {
            lines(frame, area, app, &snapshot.fans);
            temps::column(frame, below(area, fans), app, snapshot);
        }
    }
}

/// What of `area` lies below its first `rows`.
fn below(area: Rect, rows: u16) -> Rect {
    let rows = rows.min(area.height);
    Rect { y: area.y + rows, height: area.height - rows, ..area }
}

/// Something is wrong with this fan, or nobody known has it.
fn is_wrong(fan: &FanReading, app: &App) -> bool {
    matches!(app.shown(fan), Shown::NotBack | Shown::Elsewhere | Shown::Parked)
        || matches!(app.fan_control(fan.index), Some(FanControl::Failed(_)))
}

fn mark(app: &App) -> Span<'static> {
    Span::styled("!", app.theme.error())
}

/// How a fan runs, or what is wrong with it, in no more than ten columns.
fn briefly(fan: &FanReading, app: &App) -> Vec<Span<'static>> {
    let words = match app.shown(fan) {
        Shown::NotBack => "NOT BACK",
        Shown::Elsewhere => "elsewhere",
        Shown::Parked => "at minimum",
        _ if is_wrong(fan, app) => "not held",
        _ => return fans::mode_now(fan, false, app),
    };
    vec![Span::styled(words, app.theme.error())]
}

/// `▸`, before the fan that the fan keys act on, or before each when they act on all.
fn pick(position: usize, app: &App) -> Span<'static> {
    let picked = app.together || position == app.selected;
    Span::styled(if picked { "▸" } else { " " }, app.theme.heading())
}

fn speed(fan: &FanReading, app: &App) -> Span<'static> {
    let rpm = fan.actual.map_or_else(|| "—".to_owned(), format::rpm);
    Span::styled(rpm, app.theme.text().add_modifier(Modifier::BOLD))
}

/// `1.3k`: for where the whole speed would be cut.
fn kilo(fan: &FanReading, app: &App) -> Span<'static> {
    let rpm = fan.actual.map_or_else(|| "—".to_owned(), |v| format::kilo((v / 100.0).round() * 100.0));
    Span::styled(rpm, app.theme.text().add_modifier(Modifier::BOLD))
}

fn width(spans: &[Span]) -> usize {
    spans.iter().map(Span::width).sum()
}

/// A line for each fan, the longest there is room for that suits them all.
fn lines(frame: &mut Frame, area: Rect, app: &App, fans: &[FanReading]) {
    let theme = &app.theme;
    let line = |position: usize, fan: &FanReading, form: usize| {
        // Where there are words for what is wrong they need no mark.
        let small = if form >= 3 && is_wrong(fan, app) { mark(app) } else { strip::small(fan, app) };
        let mut spans = vec![pick(position, app), small];
        if form < 4 {
            spans.push(Span::styled(format!(" Fan {}", fan.index), theme.text()));
        }
        let speed = speed(fan, app);
        let before = if form < 4 { 7 } else { 6 };
        spans.extend([Span::raw(" ".repeat(usize::saturating_sub(before, speed.width()))), speed]);
        spans.push(Span::styled(" rpm", theme.dim()));
        spans.extend(match form {
            0 | 1 => [vec![Span::raw(" ")], fans::mode_now(fan, form == 0, app)].concat(),
            2 => [vec![Span::raw(" ")], briefly(fan, app)].concat(),
            _ => Vec::new(),
        });
        Line::from(spans)
    };
    let all = |form| fans.iter().enumerate().map(|(i, fan)| line(i, fan, form)).collect::<Vec<_>>();
    let fits = |lines: &Vec<Line>| lines.iter().all(|l| l.width() <= usize::from(area.width));
    let lines = (0..5).map(all).find(fits).unwrap_or_else(|| all(4));
    frame.render_widget(Paragraph::new(lines), area);
    for (y, fan) in (area.y..area.bottom()).zip(fans) {
        app.set_spinner(fan.index, Position::new(area.x + 1, y));
    }
}

/// The fans, the graph and the temperatures, for a low and wide pane.
fn side_by_side(frame: &mut Frame, area: Rect, app: &App, snapshot: &Snapshot) {
    let fans = &snapshot.fans;
    let count = u16::try_from(fans.len()).unwrap_or(u16::MAX);
    let graph = area.width >= FULL_COLS;
    // Beside the fans the rest takes at least this.
    let rest = if graph { GAP + GRAPH_W + GAP + TEMP_W } else { GAP + 1 + TEMP_W };
    let card = |rows: u16| rows * 2 + 1 + CARD_W;
    let cards = |rows: u16| count.saturating_mul(card(rows) + GAP).saturating_sub(GAP);
    let drawn = (fan_art::MIN_ROWS..=area.height).rev().find(|rows| cards(*rows).saturating_add(rest) <= area.width);
    let fans_w = match drawn {
        Some(rows) => cards(rows),
        None if area.width >= FAN_WIDE + GAP + GRAPH_WIDE + GAP + TEMP_W => FAN_WIDE,
        None if graph => FAN_W,
        None => area.width - rest,
    };
    let left = area.width - fans_w;
    let temp_w = if left >= GAP + GRAPH_WIDE + GAP + TEMP_WIDE { TEMP_WIDE } else { TEMP_W };
    let [fans_area, _, graph_area, _, temps_area] = Layout::horizontal([
        Constraint::Length(fans_w),
        Constraint::Length(GAP),
        Constraint::Min(0),
        Constraint::Length(if graph { GAP } else { 0 }),
        Constraint::Length(temp_w),
    ])
    .areas(area);
    if let Some(rows) = drawn {
        let mut turning: Option<Rect> = None;
        for (i, fan) in fans.iter().enumerate() {
            let x = fans_area.x + i as u16 * (card(rows) + GAP);
            let y = area.y + (area.height - rows) / 2;
            let drawing = Rect::new(x, y, rows * 2, rows);
            if fan_art::one(frame, drawing, app, fan) {
                turning = Some(turning.map_or(drawing, |t| t.union(drawing)));
            }
            let words = Rect::new(drawing.right() + 1, y + (rows - 4) / 2, CARD_W, 4);
            frame.render_widget(Paragraph::new(card_lines(i, fan, app)), words);
        }
        app.set_spin_area(turning);
    } else if graph && area.height >= DRAWN_ROWS {
        drawings(frame, fans_area, app, fans);
    } else {
        lines(frame, fans_area, app, fans);
    }
    if graph {
        chart::bare_temperatures(frame, graph_area, app, snapshot);
    }
    temps::column(frame, temps_area, app, snapshot);
}

/// What stands beside a fan's drawing: its name, its speed, how it runs, and more of that.
fn card_lines(position: usize, fan: &FanReading, app: &App) -> Vec<Line<'static>> {
    let theme = &app.theme;
    let shown = app.shown(fan);
    let name = Span::styled(format!("Fan {}", fan.index), theme.heading());
    let more = match shown {
        _ if app.along_with(fan.index).is_some() => app.along_with(fan.index).map(|other| format!("with fan {other}")),
        _ if app.is_the_daemons(fan.index) => Some("by the daemon".into()),
        Shown::In(_, Some(target)) => Some(format!("→ {}", format::rpm(target))),
        _ => None,
    };
    let mut state = fans::mode_now(fan, false, app);
    if width(&state) > usize::from(CARD_W) {
        state = briefly(fan, app);
    }
    // The badge has a space before it; words have none.
    if state.first().is_some_and(|s| !s.content.starts_with(' ')) {
        state.insert(0, Span::raw(""));
    }
    vec![
        Line::from(vec![pick(position, app), name]),
        Line::from(vec![speed(fan, app), Span::styled(" rpm", theme.dim())]),
        Line::from(state),
        Line::styled(more.unwrap_or_default(), theme.dim()),
    ]
}

/// The fans drawn turning, then the temperatures, for a narrow and tall pane.
fn drawn(frame: &mut Frame, area: Rect, app: &App, snapshot: &Snapshot) {
    let groups = u16::try_from(snapshot.groups().len()).unwrap_or(u16::MAX);
    // Wide enough for both, the temperatures have their rows first; else the fans do.
    let kept = if area.width >= SIDE_COLS { groups.saturating_add(1) } else { 0 };
    let fans_area = Rect { height: area.height.saturating_sub(kept), ..area };
    let used = drawings(frame, fans_area, app, &snapshot.fans);
    temps::column(frame, below(area, used + 1), app, snapshot);
}

/// Each fan drawn turning, its speed and how it runs below, as large as `area` lets them all be:
/// side by side, or one below the other. A line each when that is too small. The rows it took.
fn drawings(frame: &mut Frame, area: Rect, app: &App, fans: &[FanReading]) -> u16 {
    let count = u16::try_from(fans.len()).unwrap_or(u16::MAX);
    let size = |cols: u16, rows: u16| rows.min(cols.saturating_sub(2).div_ceil(2));
    // With both lines below when that leaves the drawings large enough, else with the speed alone.
    let large = |words: u16| {
        let beside = size(area.width / count, area.height.saturating_sub(words));
        let stacked = size(area.width, (area.height / count).saturating_sub(words));
        let (rows, across) = if stacked > beside { (stacked, 1) } else { (beside, count) };
        (rows >= fan_art::MIN_ROWS).then_some((words, rows, across))
    };
    let Some((words, rows, across)) = large(2).or_else(|| large(1)) else {
        lines(frame, area, app, fans);
        return count.min(area.height);
    };
    let slot_w = area.width / across;
    let mut turning: Option<Rect> = None;
    for (i, fan) in fans.iter().enumerate() {
        let at = i as u16;
        let slot =
            Rect::new(area.x + at % across * slot_w, area.y + at / across * (rows + words), slot_w, rows + words);
        let cols = (rows * 2).min(slot_w - 2);
        let drawing = Rect::new(slot.x + (slot_w - cols) / 2, slot.y, cols, rows);
        if fan_art::one(frame, drawing, app, fan) {
            turning = Some(turning.map_or(drawing, |t| t.union(drawing)));
        }
        let row = |n: u16| Rect::new(slot.x, slot.y + rows + n, slot_w, 1);
        frame.render_widget(speed_below(i, fan, app, words == 1, usize::from(slot_w)).centered(), row(0));
        if words == 2 {
            let forms = [fans::mode_now(fan, true, app), fans::mode_now(fan, false, app), briefly(fan, app)];
            let state = forms.into_iter().find(|s| width(s) <= usize::from(slot_w)).unwrap_or_else(|| vec![mark(app)]);
            frame.render_widget(Line::from(state).centered(), row(1));
        }
    }
    app.set_spin_area(turning);
    (rows + words) * count.div_ceil(across)
}

/// `▸Fan 0 1,349 rpm` below a drawing, or less of it; with the mark when it has to tell alone.
fn speed_below(position: usize, fan: &FanReading, app: &App, alone: bool, cols: usize) -> Line<'static> {
    let theme = &app.theme;
    let forms = (0..3).map(|form| {
        let mut spans = vec![pick(position, app)];
        if alone && is_wrong(fan, app) {
            spans.push(mark(app));
        }
        if form < 1 {
            spans.push(Span::styled(format!("Fan {} ", fan.index), theme.text()));
        }
        spans.push(speed(fan, app));
        if form < 2 {
            spans.push(Span::styled(" rpm", theme.dim()));
        }
        Line::from(spans)
    });
    let forms: Vec<Line> = forms.collect();
    forms.iter().find(|l| l.width() <= cols).unwrap_or(&forms[2]).clone()
}

/// The fans in a row, from all that is said of each down to the speeds: `⣷ Fan 0 1,349 rpm Curve`.
fn row_of_fans(app: &App, fans: &[FanReading], form: usize) -> Line<'static> {
    let theme = &app.theme;
    let mut spans = Vec::new();
    for fan in fans {
        if !spans.is_empty() {
            spans.push(Span::raw(if form < 5 { "  " } else { " " }));
        }
        if form < 4 {
            let wrong = is_wrong(fan, app) && form > 0;
            spans.push(if wrong { mark(app) } else { strip::small(fan, app) });
            spans.push(Span::raw(" "));
        } else if is_wrong(fan, app) {
            spans.push(mark(app));
        }
        if form < 2 {
            spans.push(Span::styled(format!("Fan {} ", fan.index), theme.text()));
        }
        spans.push(speed(fan, app));
        if form < 3 {
            spans.push(Span::styled(" rpm", theme.dim()));
        }
        if form < 1 {
            let state = briefly(fan, app);
            // A lit mode brings a space on either side.
            spans.extend((!state[0].content.starts_with(' ')).then(|| Span::raw(" ")));
            spans.extend(state);
        }
    }
    Line::from(spans)
}

/// All of it in the first row, and in a second one the temperatures, or what is said.
fn line(frame: &mut Frame, area: Rect, app: &App, snapshot: &Snapshot, said: Option<Said>) {
    let cols = usize::from(area.width);
    let first = Rect { height: 1, ..area };
    let fans = |form| row_of_fans(app, &snapshot.fans, form);
    let Some(form) = (0..6).find(|form| fans(*form).width() <= cols) else {
        return speeds(frame, area, app, snapshot, said);
    };
    let mut line = fans(form);
    let mut marked = false;
    // Room for what is said comes before the temperatures, and then before the names: in full where
    // that fits, else in short.
    let alone = area.height == 1;
    if let Some(said) = said.as_ref().filter(|_| alone) {
        let fits = (form..6).find_map(|form| {
            let room = cols.checked_sub(fans(form).width() + 2)?;
            Some((form, said.words(room)?))
        });
        if let Some((with, words)) = fits {
            line = fans(with);
            line.push_span(Span::raw("  "));
            line.push_span(Span::styled(words, said.style));
        } else if said.is_wrong() && !snapshot.fans.iter().any(|f| is_wrong(f, app)) {
            // Not even that: something is wrong, though not with one of the fans.
            line = fans((0..6).find(|form| fans(*form).width() < cols).unwrap_or(5));
            line.spans.insert(0, mark(app));
            marked = true;
        }
    } else if alone {
        let mut temps = figures(snapshot, app, cols.saturating_sub(line.width() + 2));
        if !temps.is_empty() {
            line.push_span(Span::raw("  "));
            line.spans.append(&mut temps);
        }
    }
    frame.render_widget(Paragraph::new(line.clone()), first);
    let skip = u16::from(marked);
    note_spinners(&line.spans[usize::from(skip)..], Position::new(first.x + skip, first.y), app, &snapshot.fans);
    if !alone {
        let second = match said {
            Some(said) => said.line(area.width),
            None => Line::from(figures(snapshot, app, cols)),
        };
        frame.render_widget(second, Rect { y: area.y + 1, height: 1, ..area });
    }
}

/// Notes where the small drawings are in `spans`, drawn from `at` on: each fan has one, or its mark.
fn note_spinners(spans: &[Span], at: Position, app: &App, fans: &[FanReading]) {
    let mut x = at.x;
    let mut fans = fans.iter();
    for span in spans {
        if span.content.chars().any(|c| ('\u{2800}'..='\u{28FF}').contains(&c) || c == '!')
            && let Some(fan) = fans.next()
            && !span.content.contains('!')
        {
            app.set_spinner(fan.index, Position::new(x, at.y));
        }
        x += span.width() as u16;
    }
}

/// The hottest groups, as many as `cols` have room for.
fn figures(snapshot: &Snapshot, app: &App, cols: usize) -> Vec<Span<'static>> {
    let mut spans: Vec<Span> = Vec::new();
    let all = temps::groups(snapshot, snapshot.groups().len().saturating_sub(1));
    for group in &all {
        let next = temps::short(group, app);
        let gap = if spans.is_empty() { 0 } else { 2 };
        if width(&spans) + gap + width(&next) > cols {
            break;
        }
        spans.extend((gap > 0).then(|| Span::raw("  ")));
        spans.extend(next);
    }
    spans
}

/// The speeds alone, for a pane narrower than [`LINE_COLS`]: a fan to a row, or all in one.
fn speeds(frame: &mut Frame, area: Rect, app: &App, snapshot: &Snapshot, said: Option<Said>) {
    let (fans, cols) = (&snapshot.fans, usize::from(area.width));
    if usize::from(area.height) < fans.len() {
        // Four columns for each: what is wrong with one that is cut off shows on those that are not.
        let cut = cols < fans.len() * 5 - 1;
        let all = said.as_ref().is_some_and(Said::is_wrong) || cut && fans.iter().any(|f| is_wrong(f, app));
        let mut spans: Vec<Span> = Vec::new();
        for fan in fans {
            spans.extend((!spans.is_empty()).then(|| Span::raw(" ")));
            let speed = kilo(fan, app);
            spans.push(if all || is_wrong(fan, app) { speed.style(app.theme.error()) } else { speed });
        }
        return frame.render_widget(Line::from(spans), Rect { height: 1, ..area });
    }
    // Something that is wrong with all of it marks every fan, when there is no row for its words.
    let spare = usize::from(area.height) > fans.len();
    let all = said.as_ref().is_some_and(Said::is_wrong) && !spare;
    for (y, fan) in (area.y..).zip(fans) {
        let wrong = is_wrong(fan, app) || all;
        let (small, mut speed) = (strip::small(fan, app), speed(fan, app));
        if speed.width() > cols {
            speed = kilo(fan, app);
        }
        let row = Rect { y, height: 1, ..area };
        let room = cols.saturating_sub(speed.width());
        if wrong && room == 0 {
            speed = speed.style(app.theme.error());
        }
        let before = match room {
            0 => Vec::new(),
            1 => vec![if wrong { mark(app) } else { small }],
            _ => vec![if wrong { mark(app) } else { small }, Span::raw(" ")],
        };
        if room > 0 && !wrong {
            app.set_spinner(fan.index, Position::new(area.x, y));
        }
        frame.render_widget(Line::from([before, vec![speed]].concat()), row);
    }
    if let Some(said) = said.filter(|s| spare && s.is_wrong()) {
        let row = Rect { y: area.y + fans.len() as u16, height: 1, ..area };
        frame.render_widget(said.line(area.width), row);
    }
}

/// A page that does not fit: what it needs, and the way back. What is wrong comes with it.
pub(super) fn too_small(frame: &mut Frame, area: Rect, app: &App, page: &str, (cols, rows): (u16, u16)) {
    let (dim, wide) = (app.theme.dim(), usize::from(area.width));
    let words = [
        format!("{page} needs {cols} × {rows}, this pane is {} × {} · 1 goes back", area.width, area.height),
        format!("{page} needs {cols} × {rows} · 1 goes back"),
        format!("{cols} × {rows} · 1 back"),
        "1 back".to_owned(),
    ];
    let words = words.into_iter().find(|w| w.chars().count() <= wide).unwrap_or_default();
    let said = said_alone(app).filter(Said::is_wrong);
    let mut lines: Vec<Line> = said.iter().map(|s| s.line(area.width)).collect();
    if usize::from(area.height) > lines.len() {
        lines.push(Line::styled(words, dim));
    }
    frame.render_widget(Paragraph::new(lines), area);
}

impl Said {
    fn is_wrong(&self) -> bool {
        self.wrong.is_some()
    }

    /// In full, else what is wrong in short, else that without which fan it is. `None` when even that
    /// is too long.
    fn words(&self, cols: usize) -> Option<String> {
        let short = self.wrong.map(|(fan, what)| fan.map_or(what.to_owned(), |fan| format!("fan {fan} {what}")));
        let forms = [Some(self.long.clone()), short, self.wrong.map(|(_, what)| what.to_owned())];
        forms.into_iter().flatten().find(|words| words.chars().count() <= cols)
    }

    /// The same as a line. What does not fit at all is cut.
    pub(super) fn line(&self, cols: u16) -> Line<'static> {
        let cols = usize::from(cols);
        let cut = || {
            let shortest = self.wrong.map_or(self.long.as_str(), |(_, what)| what);
            shortest.chars().take(cols.saturating_sub(1)).chain(['…']).collect()
        };
        Line::styled(self.words(cols).unwrap_or_else(cut), self.style)
    }
}
