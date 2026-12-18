//! Fan curves: how fast a fan should turn at a temperature.
//!
//! A curve is a few points, each a temperature and a place in the fan's range (0 its minimum, 1
//! its maximum), joined by straight lines and flat beyond the ends. A place in the range rather
//! than rpm lets one curve fit fans of different ranges. From point to point the temperature
//! rises by at least [`MIN_GAP`] and the place never falls: a hotter Mac never gets a slower fan.
//!
//! What a curve reads is the hottest CPU or GPU sensor, smoothed over a few seconds
//! ([`smoothed`]): on Apple Silicon that maximum jumps by several degrees from second to second,
//! and on an M3 Pro it sits around 80-95 °C under everyday load, where Apple keeps the fans at
//! their minimum. The presets are set for that.

#[cfg(test)]
mod tests;

use std::time::Duration;

pub const MIN_POINTS: usize = 2;
pub const MAX_POINTS: usize = 8;
/// The temperatures a point may sit at, °C.
pub const LOWEST: f64 = 20.0;
pub const HIGHEST: f64 = 110.0;
/// How far apart two points' temperatures must be, °C.
pub const MIN_GAP: f64 = 1.0;
/// The time constant of [`smoothed`].
pub const SMOOTHING: Duration = Duration::from_secs(5);

/// A temperature and the place in the fan's range it asks for.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Point {
    pub celsius: f64,
    /// 0 is the fan's minimum, 1 its maximum.
    pub fraction: f64,
}

impl Point {
    pub const fn new(celsius: f64, fraction: f64) -> Point {
        Point { celsius, fraction }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Curve {
    points: Vec<Point>,
}

/// Ready-made curves.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Preset {
    /// At its minimum until 80 °C, a tenth up at 90 °C, its maximum at 105 °C.
    Quiet,
    /// From its minimum at 65 °C to its maximum at 102 °C.
    Balanced,
    /// Already a little up at 50 °C, its maximum at 95 °C.
    Cool,
}

impl Preset {
    pub const ALL: [Preset; 3] = [Preset::Quiet, Preset::Balanced, Preset::Cool];

    pub fn curve(self) -> Curve {
        let points = match self {
            Preset::Quiet => {
                vec![Point::new(80.0, 0.0), Point::new(90.0, 0.1), Point::new(98.0, 0.4), Point::new(105.0, 1.0)]
            }
            Preset::Balanced => {
                vec![Point::new(65.0, 0.0), Point::new(80.0, 0.2), Point::new(92.0, 0.55), Point::new(102.0, 1.0)]
            }
            Preset::Cool => {
                vec![Point::new(50.0, 0.05), Point::new(65.0, 0.3), Point::new(80.0, 0.65), Point::new(95.0, 1.0)]
            }
        };
        Curve { points }
    }

    /// The next preset, wrapping around.
    pub fn next(self) -> Preset {
        let i = Preset::ALL.iter().position(|p| *p == self).unwrap_or(0);
        Preset::ALL[(i + 1) % Preset::ALL.len()]
    }
}

impl Curve {
    /// A curve of these points, `None` when they break the rules: [`MIN_POINTS`] to
    /// [`MAX_POINTS`] of them, temperatures within [`LOWEST`]..=[`HIGHEST`] rising by at least
    /// [`MIN_GAP`], places within 0..=1 that never fall.
    pub fn new(points: Vec<Point>) -> Option<Curve> {
        let count_ok = (MIN_POINTS..=MAX_POINTS).contains(&points.len());
        let each_ok =
            points.iter().all(|p| (LOWEST..=HIGHEST).contains(&p.celsius) && (0.0..=1.0).contains(&p.fraction));
        let order_ok =
            points.windows(2).all(|w| w[1].celsius - w[0].celsius >= MIN_GAP && w[1].fraction >= w[0].fraction);
        (count_ok && each_ok && order_ok).then_some(Curve { points })
    }

    pub fn points(&self) -> &[Point] {
        &self.points
    }

    /// The place in the fan's range at a temperature.
    pub fn fraction_at(&self, celsius: f64) -> f64 {
        let (first, last) = (self.points[0], self.points[self.points.len() - 1]);
        if celsius.is_nan() || celsius <= first.celsius {
            return first.fraction;
        }
        if celsius >= last.celsius {
            return last.fraction;
        }
        let i = self.points.iter().rposition(|p| p.celsius <= celsius).unwrap_or(0);
        let (a, b) = (self.points[i], self.points[i + 1]);
        a.fraction + (b.fraction - a.fraction) * (celsius - a.celsius) / (b.celsius - a.celsius)
    }

    /// Moves point `i` by `celsius` and `fraction`, kept within the rules: between its
    /// neighbours' temperatures (by [`MIN_GAP`]) and places, and within the bounds.
    pub fn nudge(&mut self, i: usize, celsius: f64, fraction: f64) {
        let Some(p) = self.points.get(i).copied() else { return };
        let prev = i.checked_sub(1).map(|j| self.points[j]);
        let next = self.points.get(i + 1).copied();
        let (lo_c, hi_c) =
            (prev.map_or(LOWEST, |q| q.celsius + MIN_GAP), next.map_or(HIGHEST, |q| q.celsius - MIN_GAP));
        let (lo_f, hi_f) = (prev.map_or(0.0, |q| q.fraction), next.map_or(1.0, |q| q.fraction));
        // Rounded first, then kept within the neighbours, so a curve read from a file with values
        // off the grid still keeps the rules. Neighbours closer than the gap leave the
        // temperature where it is.
        let moved = p.celsius + celsius;
        self.points[i] = Point {
            celsius: if lo_c <= hi_c { moved.clamp(lo_c, hi_c) } else { p.celsius },
            fraction: (((p.fraction + fraction) * 100.0).round() / 100.0).clamp(lo_f, hi_f),
        };
    }

    /// Adds a point halfway between point `i` and the next (before it, when `i` is the last).
    /// The new point's index, or `None` at [`MAX_POINTS`] or without room for one.
    pub fn insert_after(&mut self, i: usize) -> Option<usize> {
        if self.points.len() >= MAX_POINTS || i >= self.points.len() {
            return None;
        }
        let (a, b) = if i + 1 < self.points.len() { (i, i + 1) } else { (i.checked_sub(1)?, i) };
        let (pa, pb) = (self.points[a], self.points[b]);
        let celsius = ((pa.celsius + pb.celsius) / 2.0).round();
        if celsius - pa.celsius < MIN_GAP || pb.celsius - celsius < MIN_GAP {
            return None;
        }
        let fraction = ((self.fraction_at(celsius) * 100.0).round() / 100.0).clamp(pa.fraction, pb.fraction);
        self.points.insert(b, Point { celsius, fraction });
        Some(b)
    }

    /// Removes point `i`, unless only [`MIN_POINTS`] are left. Whether it did.
    pub fn remove(&mut self, i: usize) -> bool {
        if self.points.len() <= MIN_POINTS || i >= self.points.len() {
            return false;
        }
        self.points.remove(i);
        true
    }
}

/// A temperature smoothed over time: `previous` moved toward `reading` by how much of
/// [`SMOOTHING`] `elapsed` is (an exponential moving average that does not depend on the
/// sampling interval). Without a reading it keeps the previous value; without a previous one it
/// starts at the reading.
pub fn smoothed(previous: Option<f64>, reading: Option<f64>, elapsed: Duration) -> Option<f64> {
    match (previous, reading) {
        (Some(p), Some(r)) => {
            let weight = 1.0 - (-elapsed.as_secs_f64() / SMOOTHING.as_secs_f64()).exp();
            Some(p + (r - p) * weight)
        }
        (p, r) => r.or(p),
    }
}
