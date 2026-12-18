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

use anemo_core::control::FanControl;
use anemo_core::fan::{FanMode, FanReading};
use anemo_core::sample::Snapshot;
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

use super::{fan_art, panel};
use crate::app::App;
use crate::format;
use crate::icons::Icons;
use crate::slider::{Slider, Slides};
use crate::theme::Theme;

/// `▸Fan 0 ` before the gauge, ` 5,777 rpm` after it.
const NAME_W: usize = 7;
const SPEED_W: usize = 11;
/// A cell partly filled, by eighths.
const PARTIAL: [&str; 8] = ["", "▏", "▎", "▍", "▌", "▋", "▊", "▉"];

pub fn render(frame: &mut Frame, area: Rect, app: &App, snapshot: &Snapshot) {
    let theme = &app.theme;
    let block = panel(theme, format!("{}Fans", app.icons.fans()));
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
    for (i, fan) in snapshot.fans.iter().enumerate() {
        let slides = Slides::Fan { position: i, index: fan.index };
        let range = fan.min.zip(fan.max).filter(|(min, max)| max > min);
        let thumb = range.and_then(|(min, max)| Some(((app.thumb(slides)? - min) / (max - min)).clamp(0.0, 1.0)));
        let selected = i == app.selected && !app.together;
        lines.extend(fan_lines(fan, app.fan_control(fan.index), selected, thumb, width, app));
        if let Some((low, high)) = range {
            sliders.push((slides, low, high));
        }
    }
    if let Some((low, high)) = app.shared_range() {
        lines.extend(together_lines(app, &snapshot.fans, (low, high), width, theme));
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
) -> [Line<'static>; 2] {
    let (theme, icons) = (&app.theme, app.icons);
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

    let held_by_anemo = control.is_some_and(FanControl::owned);
    let word = |icon: &str, words: &str| format!("{icon}{words}");
    let mode = match control {
        Some(FanControl::Taking { .. }) => Span::styled(word(icons.taking(), "taking"), theme.manual()),
        Some(FanControl::Held { .. }) if fan.mode == Some(FanMode::Manual) => {
            Span::styled(word(icons.held(), "held"), theme.manual())
        }
        Some(FanControl::Following { .. }) if fan.mode == Some(FanMode::Manual) => {
            Span::styled(word(icons.curve(), "curve"), theme.manual())
        }
        // The system took it back (a sleep); anemo takes it again shortly.
        Some(FanControl::Following { .. } | FanControl::Held { .. }) => {
            Span::styled(word(icons.taking(), "retaking"), theme.manual())
        }
        Some(FanControl::NotBack) => Span::styled(word(icons.alert(), "NOT BACK"), theme.error()),
        _ => mode(fan.mode, icons, theme),
    };
    let range = match (fan.min, fan.max) {
        (Some(min), Some(max)) => Some(format!(" · {}–{}", format::rpm(min), format::rpm(max))),
        _ => None,
    };
    // anemo's target when it holds or is taking the fan, else the system's when it matters.
    let away_from_target = matches!((fan.target, fan.actual), (Some(t), Some(a)) if (t - a).abs() > 100.0);
    let target = control
        .and_then(FanControl::target)
        .or_else(|| fan.target.filter(|_| fan.mode == Some(FanMode::Manual) || away_from_target))
        .map(|t| format!(" · target {}", format::rpm(t)));
    // Why it is not anemo's, in short; the status line says it in full.
    let (failure, failure_style) = match control {
        Some(FanControl::Failed(_)) => (Some(" · not held".to_owned()), theme.error()),
        _ if fan.mode == Some(FanMode::Manual) && !held_by_anemo => {
            (Some(" · held elsewhere".to_owned()), theme.manual())
        }
        _ => (None, theme.dim()),
    };
    // Whole parts only, never a cut number, by priority: why it is not anemo's, then the
    // target, then the range. They read in the other order.
    let mut room = width.saturating_sub(NAME_W + mode.width());
    let mut keep = |part: &Option<String>| {
        let w = part.as_ref().map_or(0, |p| p.chars().count());
        let fits = part.is_some() && w <= room;
        if fits {
            room -= w;
        }
        fits
    };
    let (show_failure, show_target, show_range) = (keep(&failure), keep(&target), keep(&range));
    let mut second = vec![Span::raw(" ".repeat(NAME_W)), mode];
    if show_range {
        second.extend(range.map(|r| Span::styled(r, theme.dim())));
    }
    if show_target {
        second.extend(target.map(|t| Span::styled(t, theme.dim())));
    }
    if show_failure {
        second.extend(failure.map(|f| Span::styled(f, failure_style)));
    }
    [Line::from(first), Line::from(second)]
}

/// The fans together: a gauge over the range they share, filled to their average speed, the
/// handle at the speed anemo holds them all at; then whether it does, and the range.
fn together_lines(
    app: &App,
    fans: &[FanReading],
    (low, high): (f64, f64),
    width: usize,
    theme: &Theme,
) -> [Line<'static>; 2] {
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

    let held = app.held_together();
    let icons = app.icons;
    let mode = match held {
        _ if app.taking_any() => Span::styled(format!("{}taking", icons.taking()), theme.manual()),
        Some(_) => Span::styled(format!("{}held", icons.held()), theme.manual()),
        None => Span::styled("together", theme.dim()),
    };
    let range = format!(" · {}–{}", format::rpm(low), format::rpm(high));
    let target = held.map(|t| format!(" · target {}", format::rpm(t)));
    // As on a fan's line: the target before the range when only one fits; they read range first.
    let mut room = width.saturating_sub(NAME_W + mode.width());
    let target = target.filter(|t| t.chars().count() <= room);
    room -= target.as_ref().map_or(0, |t| t.chars().count());
    let range = Some(range).filter(|r| r.chars().count() <= room);
    let mut second = vec![Span::raw(" ".repeat(NAME_W)), mode];
    second.extend(range.map(|r| Span::styled(r, theme.dim())));
    second.extend(target.map(|t| Span::styled(t, theme.dim())));
    [Line::from(first), Line::from(second)]
}

fn mode(mode: Option<FanMode>, icons: Icons, theme: &Theme) -> Span<'static> {
    match mode {
        Some(FanMode::Auto) => Span::styled(format!("{}auto", icons.auto()), theme.dim()),
        Some(FanMode::System) => Span::styled(format!("{}system", icons.auto()), theme.dim()),
        Some(FanMode::Manual) => Span::styled("manual", theme.manual()),
        Some(FanMode::Other(v)) => Span::styled(format!("mode {v}"), theme.manual()),
        None => Span::styled("mode ?", theme.dim()),
    }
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
