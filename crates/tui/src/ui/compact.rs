//! The overview in a pane too small for the full page, for an anemo left open beside other things.
//! Which of these it is goes by the pane's size alone:
//!
//! - low and wide: the fans, a graph of the temperatures and their figures side by side, the fans
//!   drawn turning when there is room, else a line each;
//! - narrow: the fans drawn turning, with their speed and how they run below, then the temperatures
//!   in the rows left;
//! - narrow and too low for the drawings: a line for each fan, then the temperatures;
//! - one or two rows: all of it in a line; and under [`LINE_COLS`], the speeds alone.
//!
//! Space runs out in this order: the graph, the temperatures, how a fan runs, its name. Its speed
//! stays to the last, and so does a sign of what is wrong: said in words where there is room, else
//! a red `!` in place of the fan's small drawing. A fan the daemon keeps at a speed says so wherever its
//! speed is: `Fixed`, else an `F`, else by the colour of the speed. Nothing here is for the mouse, and the fan keys
//! work where it shows which fan they act on (`▸`, or `All▸` before each). A row to spare says what
//! the keys are, or that this anemo only looks.

#[cfg(test)]
mod tests;

use anemo_core::fan::FanReading;
use anemo_core::sample::{GroupSummary, Snapshot};
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Position, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

use super::{
    Said, answered, aside, chart, elsewhere, fan_art, fans, fans_named, group_short, low_and_hot, noticed, numbers,
    of_fans, offered, pressing, said_alone, says, strip, temps, waits, wrong,
};
use crate::app::{App, ReadOnly, charted};
use crate::format;
use crate::mode::Shown;

/// The fewest columns and rows the full pages take. Narrower, and what is wrong with a fan is cut
/// off its line; lower, and there is no line for a temperature.
pub(super) const FULL_COLS: u16 = 78;
pub(super) const FULL_ROWS: u16 = 14;
/// From here on the fans and the temperatures stand side by side.
const SIDE_COLS: u16 = 56;
/// From here on a narrow pane's drawings have two lines below them where those fit. Lower, one, when
/// that makes the drawings larger.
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
    let said = pressing(app)
        .or_else(|| no_cpu(app, snapshot))
        .or_else(|| answered(app))
        .or_else(|| low_and_hot(app))
        .or_else(|| noticed(app))
        .or_else(|| elsewhere(app))
        .or_else(|| of_fans(app))
        .or_else(|| waits(app))
        .or_else(|| aside(app));
    let (cols, rows) = (area.width, area.height);
    let fans = u16::try_from(snapshot.fans.len()).unwrap_or(u16::MAX);
    if fans == 0 {
        frame.render_widget(Line::styled("the SMC reports no fans", app.theme.dim()), Rect { height: 1, ..area });
        temps::column(frame, below(area, 1), app, snapshot);
    } else if cols < LINE_COLS {
        speeds(frame, area, app, snapshot, said);
    } else if rows < fans.max(2)
        // Wrong with no one fan, it has no fan's line to be marked in.
        || rows <= fans && said.as_ref().is_some_and(|s| s.wrong.as_ref().is_some_and(|(fans, _)| fans.is_empty()))
        // Nor would the offer be seen.
        || rows <= fans && offered(app).is_some()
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
        if cols >= SIDE_COLS && (3..FULL_ROWS).contains(&rows) {
            side_by_side(frame, area, app, snapshot);
        } else {
            drawn(frame, area, app, snapshot, rows < TALL_ROWS);
        }
    }
}

/// Not one CPU sensor reads: said, since a small pane may have no line for a temperature.
fn no_cpu(app: &App, snapshot: &Snapshot) -> Option<Said> {
    snapshot.cpu_lost.then(|| wrong(app, "no CPU temperature reads".into(), None, "no CPU °C"))
}

/// What of `area` lies below its first `rows`.
fn below(area: Rect, rows: u16) -> Rect {
    let rows = rows.min(area.height);
    Rect { y: area.y + rows, height: area.height - rows, ..area }
}

/// Something is wrong with this fan, or nobody known has it.
fn is_wrong(fan: &FanReading, app: &App) -> bool {
    match app.shown(fan) {
        Shown::Elsewhere => !says::is_looking(app),
        Shown::NotBack | Shown::Parked => true,
        _ => app.fan_control(fan.index).is_some_and(fans::fails),
    }
}

fn mark(app: &App) -> Span<'static> {
    Span::styled("!", app.theme.error())
}

/// How a fan runs, or what is wrong with it, in no more than ten columns.
fn briefly(fan: &FanReading, app: &App) -> Vec<Span<'static>> {
    let words = match app.shown(fan) {
        Shown::NotBack => "NOT BACK",
        Shown::Elsewhere if says::is_looking(app) => return vec![Span::styled("…", app.theme.dim())],
        Shown::Elsewhere if says::whose_is_unknown(app) => fans::STILL_HELD,
        Shown::Elsewhere => "elsewhere",
        Shown::Parked => "at minimum",
        _ if is_wrong(fan, app) => "not held",
        Shown::Going(_) => return fans::mode_word(fan, app).into_iter().collect(),
        _ => return fans::mode_now(fan, false, app),
    };
    vec![Span::styled(words, app.theme.error())]
}

/// `▸`, before the fan that the fan keys act on, or `All▸` before each when they act on all.
fn pick(position: usize, app: &App) -> Span<'static> {
    let sign = match () {
        () if app.together => "All▸",
        () if position == app.selected => "▸",
        () => " ",
    };
    Span::styled(sign, app.theme.heading())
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

/// `F` after `gap`: the daemon keeps this fan at a speed, where there is no room for the word.
fn sign(fan: &FanReading, gap: &str, app: &App) -> Option<Span<'static>> {
    fans::fixed_style(fan, app).map(|style| Span::styled(format!("{gap}F"), style))
}

/// A line for each fan, the longest there is room for that suits them all.
fn lines(frame: &mut Frame, area: Rect, app: &App, fans: &[FanReading]) {
    let theme = &app.theme;
    let line = |position: usize, fan: &FanReading, form: usize, short: bool| {
        // Where there are words for what is wrong they need no mark.
        let small = if form >= 3 && is_wrong(fan, app) { mark(app) } else { strip::small(fan, app) };
        let mut spans = vec![pick(position, app), small];
        if form < 4 {
            let name = if short { "F" } else { "Fan " };
            spans.push(Span::styled(format!(" {name}{}", fan.index), theme.text()));
        }
        let speed = speed(fan, app);
        let before = if form < 4 { 7 } else { 6 };
        spans.extend([Span::raw(" ".repeat(usize::saturating_sub(before, speed.width()))), speed]);
        if form < 5 {
            spans.push(Span::styled(" rpm", theme.dim()));
        }
        spans.extend(match form {
            0 | 1 => [vec![Span::raw(" ")], fans::mode_now(fan, form == 0, app)].concat(),
            2 => [vec![Span::raw(" ")], briefly(fan, app)].concat(),
            _ => sign(fan, if form < 5 { " " } else { "" }, app).into_iter().collect(),
        });
        Line::from(spans)
    };
    let all = |(form, short)| fans.iter().enumerate().map(|(i, fan)| line(i, fan, form, short)).collect::<Vec<_>>();
    // A shorter name makes up for `All▸`, so nothing else has to go for it.
    let forms = (0..6).flat_map(|form| [(form, false), (form, true)]).filter(|(_, short)| !short || app.together);
    let fits = |lines: &Vec<Line>| lines.iter().all(|l| l.width() <= usize::from(area.width));
    let lines = forms.map(all).find(fits).unwrap_or_else(|| all((5, false)));
    frame.render_widget(Paragraph::new(lines), area);
    for (y, fan) in (area.y..area.bottom()).zip(fans) {
        app.set_spinner(fan.index, Position::new(area.x + pick(0, app).width() as u16, y));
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
            if let Some(blades) = fan_art::one(frame, drawing, app, fan) {
                turning = Some(turning.map_or(blades, |t| t.union(blades)));
            }
            let words = Rect::new(drawing.right() + 1, y + (rows - 4) / 2, CARD_W, 4);
            frame.render_widget(Paragraph::new(card_lines(i, fan, app)), words);
        }
        app.set_spin_area(turning);
    } else if let Some(plan) = plan(fans_area, app, fans, !graph, true).filter(|_| !graph || area.height >= DRAWN_ROWS)
    {
        let signed = all_below(frame, fans_area, app, fans, &plan);
        drawings(frame, fans_area, app, fans, &plan, signed);
    } else {
        lines(frame, fans_area, app, fans);
    }
    if graph {
        chart::bare_temperatures(frame, graph_area, app, snapshot);
    }
    temps_and_hint(frame, temps_area, app, snapshot);
}

/// What stands beside a fan's drawing: its name, its speed, how it runs, and more of that.
fn card_lines(position: usize, fan: &FanReading, app: &App) -> Vec<Line<'static>> {
    let theme = &app.theme;
    let shown = app.shown(fan);
    let name = Span::styled(format!("Fan {}", fan.index), theme.heading());
    let more = match shown {
        _ if app.along_with(fan.index).is_some() => app.along_with(fan.index).map(|other| format!("with fan {other}")),
        _ if fans::kept_fixed(fan, app) => kept_card(fan, app),
        _ if app.is_the_daemons(fan.index) => Some("by the daemon".into()),
        Shown::In(_, Some(target)) => Some(format!("→ {}", format::rpm(target))),
        _ => fans::set_to(fan, app).map(|mode| format!("set to {}", mode.label())),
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

/// `→ 2,000 · 3d` beside the drawing of a fan that the daemon keeps at a speed.
fn kept_card(fan: &FanReading, app: &App) -> Option<String> {
    let since = fans::since(fan, app);
    let target = match app.shown(fan) {
        Shown::In(_, target) => target.map(|rpm| format!("→ {}", format::rpm(rpm))),
        _ => None,
    };
    match (target, since) {
        (Some(target), Some(since)) => {
            let forms =
                [format!("{target} · {}", fans::ago_long(since)), format!("{target} · {}", fans::ago_short(since))];
            forms.into_iter().find(|form| form.chars().count() <= usize::from(CARD_W)).or(Some(target))
        }
        (target, since) => target.or(since.map(fans::ago_long)).or(Some("by the daemon".into())),
    }
}

/// The fans drawn turning, or a line each where that does not fit, then the temperatures and what the
/// keys do in the rows left. `low`: with little height.
fn drawn(frame: &mut Frame, area: Rect, app: &App, snapshot: &Snapshot, low: bool) {
    let fans = &snapshot.fans;
    let groups = u16::try_from(snapshot.groups().len()).unwrap_or(u16::MAX);
    // Wide enough for both, the temperatures have their rows first; else the fans do, but for one row
    // that they can do without.
    let narrow = area.width < SIDE_COLS;
    let kept = if narrow { 1 } else { groups.saturating_add(1) };
    let less = Rect { height: area.height.saturating_sub(kept), ..area };
    let plan = [(less, false), (area, false), (less, true), (area, true)]
        .into_iter()
        .find_map(|(room, bare)| plan(room, app, fans, low, bare));
    let Some(plan) = plan else {
        lines(frame, area, app, fans);
        let rest = below(area, u16::try_from(fans.len()).unwrap_or(u16::MAX));
        return temps_and_hint(frame, rest, app, snapshot);
    };
    drawings(frame, area, app, fans, &plan, false);
    let rest = below(area, plan.height(fans.len()));
    match rest.height {
        0..=2 => {
            foot(frame, rest, app, snapshot);
            hint(frame, rest, app);
        }
        _ => temps_and_hint(frame, below(rest, 1), app, snapshot),
    }
}

/// How the fans are drawn large: each `rows` high with `words` lines below, `across` side by side.
struct Plan {
    rows: u16,
    words: u16,
    across: u16,
}

impl Plan {
    /// The rows that this many fans take.
    fn height(&self, fans: usize) -> u16 {
        (self.rows + self.words) * (fans as u16).div_ceil(self.across)
    }
}

/// The fans drawn as large as `area` lets them all be, side by side or one below the other. `None`
/// when that is too small for a drawing; unless `bare`, also when it leaves no room for how they run.
fn plan(area: Rect, app: &App, fans: &[FanReading], low: bool, bare: bool) -> Option<Plan> {
    let count = u16::try_from(fans.len()).unwrap_or(u16::MAX);
    let size = |cols: u16, rows: u16| rows.min(cols.saturating_sub(2).div_ceil(2));
    let large = |words: u16| {
        let beside = size(area.width / count, area.height.saturating_sub(words));
        let stacked = size(area.width, (area.height / count).saturating_sub(words));
        let (rows, across) = if stacked > beside { (stacked, 1) } else { (beside, count) };
        (rows >= fan_art::MIN_ROWS).then_some(Plan { rows, words, across })
    };
    // Whether a line has room for the speed and how the fan runs. Not by which fan is picked: the
    // drawings stay as they are when another is.
    let fits = |plan: &Plan, form: usize| {
        let cols = usize::from(area.width / plan.across);
        fans.iter().all(|fan| in_a_line(Span::raw(" "), fan, app, form).width() <= cols)
    };
    let two = large(2);
    // Low, a line saved makes the drawings larger.
    let in_one = large(1).filter(|one| low && fits(one, 1) && two.as_ref().is_none_or(|two| one.rows > two.rows));
    in_one.or(two).or_else(|| large(1).filter(|one| bare || fits(one, 2)))
}

/// Says `▸All fans` below the drawings where `All▸` before each would cost a speed its `rpm`, and there
/// is a row to spare. Whether it did.
fn all_below(frame: &mut Frame, area: Rect, app: &App, fans: &[FanReading], plan: &Plan) -> bool {
    let rest = below(area, plan.height(fans.len()));
    let cols = usize::from(area.width / plan.across);
    let fits = fans.iter().all(|fan| "All▸ rpm".chars().count() + speed(fan, app).width() <= cols);
    let needed = app.together && plan.words == 2 && !fits && !rest.is_empty();
    if needed {
        frame.render_widget(Line::styled("▸All fans", app.theme.heading()), Rect { height: 1, ..rest });
    }
    needed
}

/// Each fan drawn turning, its speed and how it runs below, as `plan` has it. `signed`: that
/// all are picked is said already.
fn drawings(frame: &mut Frame, area: Rect, app: &App, fans: &[FanReading], plan: &Plan, signed: bool) {
    let Plan { rows, words, across } = *plan;
    let slot_w = area.width / across;
    let slot_cols = usize::from(slot_w);
    // `All▸` has no blank before it, as an unpicked fan has: one column keeps neighbours apart.
    let speed_cols = slot_cols - usize::from(app.together && across > 1 && !signed);
    let one_line = |form| -> Vec<Line> {
        fans.iter().enumerate().map(|(i, fan)| in_a_line(pick(i, app), fan, app, form)).collect()
    };
    let fits = |lines: &Vec<Line>| lines.iter().all(|l| l.width() <= slot_cols);
    let one_line = (0..3).map(one_line).find(fits).filter(|_| words == 1);
    let below = |fan, pick, cols| speed_below(pick, fan, app, words == 1, cols);
    // Too narrow to keep them apart with `All▸` before each, the first has it for all.
    let apart = fans.iter().enumerate().all(|(i, fan)| below(fan, pick(i, app), speed_cols).width() <= speed_cols);
    let mut turning: Option<Rect> = None;
    for (i, fan) in fans.iter().enumerate() {
        let at = i as u16;
        let slot =
            Rect::new(area.x + at % across * slot_w, area.y + at / across * (rows + words), slot_w, rows + words);
        let cols = (rows * 2).min(slot_w - 2);
        let drawing = Rect::new(slot.x + (slot_w - cols) / 2, slot.y, cols, rows);
        if let Some(blades) = fan_art::one(frame, drawing, app, fan) {
            turning = Some(turning.map_or(blades, |t| t.union(blades)));
        }
        let row = |n: u16| Rect::new(slot.x, slot.y + rows + n, slot_w, 1);
        let (sign, cols) = match i {
            0 if !signed && !apart => (pick(i, app), slot_cols),
            _ if signed || !apart => (Span::styled("▸", app.theme.heading()), speed_cols),
            _ => (pick(i, app), speed_cols),
        };
        let line = one_line.as_ref().map_or_else(|| below(fan, sign, cols), |l| l[i].clone());
        frame.render_widget(line.centered(), row(0));
        if words == 2 {
            let forms = [fans::mode_now(fan, true, app), fans::mode_now(fan, false, app), briefly(fan, app)];
            let state = forms.into_iter().find(|s| width(s) <= slot_cols).unwrap_or_else(|| vec![mark(app)]);
            frame.render_widget(Line::from(state).centered(), row(1));
        }
    }
    app.set_spin_area(turning);
}

/// `▸Fan 0 1,349 rpm Fixed` in the one line below a drawing; without the name in form 1, nor `rpm` in
/// form 2.
fn in_a_line(pick: Span<'static>, fan: &FanReading, app: &App, form: usize) -> Line<'static> {
    let theme = &app.theme;
    let mut spans = vec![pick];
    if form < 1 {
        spans.push(Span::styled(format!("Fan {} ", fan.index), theme.text()));
    }
    spans.push(speed(fan, app));
    if form < 2 {
        spans.push(Span::styled(" rpm", theme.dim()));
    }
    if is_wrong(fan, app) {
        spans.push(Span::raw(" "));
        spans.extend(briefly(fan, app));
        // Before the next fan's `All▸`.
        spans.extend(app.together.then(|| Span::raw(" ")));
    } else {
        // The badge has a space on either side, a mode on its way (`Fixed…`) one before it.
        spans.extend(fans::mode_word(fan, app));
        let going = app.together && matches!(app.shown(fan), Shown::Going(_));
        spans.extend(going.then(|| Span::raw(" ")));
    }
    Line::from(spans)
}

/// The groups' temperatures in `area`, a line each; in short when that leaves out one that does not
/// read. Then a hint, where they leave room.
fn temps_and_hint(frame: &mut Frame, area: Rect, app: &App, snapshot: &Snapshot) {
    let (groups, room) = (snapshot.groups(), usize::from(area.height));
    let lost = groups.iter().filter(|g| charted(**g) && snapshot.summary(**g).max.is_none()).count();
    // A line for each of those and one for the hottest.
    if room >= groups.len() || room > lost {
        temps::column(frame, area, app, snapshot);
    } else {
        foot(frame, area, app, snapshot);
    }
    hint(frame, area, app);
}

/// What the keys do where they act on a fan, or that this anemo only looks; from long to short. None
/// where it only reads for another reason: that is said instead.
fn hints(app: &App) -> &'static [&'static str] {
    let fans = app.snapshot().map_or(0, |s| s.fans.len());
    match app.read_only() {
        Some(ReadOnly::View) => &["view only · ? keys", "view only"],
        Some(_) => &[],
        None if fans > 1 => &[
            "j/k fan · space mode · +/- rpm · ? keys",
            "j/k · space · +/- · ? keys",
            "j/k · space · ?",
            "j/k space ?",
            "? keys",
        ],
        None => &["space mode · +/- rpm · ? keys", "space · +/- · ? keys", "space · ?", "? keys"],
    }
}

/// The longest hint there is room for in the last row of `area`: at the end of what is drawn there, or
/// alone.
fn hint(frame: &mut Frame, area: Rect, app: &App) {
    if area.is_empty() {
        return;
    }
    let row = Rect { y: area.bottom() - 1, height: 1, ..area };
    let buffer = frame.buffer_mut();
    let blank = row.columns().rev().take_while(|cell| buffer[cell.as_position()].symbol() == " ").count();
    let empty = blank == usize::from(row.width);
    let room = if empty { blank } else { blank.saturating_sub(2) };
    if let Some(words) = hints(app).iter().find(|h| h.chars().count() <= room) {
        let line = Line::styled(*words, app.theme.dim());
        frame.render_widget(if empty { line } else { line.right_aligned() }, row);
    }
}

/// `CPU 88° · GPU 63°` in the few rows of `area`, as many as there is room for. The CPU is its hotter
/// kind of core; when one of them does not read, each has its name.
fn foot(frame: &mut Frame, area: Rect, app: &App, snapshot: &Snapshot) {
    let (cols, rows) = (usize::from(area.width), usize::from(area.height));
    let fit = |groups: &[GroupSummary]| foot_lines(groups, app, snapshot, cols).len() <= rows;
    let lines = foot_lines(&temps::by_need(snapshot, fit), app, snapshot, cols);
    frame.render_widget(Paragraph::new(lines), area);
}

fn foot_lines(groups: &[GroupSummary], app: &App, snapshot: &Snapshot, cols: usize) -> Vec<Line<'static>> {
    let theme = &app.theme;
    let cores = snapshot.groups().into_iter().filter(|g| temps::is_cpu(*g));
    let cores: Vec<bool> = cores.map(|g| snapshot.summary(g).max.is_some()).collect();
    let one_lost = cores.contains(&true) && cores.contains(&false);
    let mut lines: Vec<Line> = Vec::new();
    let mut cpu = false;
    for s in groups {
        let as_cpu = temps::is_cpu(s.group) && !one_lost;
        if as_cpu && std::mem::replace(&mut cpu, true) {
            continue;
        }
        let name = if as_cpu { "CPU" } else { group_short(s.group) };
        let max = match s.max {
            Some(c) => Span::styled(format!("{c:.0}°"), Style::new().fg(theme.heat(c)).add_modifier(Modifier::BOLD)),
            None => Span::styled("—", theme.dim()),
        };
        let part = [Span::styled(format!("{name} "), Style::new().fg(theme.group_series(s.group))), max];
        match lines.last_mut() {
            Some(line) if line.width() + 3 + width(&part) <= cols => {
                line.push_span(Span::styled(" · ", theme.dim()));
                line.spans.extend(part);
            }
            _ => lines.push(Line::from(part.to_vec())),
        }
    }
    lines
}

/// `▸Fan 0 1,349 rpm` below a drawing, or less of it; with the mark when it has to tell alone.
fn speed_below(pick: Span<'static>, fan: &FanReading, app: &App, alone: bool, cols: usize) -> Line<'static> {
    let theme = &app.theme;
    // A fan that the daemon keeps at a speed has its sign here where no row below says it.
    let kept = |gap: &str| if alone { sign(fan, gap, app) } else { None };
    let gaps: &[(usize, &str)] = if kept("").is_some() {
        &[(0, " "), (1, " "), (2, " "), (2, ""), (3, "")]
    } else {
        &[(0, ""), (1, ""), (2, ""), (3, "")]
    };
    let forms = gaps.iter().map(|&(form, gap)| {
        let mut spans = vec![pick.clone()];
        if alone && is_wrong(fan, app) {
            spans.push(mark(app));
        }
        if form < 1 {
            spans.push(Span::styled(format!("Fan {} ", fan.index), theme.text()));
        }
        spans.push(if form < 3 { speed(fan, app) } else { kilo(fan, app) });
        if form < 2 {
            spans.push(Span::styled(" rpm", theme.dim()));
        }
        spans.extend(kept(gap));
        Line::from(spans)
    });
    let forms: Vec<Line> = forms.collect();
    forms.iter().find(|l| l.width() <= cols).unwrap_or(&forms[forms.len() - 1]).clone()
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
        } else {
            spans.extend(sign(fan, if form < 4 { " " } else { "" }, app));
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

/// The groups that say the most, as many as `cols` have room for.
fn figures(snapshot: &Snapshot, app: &App, cols: usize) -> Vec<Span<'static>> {
    let mut spans: Vec<Span> = Vec::new();
    let fit = |groups: &[GroupSummary]| {
        groups.iter().map(|s| width(&temps::short(s, app))).sum::<usize>() + 2 * (groups.len() - 1) <= cols
    };
    for group in &temps::by_need(snapshot, fit) {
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
        let signs = fans.iter().filter(|fan| fans::kept_fixed(fan, app)).count();
        let signed = fans.iter().map(|fan| kilo(fan, app).width() + 1).sum::<usize>() + signs <= cols + 1;
        let mut spans: Vec<Span> = Vec::new();
        for fan in fans {
            spans.extend((!spans.is_empty()).then(|| Span::raw(" ")));
            let (speed, fixed) = (kilo(fan, app), fans::fixed_style(fan, app));
            spans.push(match fixed {
                _ if all || is_wrong(fan, app) => speed.style(app.theme.error()),
                Some(style) if !signed => speed.style(style),
                _ => speed,
            });
            spans.extend(sign(fan, "", app).filter(|_| signed));
        }
        return frame.render_widget(Line::from(spans), Rect { height: 1, ..area });
    }
    // Something that is wrong with all of it marks every fan, when there is no row for its words.
    let spare = usize::from(area.height) > fans.len();
    let all = said.as_ref().is_some_and(Said::is_wrong) && !spare;
    for (y, fan) in (area.y..).zip(fans) {
        let wrong = is_wrong(fan, app) || all;
        let (small, mut speed) = (strip::small(fan, app), speed(fan, app));
        let fixed = fans::fixed_style(fan, app);
        let signed = usize::from(fixed.is_some());
        if speed.width() + signed > cols {
            speed = kilo(fan, app);
        }
        // The sign has a column of its own; without one the speed has its colour, and where not even a
        // speed is whole it stands alone.
        let mut after = Vec::new();
        if let Some(style) = fixed {
            match cols.checked_sub(speed.width()) {
                Some(0) => speed = speed.style(style),
                Some(room) => after.extend(sign(fan, if room >= 4 { " " } else { "" }, app)),
                None => speed = Span::styled("F", style),
            }
        }
        let row = Rect { y, height: 1, ..area };
        let room = cols.saturating_sub(speed.width() + width(&after));
        if wrong && room == 0 {
            speed = speed.style(app.theme.error());
        }
        // Beside the sign alone nothing turns.
        let alone = speed.content == "F" && !wrong;
        let before = match room {
            _ if alone => Vec::new(),
            0 => Vec::new(),
            1 => vec![if wrong { mark(app) } else { small }],
            _ => vec![if wrong { mark(app) } else { small }, Span::raw(" ")],
        };
        if room > 0 && !wrong && !alone {
            app.set_spinner(fan.index, Position::new(area.x, y));
        }
        frame.render_widget(Line::from([before, vec![speed], after].concat()), row);
    }
    if let Some(said) =
        said.filter(|s| spare && (s.is_wrong() || s.short.iter().any(|words| words.chars().count() <= cols)))
    {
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

    /// In full, else what is wrong in short, with several fans by their numbers alone if need be, else
    /// that without which fan it is. `None` when even that is too long.
    pub(super) fn words(&self, cols: usize) -> Option<String> {
        let short = |(fans, what): &(Vec<u8>, &'static str)| match fans.is_empty() {
            true => (*what).to_owned(),
            false => format!("{} {what}", fans_named(fans)),
        };
        let several = self.wrong.as_ref().filter(|(fans, _)| fans.len() > 1);
        let numbered = several.map(|(fans, what)| format!("{} {what}", numbers(fans)));
        let what = self.wrong.as_ref().map(|(_, what)| (*what).to_owned());
        let shorter = [self.wrong.as_ref().map(short), numbered, what].into_iter().flatten();
        let forms = std::iter::once(self.long.clone()).chain(self.short.iter().cloned()).chain(shorter);
        forms.into_iter().find(|words| words.chars().count() <= cols)
    }

    /// On the bottom line of a full page: in full, unless there are shorter words that fit better.
    pub(super) fn on_a_page(&self, cols: usize) -> &str {
        let mut forms = std::iter::once(&self.long).chain(&self.short);
        forms.find(|words| words.chars().count() <= cols).unwrap_or(&self.long)
    }

    /// The same as a line. What does not fit at all is cut.
    pub(super) fn line(&self, cols: u16) -> Line<'static> {
        let cols = usize::from(cols);
        let cut = || {
            let shortest = self.wrong.as_ref().map_or(self.long.as_str(), |(_, what)| what);
            shortest.chars().take(cols.saturating_sub(1)).chain(['…']).collect()
        };
        Line::styled(self.words(cols).unwrap_or_else(cut), self.style)
    }
}
