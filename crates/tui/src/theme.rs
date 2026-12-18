//! Colours: the Dracula palette anemo draws with, the heat ramp for temperatures and fan
//! speeds, and one colour per chart series. In truecolor when the terminal says it has it
//! (`COLORTERM`), else the nearest of the 256 xterm colours.

#[cfg(test)]
mod tests;

use anemo_core::sensor::Group;
use ratatui::style::{Color, Modifier, Style};

pub type Rgb = (u8, u8, u8);

pub const BACKGROUND: Rgb = (40, 42, 54);
pub const FOREGROUND: Rgb = (248, 248, 242);
pub const COMMENT: Rgb = (98, 114, 164);
pub const CYAN: Rgb = (139, 233, 253);
pub const GREEN: Rgb = (80, 250, 123);
pub const ORANGE: Rgb = (255, 184, 108);
pub const PINK: Rgb = (255, 121, 198);
pub const PURPLE: Rgb = (189, 147, 249);
pub const RED: Rgb = (255, 85, 85);
pub const YELLOW: Rgb = (241, 250, 140);

/// The heat ramp: °C and the colour at it; between stops the colour is blended.
const HEAT: [(f64, Rgb); 5] = [(35.0, CYAN), (50.0, GREEN), (65.0, YELLOW), (80.0, ORANGE), (95.0, RED)];

/// The colours of the fans' lines, by fan index (repeating).
const FAN_SERIES: [Rgb; 4] = [CYAN, PINK, GREEN, YELLOW];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Depth {
    TrueColor,
    /// The 256 xterm colours.
    Indexed,
}

impl Depth {
    pub fn detect() -> Depth {
        Depth::from_colorterm(std::env::var("COLORTERM").ok().as_deref())
    }

    pub fn from_colorterm(value: Option<&str>) -> Depth {
        match value {
            Some(v) if v.contains("truecolor") || v.contains("24bit") => Depth::TrueColor,
            _ => Depth::Indexed,
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Theme {
    depth: Depth,
}

impl Theme {
    pub fn new(depth: Depth) -> Theme {
        Theme { depth }
    }

    pub fn rgb(&self, (r, g, b): Rgb) -> Color {
        match self.depth {
            Depth::TrueColor => Color::Rgb(r, g, b),
            Depth::Indexed => Color::Indexed(to_xterm256((r, g, b))),
        }
    }

    pub fn text(&self) -> Style {
        Style::new().fg(self.rgb(FOREGROUND))
    }

    pub fn dim(&self) -> Style {
        Style::new().fg(self.rgb(COMMENT))
    }

    pub fn border(&self) -> Style {
        Style::new().fg(self.rgb(COMMENT))
    }

    pub fn title(&self) -> Style {
        Style::new().fg(self.rgb(PURPLE)).add_modifier(Modifier::BOLD)
    }

    pub fn heading(&self) -> Style {
        Style::new().fg(self.rgb(PINK)).add_modifier(Modifier::BOLD)
    }

    /// The app's name in the header.
    pub fn badge(&self) -> Style {
        Style::new().fg(self.rgb(BACKGROUND)).bg(self.rgb(PURPLE)).add_modifier(Modifier::BOLD)
    }

    /// Something that went wrong, or a guard that tripped.
    pub fn error(&self) -> Style {
        Style::new().fg(self.rgb(RED)).add_modifier(Modifier::BOLD)
    }

    /// A fan in manual mode: worth noticing.
    pub fn manual(&self) -> Style {
        Style::new().fg(self.rgb(ORANGE)).add_modifier(Modifier::BOLD)
    }

    pub fn heat(&self, celsius: f64) -> Color {
        self.rgb(ramp(celsius))
    }

    /// A place between a fan's minimum (0) and maximum (1), on the heat ramp's colours.
    pub fn fan_level(&self, fraction: f64) -> Color {
        let (first, last) = (HEAT[0].0, HEAT[HEAT.len() - 1].0);
        self.rgb(ramp(first + fraction.clamp(0.0, 1.0) * (last - first)))
    }

    pub fn fan_series(&self, index: usize) -> Color {
        self.rgb(FAN_SERIES[index % FAN_SERIES.len()])
    }

    pub fn group_series(&self, group: Group) -> Color {
        self.rgb(match group {
            Group::CpuPerformance => ORANGE,
            Group::CpuEfficiency => YELLOW,
            Group::Gpu => GREEN,
            Group::Storage => CYAN,
            Group::Battery => PURPLE,
            Group::Other => COMMENT,
        })
    }
}

/// The heat ramp's colour at a temperature: the first stop's below it, the last's above it.
pub fn ramp(celsius: f64) -> Rgb {
    let (first, last) = (HEAT[0], HEAT[HEAT.len() - 1]);
    if celsius.is_nan() || celsius <= first.0 {
        return first.1;
    }
    if celsius >= last.0 {
        return last.1;
    }
    let i = HEAT.iter().rposition(|(at, _)| *at <= celsius).unwrap_or(0);
    let ((a_at, a), (b_at, b)) = (HEAT[i], HEAT[i + 1]);
    let t = (celsius - a_at) / (b_at - a_at);
    let mix = |x: u8, y: u8| (f64::from(x) + (f64::from(y) - f64::from(x)) * t).round() as u8;
    (mix(a.0, b.0), mix(a.1, b.1), mix(a.2, b.2))
}

/// The nearest xterm colour: of the 6×6×6 cube (16–231) and the grey ramp (232–255).
pub fn to_xterm256((r, g, b): Rgb) -> u8 {
    const LEVELS: [u8; 6] = [0, 95, 135, 175, 215, 255];
    let level = |v: u8| -> usize {
        match v {
            0..48 => 0,
            48..115 => 1,
            _ => usize::from((v - 35) / 40),
        }
    };
    let (ri, gi, bi) = (level(r), level(g), level(b));
    let cube = (LEVELS[ri], LEVELS[gi], LEVELS[bi]);
    let avg = (u16::from(r) + u16::from(g) + u16::from(b)) / 3;
    let grey_i = (avg.saturating_sub(3) / 10).min(23) as u8;
    let grey_v = 8 + 10 * grey_i;
    let dist = |(x, y, z): Rgb| {
        let d = |p: u8, q: u8| (i32::from(p) - i32::from(q)).pow(2);
        d(x, r) + d(y, g) + d(z, b)
    };
    if dist((grey_v, grey_v, grey_v)) < dist(cube) {
        232 + grey_i
    } else {
        16 + 36 * ri as u8 + 6 * gi as u8 + bi as u8
    }
}
