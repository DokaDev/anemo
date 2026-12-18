//! The fans' bars as sliders: where the last frame drew each bar, what speed a column of it
//! stands for, and the range the fans share when they are moved together.

#[cfg(test)]
mod tests;

use anemo_core::fan::FanReading;
use ratatui::layout::{Position, Rect};

/// Speeds from a slider are whole tens of rpm.
const ROUND_TO: f64 = 10.0;

/// What a slider moves.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Slides {
    /// One fan, by its place among the snapshot's fans and its index.
    Fan { position: usize, index: u8 },
    /// Every fan together, at one speed.
    All,
}

/// A bar as the last frame drew it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Slider {
    pub slides: Slides,
    /// Its lines on screen: a press anywhere on them picks it.
    pub lines: Rect,
    /// The bar itself, one line high: its first column stands for `low`, its last for `high`.
    pub bar: Rect,
    pub low: f64,
    pub high: f64,
}

impl Slider {
    /// The speed at this column of the bar, in tens between its ends; the ends are exactly the
    /// range's (a fan's minimum and maximum are often not whole tens), and a column off either
    /// end is that end.
    pub fn rpm_at(&self, column: u16) -> f64 {
        let last = self.bar.width.saturating_sub(1);
        let at = column.clamp(self.bar.x, self.bar.x + last) - self.bar.x;
        if at == last {
            return self.high;
        }
        if at == 0 {
            return self.low;
        }
        let rpm = self.low + f64::from(at) / f64::from(last) * (self.high - self.low);
        ((rpm / ROUND_TO).round() * ROUND_TO).clamp(self.low, self.high)
    }

    pub fn on_lines(&self, column: u16, row: u16) -> bool {
        self.lines.contains(Position::new(column, row))
    }

    pub fn on_bar(&self, column: u16, row: u16) -> bool {
        self.bar.contains(Position::new(column, row))
    }
}

/// The range every fan can turn at: from the highest minimum to the lowest maximum. Moved
/// together, the fans go no faster than the slowest one's maximum. None with fewer than two
/// fans, a fan whose range is unknown, or ranges that do not meet.
pub fn shared_range(fans: &[FanReading]) -> Option<(f64, f64)> {
    if fans.len() < 2 {
        return None;
    }
    let mut low = f64::MIN;
    let mut high = f64::MAX;
    for fan in fans {
        let (min, max) = (fan.min?, fan.max?);
        low = low.max(min);
        high = high.min(max);
    }
    (low < high).then_some((low, high))
}
