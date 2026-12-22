//! Each fan drawn turning, side by side under the fans' lines when there is room: five swept
//! blades around a hub, in a ring, in braille dots. The blades take the colour of the fan's place
//! in its range, as its gauge does; the ring and the hub keep their own, even where a blade
//! shares their cell, so they stay still as the blades turn. A fan that stops, or whose speed is
//! unknown, is drawn dim and still.
//!
//! ```text
//!      ⣀⠤⠒⠊⠉⠉⠉⠑⠒⠤⣀
//!    ⣠⠞⢁⣴⣦⣄   ⠘⣷⣦⡈⠳⣄
//!   ⡰⠁⠔⠛⠛⠛⠻⣷⡄  ⢸⣿⠇ ⠈⢆
//!  ⢠⠃      ⢈⣳⡀⢀⣾⠏   ⠘⡄
//!  ⢸  ⣠⣶⡿⠛⠉⣿⣿⣿⠋⠁  ⢀⣼ ⡇
//!  ⠘⡄⢸⣿⡏  ⢠⡏⠉⠑⢦⣤⣴⣾⣿⡇⢠⠃
//!   ⠱⡀⠻   ⢸⣷⡀   ⠉⠉⠉⢀⠎
//!    ⠙⢦⡀  ⠈⣿⣿⣦⣄⡀ ⢀⡴⠋
//!      ⠉⠒⠤⢄⣈⣉⣁⡠⠤⠒⠉
//!          ▸Fan 0
//! ```

#[cfg(test)]
mod tests;

use std::f64::consts::TAU;

use anemo_core::fan::FanReading;
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

use crate::app::App;
use crate::spin::BLADES;

/// The fewest rows and columns a drawing takes: smaller, and it does not read as a fan.
pub(crate) const MIN_ROWS: u16 = 4;
pub(crate) const MIN_COLS: u16 = 8;
/// How far each blade curves from the hub to its tip, radians, against the turning.
const SWEEP: f64 = 1.3;
/// The hub's radius and the blades' reach, as parts of the drawing's radius.
const HUB: f64 = 0.2;
const TIP: f64 = 0.84;
/// Half a blade's width at the hub and at its tip, radians.
const ROOT_HALF: f64 = 0.08;
const TIP_HALF: f64 = 0.32;
/// Half the ring's thickness, in dots.
const RING_HALF: f64 = 0.55;

/// The dots of one cell, by the part of the drawing they belong to, as braille bits.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Dots {
    pub blade: u8,
    pub hub: u8,
    pub ring: u8,
}

/// What a cell is coloured as.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Part {
    Ring,
    Hub,
    Blade,
}

impl Dots {
    pub fn all(self) -> u8 {
        self.blade | self.hub | self.ring
    }

    /// The part this cell is coloured as. A cell has one colour, and the still parts win it from
    /// a blade that shares it, so the ring and the hub stay still as the blades turn.
    pub fn part(self) -> Option<Part> {
        if self.ring != 0 {
            Some(Part::Ring)
        } else if self.hub != 0 {
            Some(Part::Hub)
        } else if self.blade != 0 {
            Some(Part::Blade)
        } else {
            None
        }
    }

    /// The braille character with these dots; a blank cell is a space.
    pub fn symbol(self) -> char {
        match self.all() {
            0 => ' ',
            dots => char::from_u32(0x2800 + u32::from(dots)).unwrap_or(' '),
        }
    }
}

/// The braille bit of the dot at column `x` (0, 1) and row `y` (0 to 3) of a cell.
const fn bit(x: usize, y: usize) -> u8 {
    match (x, y) {
        (0, 3) => 0x40,
        (1, 3) => 0x80,
        (0, y) => 1 << y,
        (_, y) => 1 << (y + 3),
    }
}

/// A fan `cols` wide and `rows` high, turned `turn` of a turn clockwise. Braille dots are as
/// wide as they are high in a terminal cell, so the drawing is round where it is `cols` = 2 ×
/// `rows`; otherwise it is the largest circle that fits, centred.
pub(crate) fn art(cols: usize, rows: usize, turn: f64) -> Vec<Vec<Dots>> {
    let (width, height) = (cols * 2, rows * 4);
    let (cx, cy) = ((width as f64 - 1.0) / 2.0, (height as f64 - 1.0) / 2.0);
    let radius = width.min(height) as f64 / 2.0 - 0.5;
    let pitch = TAU / f64::from(BLADES);
    // Clockwise on screen, where y grows downward: the angle measured upward shrinks.
    let start = -turn * TAU;
    let mut grid = vec![vec![Dots::default(); cols]; rows];
    if radius <= 0.0 {
        return grid;
    }
    for y in 0..height {
        for x in 0..width {
            let (dx, dy) = (x as f64 - cx, cy - y as f64);
            let distance = dx.hypot(dy);
            let reach = distance / radius;
            let cell = &mut grid[y / 4][x / 2];
            let bit = bit(x % 2, y % 4);
            if reach <= HUB {
                cell.hub |= bit;
            } else if (distance - radius).abs() < RING_HALF {
                cell.ring |= bit;
            } else if reach < TIP {
                // The nearest blade's centre line at this distance, and how far off it this
                // dot lies, within half a pitch either way.
                let centre = start + SWEEP * reach;
                let off = (dy.atan2(dx) - centre).rem_euclid(pitch);
                let off = if off > pitch / 2.0 { pitch - off } else { off };
                if off < ROOT_HALF + (TIP_HALF - ROOT_HALF) * reach {
                    cell.blade |= bit;
                }
            }
        }
    }
    grid
}

/// Draws the fans side by side in `area`, each with its name below, the selected one marked,
/// when they fit. Says where it drew those that turn, if any: the screen must be drawn again
/// soon.
pub(crate) fn render(frame: &mut Frame, area: Rect, app: &App, fans: &[FanReading]) -> Option<Rect> {
    // A blank line above, the name below.
    if fans.is_empty() || area.height < MIN_ROWS + 2 {
        return None;
    }
    let slots = Layout::horizontal(fans.iter().map(|_| Constraint::Fill(1))).split(area);
    // A column of margin either side, so neighbours do not touch.
    let room = slots.iter().map(|s| s.width.saturating_sub(2)).min().unwrap_or(0);
    if room < MIN_COLS {
        return None;
    }
    let rows = (area.height - 2).min(room.div_ceil(2));
    let cols = room.min(rows * 2);
    // The drawings and names, centred in the room.
    let top = area.y + 1 + (area.height - 2 - rows) / 2;
    let theme = &app.theme;
    let mut turning: Option<Rect> = None;
    for (i, (fan, slot)) in fans.iter().zip(slots.iter()).enumerate() {
        let drawing = Rect::new(slot.x + (slot.width - cols) / 2, top, cols, rows);
        if let Some(blades) = one(frame, drawing, app, fan) {
            turning = Some(turning.map_or(blades, |t| t.union(blades)));
        }
        let name = if app.together || i == app.selected {
            Line::from(vec![
                Span::styled("▸", theme.heading()),
                Span::styled(format!("Fan {}", fan.index), theme.heading()),
            ])
        } else {
            Line::styled(format!("Fan {}", fan.index), theme.text())
        }
        .centered();
        frame.render_widget(Paragraph::new(name), Rect::new(slot.x, top + rows, slot.width, 1));
    }
    turning
}

/// What the blades of a drawing that fills `drawing` sweep: around it is only the ring, which stays
/// still.
fn swept(drawing: Rect) -> Rect {
    // As `art` places them: two dots to a column, four to a row.
    let (width, height) = (f64::from(drawing.width) * 2.0, f64::from(drawing.height) * 4.0);
    let reach = (width.min(height) / 2.0 - 0.5) * TIP;
    let before = |dots: f64, each: f64| (((dots - 1.0) / 2.0 - reach).ceil() / each) as u16;
    let (x, y) = (before(width, 2.0), before(height, 4.0));
    Rect::new(drawing.x + x, drawing.y + y, drawing.width - 2 * x, drawing.height - 2 * y)
}

/// Draws one fan in the whole of `drawing`, turned as far as it is now. Where its blades are, if they
/// turn.
pub(super) fn one(frame: &mut Frame, drawing: Rect, app: &App, fan: &FanReading) -> Option<Rect> {
    let theme = &app.theme;
    let spins = app.spin.turning(fan.index);
    let (blade, hub) = if spins {
        let blade = fan.fraction().map_or(theme.text(), |place| Style::new().fg(theme.fan_level(place)));
        (blade, theme.text())
    } else {
        (theme.dim(), theme.dim())
    };
    let dots = |dots: Dots| {
        let style = match dots.part() {
            Some(Part::Blade) => blade,
            Some(Part::Hub) => hub,
            Some(Part::Ring) | None => theme.border(),
        };
        Span::styled(dots.symbol().to_string(), style)
    };
    let rows = art(usize::from(drawing.width), usize::from(drawing.height), app.spin.turn(fan.index));
    let lines: Vec<Line> = rows.into_iter().map(|row| row.into_iter().map(dots).collect()).collect();
    frame.render_widget(Paragraph::new(lines), drawing);
    spins.then(|| swept(drawing))
}
