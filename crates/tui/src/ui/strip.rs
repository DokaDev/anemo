//! The fan strip at the top of the sensors and curve pages: a line for each fan, with a small
//! drawing that turns as the overview's do, its name, its speed and how it runs, in the
//! overview's words and colours. It is only to look at: no keys, nothing for the mouse. It gives
//! way when the page needs the rows, or when a line would be cut (which fan another goes along with
//! is left out first, then the speeds).
//!
//! ```text
//!  ⣷ Fan 0  1,861 rpm   Fixed
//!  ⣟ Fan 1  1,463 rpm   Mac
//! ```

use anemo_core::fan::FanReading;
use anemo_core::sample::Snapshot;
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Position, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

use super::fans;
use crate::app::App;
use crate::format;
use crate::spin::SHAPES;

/// A turn of the small drawing, clockwise: a gap going round the cell's eight dots.
const TURN: [&str; SHAPES] = ["⣷", "⣯", "⣟", "⡿", "⢿", "⣻", "⣽", "⣾"];

/// Draws the strip at the top of `area` when that leaves the page the `need` rows it takes, and
/// returns what is left for the page. Without fans that is all of it.
pub fn render(frame: &mut Frame, area: Rect, app: &App, snapshot: &Snapshot, need: u16) -> Rect {
    let fans = &snapshot.fans;
    let rows = u16::try_from(fans.len()).unwrap_or(u16::MAX);
    if area.height < need.saturating_add(rows) {
        return area;
    }
    let fitting = [(true, true), (true, false), (false, false)]
        .into_iter()
        .map(|(speeds, company)| fans.iter().map(|fan| line(fan, speeds, company, app)).collect::<Vec<_>>())
        .find(|lines| lines.iter().all(|l| l.width() <= usize::from(area.width)));
    let Some(lines) = fitting else { return area };
    let [strip, page] = Layout::vertical([Constraint::Length(rows), Constraint::Min(0)]).areas(area);
    frame.render_widget(Paragraph::new(lines), strip);
    for (y, fan) in (strip.y..).zip(fans) {
        app.set_spinner(fan.index, Position::new(strip.x + 1, y));
    }
    page
}

/// The small drawing of a fan, in the colour of its place in its range as it turns.
pub(super) fn small(fan: &FanReading, app: &App) -> Span<'static> {
    let theme = &app.theme;
    let colour = if app.spin.turning(fan.index) {
        fan.fraction().map_or(theme.text(), |place| Style::new().fg(theme.fan_level(place)))
    } else {
        theme.dim()
    };
    Span::styled(TURN[app.spin.shape(fan.index)], colour)
}

fn line(fan: &FanReading, speed: bool, company: bool, app: &App) -> Line<'static> {
    let theme = &app.theme;
    let mut spans = vec![Span::raw(" "), small(fan, app), Span::styled(format!(" Fan {} ", fan.index), theme.text())];
    if speed {
        let rpm = fan.actual.map_or_else(|| "—".to_owned(), format::rpm);
        spans.push(Span::styled(format!("{rpm:>6}"), theme.text().add_modifier(Modifier::BOLD)));
        spans.push(Span::styled(" rpm  ", theme.dim()));
    }
    spans.extend(fans::mode_now(fan, company, app));
    Line::from(spans)
}
