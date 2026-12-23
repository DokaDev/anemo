//! The fans panel: a gauge from each fan's minimum to its maximum, its speed and mode, what
//! anemo does with it, and which fan the fan keys act on (`▸`); with two fans or more, a line
//! for the fans together over the range they share; below, when there is room, each fan drawn
//! turning (`fan_art`). Each gauge is a slider for the mouse, its handle (`┃`) at the speed
//! anemo holds or is being dragged to.
//!
//! ```text
//! ▸Fan 0 ██▊──┃─────────────────  1,861 rpm
//!        held · 1,350–5,349 · target 2,000
//!  Fan 1 ▏────────────────────────  1,463 rpm
//!        auto · 1,458–5,777
//!  All   █▏───────────────────────  1,662 rpm
//!        together · 1,458–5,349
//! ```
//!
//! A fan held only along with another says so (`Curve · with fan 0`), and one that nobody runs,
//! that it is at its minimum: neither is the Mac's. One that the daemon keeps at a speed says since
//! when, in a colour of its own: it stays so for days, whatever the heat, and is easily forgotten.

use anemo_core::control::FanControl;
use anemo_core::fan::FanReading;
use anemo_core::sample::Snapshot;
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

use super::{fan_art, panel, says};
use crate::app::{App, TOO_OFTEN, remote};
use crate::daemon::remote::wire::Overruled;
use crate::format;
use crate::icons::Icons;
use crate::mode::{Choice, Mode, Shown};
use crate::settings::Setting;
use crate::slider::{Slider, Slides};
use crate::theme::Theme;

/// `▸Fan 0 ` before the gauge, ` 5,777 rpm` after it.
const NAME_W: usize = 7;
const SPEED_W: usize = 11;
/// Below this part of its range a fan is slow, and from this many °C on the Mac is too hot for that.
const LOW: f64 = 0.25;
pub(super) const HOT: f64 = 85.0;
/// A cell partly filled, by eighths.
const PARTIAL: [&str; 8] = ["", "▏", "▎", "▍", "▌", "▋", "▊", "▉"];

pub fn render(frame: &mut Frame, area: Rect, app: &App, snapshot: &Snapshot) {
    let theme = &app.theme;
    let mut block = panel(theme, format!("{}Fans", app.icons.fans()));
    if snapshot.fans.iter().any(|fan| kept_fixed(fan, app)) {
        block = block.title_bottom(Line::styled(" Fixed stays with no window open ", theme.manual()));
    }
    let inner = block.inner(area);
    frame.render_widget(block, area);
    if snapshot.fans.is_empty() {
        frame.render_widget(Paragraph::new("the SMC reports no fans").style(theme.dim()), inner);
        return;
    }
    let width = usize::from(inner.width);
    let bar_w = width.saturating_sub(NAME_W + SPEED_W);
    let mut lines: Vec<Line> = Vec::new();
    let mut sliders = Vec::new();
    let mut words: Vec<(Slides, Vec<Word>)> = Vec::new();
    for (i, fan) in snapshot.fans.iter().enumerate() {
        let slides = Slides::Fan { position: i, index: fan.index };
        let range = fan.min.zip(fan.max).filter(|(min, max)| max > min);
        let thumb = range.and_then(|(min, max)| Some(((app.thumb(slides)? - min) / (max - min)).clamp(0.0, 1.0)));
        let selected = i == app.selected && !app.together;
        let (fan_lines, fan_words) = fan_lines(fan, app.fan_control(fan.index), selected, thumb, width, app);
        lines.extend(fan_lines);
        words.push((slides, fan_words));
        if let Some((low, high)) = range {
            sliders.push((slides, low, high));
        }
    }
    if let Some((low, high)) = app.shared_range() {
        let (all_lines, all_words) = together_lines(app, &snapshot.fans, (low, high), width, theme);
        lines.extend(all_lines);
        words.push((Slides::All, all_words));
        sliders.push((Slides::All, low, high));
    }
    let lines_h = u16::try_from(lines.len()).unwrap_or(u16::MAX);
    let [lines_area, art_area] = Layout::vertical([Constraint::Length(lines_h), Constraint::Min(0)]).areas(inner);
    frame.render_widget(Paragraph::new(lines), lines_area);
    // Each bar where it lies, for the mouse: only those on screen, and only bars at least a
    // cell wide.
    let row_of = |slides: Slides| match slides {
        Slides::Fan { position, .. } => position,
        Slides::All => snapshot.fans.len(),
    };
    let bar_w = u16::try_from(bar_w).unwrap_or(0);
    app.set_sliders(
        sliders
            .into_iter()
            .filter_map(|(slides, low, high)| {
                let y = lines_area.y + u16::try_from(row_of(slides) * 2).ok()?;
                (bar_w > 0 && y < lines_area.bottom()).then(|| Slider {
                    slides,
                    lines: Rect::new(inner.x, y, inner.width, 2).intersection(lines_area),
                    bar: Rect::new(inner.x + NAME_W as u16, y, bar_w, 1),
                    low,
                    high,
                })
            })
            .collect(),
    );
    // And each mode word, a button for the mouse, where it lies whole on screen.
    app.set_choices(
        words
            .into_iter()
            .flat_map(|(slides, words)| words.into_iter().map(move |w| (slides, w)))
            .filter_map(|(slides, (mode, x, w))| {
                let y = lines_area.y + u16::try_from(row_of(slides) * 2 + 1).ok()?;
                let (x, w) = (u16::try_from(x).ok()?, u16::try_from(w).ok()?);
                (y < lines_area.bottom() && x + w <= inner.width).then(|| Choice {
                    slides,
                    mode,
                    area: Rect::new(inner.x + x, y, w, 1),
                })
            })
            .collect(),
    );
    if let Some(turning) = fan_art::render(frame, art_area, app, &snapshot.fans) {
        app.set_spin_area(Some(turning));
    }
}

fn fan_lines(
    fan: &FanReading,
    control: Option<FanControl>,
    selected: bool,
    thumb: Option<f64>,
    width: usize,
    app: &App,
) -> ([Line<'static>; 2], Vec<Word>) {
    let theme = &app.theme;
    let speed = fan.actual.map_or_else(|| "—".to_owned(), format::rpm);
    let spinning = fan.actual.is_some_and(|a| a > 0.0);
    let (marker, name_style) = if selected { ("▸", theme.heading()) } else { (" ", theme.text()) };
    let mut first = vec![
        Span::styled(marker, theme.heading()),
        Span::styled(format!("{:<w$}", format!("Fan {}", fan.index), w = NAME_W - 1), name_style),
    ];
    first.extend(gauge(width.saturating_sub(NAME_W + SPEED_W), fan.fraction(), spinning, thumb, theme));
    first.push(Span::styled(format!(" {speed:>6}"), theme.text().add_modifier(Modifier::BOLD)));
    first.push(Span::styled(" rpm", theme.dim()));

    // How it runs: the three modes to pick from, the one it runs in lit; or why there is no
    // picking (it is held elsewhere, or it did not go back).
    let shown = app.shown(fan);
    let mut second = vec![Span::raw(" ".repeat(NAME_W))];
    let words = mode_words(&mut second, Some(shown), lit(Some(fan), app), app);
    // At the fewest columns of the page there is room for this without its dot.
    let used: usize = second.iter().map(Span::width).sum();
    let failure = failure(control, shown, theme).map(|(words, style)| {
        let whole = used + words.chars().count() <= width;
        (if whole { words } else { words.replace(" ·", "") }, style)
    });
    let target = match shown {
        Shown::In(_, Some(t)) => Some(format!(" → {}", format::rpm(t))),
        _ => None,
    };
    let range = fan.min.zip(fan.max).map(|(min, max)| format!(" · {}–{}", format::rpm(min), format::rpm(max)));
    let going = matches!(shown, Shown::Going(_)).then(|| taking(theme).0.chars().count());
    let room = width.saturating_sub(second.iter().map(Span::width).sum::<usize>() + going.unwrap_or_default());
    let since = since(fan, app).is_some();
    if let Some((words, style)) = beside(fan, shown, app) {
        let fitting = |room: usize| words.iter().find(|w| w.chars().count() <= room).cloned();
        // Since when it is Fixed comes after the speed, or alone where only that fits.
        let after = target.iter().filter(|_| since).flat_map(|t| [t.clone(), t.replace("→ ", "→")]);
        let both =
            after.filter_map(|t| Some((fitting(room.checked_sub(t.chars().count())?)?, t))).map(|(w, t)| (t, w)).next();
        match both {
            Some((target, words)) => second.push(Span::styled(format!("{target}{words}"), style)),
            None => second.extend(fitting(room).map(|words| Span::styled(words, style))),
        }
    }
    let target = target.filter(|_| !since);
    after_words(&mut second, width, going.is_some(), failure, target, range, theme);
    ([Line::from(first), Line::from(second)], words)
}

/// Whether a fan could not be had. One that only waits, since fans were taken too often, is no failure.
pub(super) fn fails(control: FanControl) -> bool {
    matches!(control, FanControl::Failed(e) if e != TOO_OFTEN)
}

/// Why anemo did not get a fan, in short; the status line says it in full. (Another app's fan says
/// so instead of the modes.)
fn failure(control: Option<FanControl>, shown: Shown, theme: &Theme) -> Option<(String, Style)> {
    match control {
        Some(state) if fails(state) && shown != Shown::Elsewhere => Some((" · not held".to_owned(), theme.error())),
        _ => None,
    }
}

/// Whether the daemon keeps this fan at a speed: it does so with no window open too.
pub(super) fn kept_fixed(fan: &FanReading, app: &App) -> bool {
    let daemons = app.remote.as_ref().is_some_and(|remote| remote.fan(fan.index).is_some());
    app.shown(fan).mode() == Some(Mode::Fixed) && (daemons || app.is_the_daemons(fan.index))
}

/// Since when it does, when that is known. Not while heat has the fan at its maximum: it was not set so.
pub(super) fn since(fan: &FanReading, app: &App) -> Option<u64> {
    let remote = app.remote.as_ref()?;
    let hot = matches!(remote.state()?.overruled, Some(Overruled::Hot | Overruled::HotAgain));
    remote.fan(fan.index)?.since.filter(|_| !hot && kept_fixed(fan, app))
}

/// Whether it keeps it slow while the Mac is hot.
pub(super) fn low_while_hot(fan: &FanReading, app: &App) -> bool {
    let place = match (app.shown(fan), fan.min, fan.max) {
        (Shown::In(Mode::Fixed, Some(rpm)), Some(min), Some(max)) if max > min => (rpm - min) / (max - min),
        _ => return false,
    };
    // As the curves read it, so that a moment's heat is none.
    kept_fixed(fan, app) && place < LOW && app.curve_now().is_some_and(|(celsius, ..)| celsius > HOT)
}

/// The colour that a fan the daemon keeps at a speed is marked with.
pub(super) fn fixed_style(fan: &FanReading, app: &App) -> Option<Style> {
    let style = if low_while_hot(fan, app) { app.theme.error() } else { app.theme.manual() };
    kept_fixed(fan, app).then_some(style)
}

/// The style of the lit mode, of a fan or of all of them.
fn lit(fan: Option<&FanReading>, app: &App) -> Style {
    let fans = app.snapshot().map_or(&[][..], |s| &s.fans);
    let marked = match fan {
        Some(fan) => fixed_style(fan, app),
        None => fans.iter().find_map(|fan| fixed_style(fan, app)),
    };
    let badge = app.theme.badge();
    marked.and_then(|style| style.fg).map_or(badge, |colour| badge.bg(colour))
}

/// How long since then, in short: `3d`.
pub(super) fn ago_short(since: u64) -> String {
    let ago = remote::ago(since);
    match ago.split_once(' ') {
        Some((many, unit)) if many.parse::<u64>().is_ok() => format!("{many}{}", &unit[..1]),
        _ => "now".into(),
    }
}

/// The same in full, `just now` for the first minute.
pub(super) fn ago_long(since: u64) -> String {
    Some(remote::ago(since)).filter(|ago| ago.starts_with(|c: char| c.is_ascii_digit())).unwrap_or("just now".into())
}

/// The mode a fan is set to, while the Mac has it all the same.
pub(super) fn set_to(fan: &FanReading, app: &App) -> Option<Mode> {
    let set = app.remote.as_ref()?.fan(fan.index)?.setting?;
    let mode = match set {
        Setting::Mac => return None,
        Setting::Fixed(_) => Mode::Fixed,
        Setting::Custom => Mode::Curve,
    };
    (app.shown(fan) == Shown::In(Mode::Mac, None)).then_some(mode)
}

/// What goes right after the modes of a fan that is not the Mac's though nobody asked for it here:
/// that it goes along with another, that the daemon has it, or that nobody runs it; since when it is
/// Fixed; and what it is set to when it is the Mac's all the same. In shorter and shorter words, for
/// the width.
fn beside(fan: &FanReading, shown: Shown, app: &App) -> Option<([String; 3], Style)> {
    let theme = &app.theme;
    if let Some(other) = app.along_with(fan.index) {
        let words = [format!(" · with fan {other}"), format!(" with fan {other}"), format!(" w/ fan {other}")];
        return Some((words, theme.manual()));
    }
    if let Some(since) = since(fan, app) {
        let (long, short) = (ago_long(since), ago_short(since));
        return Some(([format!(" · {long}"), format!(" · {short}"), format!(" {short}")], theme.manual()));
    }
    if app.is_the_daemons(fan.index) && shown != Shown::NotBack {
        return Some(([" · by the daemon", " by the daemon", " daemon"].map(str::to_owned), theme.dim()));
    }
    let failed = app.fan_control(fan.index).is_some_and(fails);
    if let Some(mode) = set_to(fan, app).filter(|_| !failed) {
        let mode = mode.label();
        let words = [format!(" · set to {mode}"), format!(" set to {mode}"), format!(" set {mode}")];
        return Some((words, theme.manual()));
    }
    let words = [" · at its minimum", " · at minimum", " at minimum"].map(str::to_owned);
    (shown == Shown::Parked).then(|| (words, if failed { theme.error() } else { theme.manual() }))
}

/// How a fan runs, as its line shows it but without the modes to pick: the lit one, and why it is
/// not anemo's or that it is on its way; and, when there is room for `company`, the fan it goes
/// along with.
pub(super) fn mode_now(fan: &FanReading, company: bool, app: &App) -> Vec<Span<'static>> {
    let (theme, icons) = (&app.theme, app.icons);
    let shown = app.shown(fan);
    let going = matches!(shown, Shown::Going(_));
    let beside = beside(fan, shown, app);
    let state = match (&beside, shown) {
        (Some((_, style)), Shown::Parked) => Some(Span::styled("at its minimum", *style)),
        _ => {
            no_mode(shown, app).or_else(|| shown.mode().map(|m| lit_word(m, going, icons, lit(Some(fan), app), theme)))
        }
    };
    let beside = beside.filter(|_| company && shown != Shown::Parked).map(|([words, ..], style)| (words, style));
    let note = failure(app.fan_control(fan.index), shown, theme).or_else(|| going.then(|| taking(theme)));
    state.into_iter().chain(beside.into_iter().chain(note).map(|(n, style)| Span::styled(n, style))).collect()
}

/// The mode a fan runs in or is on its way to (`Fixed…`), alone and without its icon: for where there is
/// little room.
pub(super) fn mode_word(fan: &FanReading, app: &App) -> Option<Span<'static>> {
    let shown = app.shown(fan);
    shown.mode().map(|mode| match shown {
        Shown::Going(_) => Span::styled(format!(" {}…", mode.label()), app.theme.manual()),
        _ => lit_word(mode, false, Icons::NONE, lit(Some(fan), app), &app.theme),
    })
}

/// The fans together: a gauge over the range they share, filled to their average speed, the
/// handle at the speed anemo holds them all at; then whether it does, and the range.
fn together_lines(
    app: &App,
    fans: &[FanReading],
    (low, high): (f64, f64),
    width: usize,
    theme: &Theme,
) -> ([Line<'static>; 2], Vec<Word>) {
    let speeds: Vec<f64> = fans.iter().filter_map(|f| f.actual).collect();
    let average = (!speeds.is_empty()).then(|| speeds.iter().sum::<f64>() / speeds.len() as f64);
    let place = |rpm: f64| ((rpm - low) / (high - low)).clamp(0.0, 1.0);
    let spinning = speeds.iter().any(|s| *s > 0.0);
    let (marker, name_style) = if app.together { ("▸", theme.heading()) } else { (" ", theme.text()) };
    let mut first =
        vec![Span::styled(marker, theme.heading()), Span::styled(format!("{:<w$}", "All", w = NAME_W - 1), name_style)];
    let thumb = app.thumb(Slides::All).map(place);
    first.extend(gauge(width.saturating_sub(NAME_W + SPEED_W), average.map(place), spinning, thumb, theme));
    let speed = average.map_or_else(|| "—".to_owned(), format::rpm);
    first.push(Span::styled(format!(" {speed:>6}"), theme.text().add_modifier(Modifier::BOLD)));
    first.push(Span::styled(" rpm", theme.dim()));

    let shown = app.shown_together();
    let mut second = vec![Span::raw(" ".repeat(NAME_W))];
    // `None`: the fans run in different ways, and no mode is lit.
    let words = mode_words(&mut second, shown, lit(None, app), app);
    let target = match shown {
        Some(Shown::In(_, Some(t))) => Some(format!(" → {}", format::rpm(t))),
        _ => None,
    };
    let mixed = shown.is_none().then(|| (" · mixed".to_owned(), theme.dim()));
    let range = Some(format!(" · {}–{}", format::rpm(low), format::rpm(high)));
    after_words(&mut second, width, matches!(shown, Some(Shown::Going(_))), mixed, target, range, theme);
    ([Line::from(first), Line::from(second)], words)
}

/// Where a mode word sits on its line: the mode, the column it starts at, its width.
pub(crate) type Word = (Mode, usize, usize);

/// Pushes the three mode words, `Mac  Fixed  Curve`, the one the fan runs in lit (with its icon)
/// and the one it is on its way to in the manual colour, none when `shown` is `None`; for a fan
/// held elsewhere, or one that did not go back, that instead. Says where each word went.
fn mode_words(line: &mut Vec<Span<'static>>, shown: Option<Shown>, style: Style, app: &App) -> Vec<Word> {
    let (theme, icons) = (&app.theme, app.icons);
    if let Some(instead) = shown.and_then(|s| no_mode(s, app)) {
        line.push(instead);
        return Vec::new();
    }
    let lit = shown.and_then(Shown::mode);
    let going = matches!(shown, Some(Shown::Going(_)));
    let mut x: usize = line.iter().map(Span::width).sum();
    let mut words = Vec::new();
    for mode in Mode::ALL {
        let word = if lit == Some(mode) {
            lit_word(mode, going, icons, style, theme)
        } else {
            Span::styled(format!(" {} ", mode.label()), theme.dim())
        };
        let w = word.width();
        words.push((mode, x, w));
        x += w;
        line.push(word);
    }
    words
}

/// Said of a fan that reads held while the daemon, which may have it, does not answer.
pub(super) const STILL_HELD: &str = "still held";

/// What stands in place of the modes: the fan is held elsewhere, or it did not go back.
fn no_mode(shown: Shown, app: &App) -> Option<Span<'static>> {
    let (theme, icons) = (&app.theme, app.icons);
    match shown {
        Shown::Elsewhere if says::is_looking(app) => Some(Span::styled("…", theme.dim())),
        Shown::Elsewhere if says::whose_is_unknown(app) => Some(Span::styled(STILL_HELD, theme.manual())),
        Shown::Elsewhere => Some(Span::styled("held elsewhere", theme.manual())),
        Shown::NotBack => Some(Span::styled(format!("{}NOT BACK", icons.alert()), theme.error())),
        Shown::In(..) | Shown::Going(_) | Shown::Parked => None,
    }
}

/// The word of the mode a fan runs in, or is on its way to, with its icon.
fn lit_word(mode: Mode, going: bool, icons: Icons, lit: Style, theme: &Theme) -> Span<'static> {
    let icon = match mode {
        Mode::Mac => icons.machine(),
        Mode::Fixed => icons.held(),
        Mode::Curve => icons.curve(),
    };
    Span::styled(format!(" {icon}{} ", mode.label()), if going { theme.manual() } else { lit })
}

/// Said of a fan on its way to a mode.
fn taking(theme: &Theme) -> (String, Style) {
    (" taking…".to_owned(), theme.manual())
}

/// After the mode words, whole parts by priority: why it is not anemo's or that it is on its way,
/// then the target, then the range. They read in the other order.
fn after_words(
    line: &mut Vec<Span<'static>>,
    width: usize,
    going: bool,
    failure: Option<(String, Style)>,
    target: Option<String>,
    range: Option<String>,
    theme: &Theme,
) {
    let going = going.then(|| taking(theme));
    let note = failure.or(going);
    let mut room = width.saturating_sub(line.iter().map(Span::width).sum());
    let mut keep = |w: usize| {
        let fits = w <= room;
        if fits {
            room -= w;
        }
        fits
    };
    let note = note.filter(|(n, _)| keep(n.chars().count()));
    let target = target.filter(|t| keep(t.chars().count()));
    let range = range.filter(|r| keep(r.chars().count()));
    line.extend(range.map(|r| Span::styled(r, theme.dim())));
    line.extend(target.map(|t| Span::styled(t, theme.dim())));
    line.extend(note.map(|(n, style)| Span::styled(n, style)));
}

/// A gauge `width` cells wide, filled to `fraction` by eighths of a cell. Each filled cell takes
/// the colour of its place on the ramp, so a full gauge runs from cool to hot. A fan that spins
/// at its minimum shows a sliver rather than a bare track; an unknown fraction is a dotted track.
/// A handle (`┃`) marks `thumb`, a place on the gauge, over whatever is there.
pub(crate) fn gauge(
    width: usize,
    fraction: Option<f64>,
    spinning: bool,
    thumb: Option<f64>,
    theme: &Theme,
) -> Vec<Span<'static>> {
    let mut cells = fill(width, fraction, spinning, theme);
    if let Some(place) = thumb.filter(|p| p.is_finite())
        && width > 0
    {
        let at = (place.clamp(0.0, 1.0) * (width - 1) as f64).round() as usize;
        cells[at] = Span::styled("┃", theme.manual().add_modifier(Modifier::BOLD));
    }
    cells
}

fn fill(width: usize, fraction: Option<f64>, spinning: bool, theme: &Theme) -> Vec<Span<'static>> {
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
