//! How far each fan's drawing has turned. A real fan turns some 20 to 90 times a second, far
//! faster than a terminal can show, so the drawing turns at a pace of its own that follows the
//! fan's place in its range: slowest at its minimum, fastest at its maximum, still when it
//! stops. The pace eases toward a new speed rather than jumping with each sample.

#[cfg(test)]
mod tests;

use std::time::{Duration, Instant};

use anemo_core::fan::FanReading;

/// How often the screen is drawn while a fan drawing turns.
pub const FRAME: Duration = Duration::from_millis(70);
/// The blades of a fan drawing. The drawing looks the same a blade's turn further on.
pub const BLADES: u32 = 5;
/// Turns a second of a fan drawing at its fan's minimum and maximum. At the fastest, a frame on
/// time turns it less than [`MOST_A_STEP`].
pub const SLOWEST: f64 = 0.2;
pub const FASTEST: f64 = 0.9;
/// The most a drawing turns from one frame to the next: a third of the way to the next blade.
/// Further, and the eye may read the blades as turning back; a late frame turns it this far and
/// no further.
pub const MOST_A_STEP: f64 = 1.0 / (3.0 * BLADES as f64);
/// The shapes a one-cell drawing goes through in a turn.
pub const SHAPES: usize = 8;
/// When a fan's range is unknown, the speed taken as its maximum.
const FALLBACK_MAX_RPM: f64 = 6000.0;
/// How quickly the pace follows a new speed: about two thirds of the way in this time.
const EASE: Duration = Duration::from_millis(500);
/// A pace this close to its goal, in turns a second, is taken as there.
const SETTLED: f64 = 0.005;
/// The most time one step eases the pace by: after a stall or a sleep the pace moves as it would
/// in a quarter of a second, not as far as the whole gap would take it.
const MAX_STEP: Duration = Duration::from_millis(250);

/// Turns a second for the drawing of a fan reading so: none when it stops or its speed is
/// unknown.
pub fn turns_per_second(fan: &FanReading) -> f64 {
    match fan.actual {
        Some(actual) if actual > 0.0 => {
            let place = fan.fraction().unwrap_or_else(|| (actual / FALLBACK_MAX_RPM).clamp(0.0, 1.0));
            SLOWEST + place * (FASTEST - SLOWEST)
        }
        _ => 0.0,
    }
}

/// Where a fan's drawing starts: half a blade on for each fan before it.
fn start(index: u8) -> f64 {
    (f64::from(index) * 0.5 / f64::from(BLADES)).rem_euclid(1.0)
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Turning {
    /// How far it has turned, in turns, `0..1`.
    turn: f64,
    /// Turns a second, eased toward its fan's.
    pace: f64,
}

/// The turning of each fan's drawing, by fan index.
#[derive(Debug, Default)]
pub struct Spin {
    fans: Vec<(u8, Turning)>,
    at: Option<Instant>,
}

impl Spin {
    /// Turns each fan's drawing by the time since the last step, at a pace easing toward what
    /// its reading asks for. The first step only notes the time.
    pub fn advance(&mut self, now: Instant, fans: &[FanReading]) {
        let elapsed = self.at.map_or(Duration::ZERO, |at| now.saturating_duration_since(at).min(MAX_STEP));
        self.at = Some(now);
        let dt = elapsed.as_secs_f64();
        let follow = 1.0 - (-dt / EASE.as_secs_f64()).exp();
        for fan in fans {
            let goal = turns_per_second(fan);
            let turning = match self.fans.iter_mut().find(|(i, _)| *i == fan.index) {
                Some((_, t)) => t,
                None => {
                    // A fan seen for the first time starts at its own pace, half a blade on
                    // from the fan before it, so side by side they do not look like copies.
                    self.fans.push((fan.index, Turning { turn: start(fan.index), pace: goal }));
                    continue;
                }
            };
            turning.pace += (goal - turning.pace) * follow;
            // Easing never quite arrives: close enough is there, so a stopped fan's drawing
            // stops and the screen rests.
            if (goal - turning.pace).abs() < SETTLED {
                turning.pace = goal;
            }
            turning.turn = (turning.turn + (turning.pace * dt).min(MOST_A_STEP)).rem_euclid(1.0);
        }
    }

    /// How far this fan's drawing has turned, in turns, `0..1`.
    pub fn turn(&self, index: u8) -> f64 {
        self.get(index).map_or(0.0, |t| t.turn)
    }

    /// Which of [`SHAPES`] a one-cell drawing of this fan shows. A frame turns a fan less than one of
    /// them ([`MOST_A_STEP`]), so none is skipped.
    pub fn shape(&self, index: u8) -> usize {
        (self.turn(index) * SHAPES as f64) as usize % SHAPES
    }

    /// How far a large drawing has turned that moves only as the one-cell one does: a quarter of the way
    /// to the next blade with each of its shapes. It asks for no more frames than that one, and after
    /// the last shape it looks as it did at the first.
    pub fn stepped(&self, index: u8) -> f64 {
        start(index) + self.shape(index) as f64 / f64::from(4 * BLADES)
    }

    /// Whether this fan's drawing turns: the screen must be drawn again to show it.
    pub fn turning(&self, index: u8) -> bool {
        self.get(index).is_some_and(|t| t.pace > 0.0)
    }

    fn get(&self, index: u8) -> Option<&Turning> {
        self.fans.iter().find(|(i, _)| *i == index).map(|(_, t)| t)
    }
}
