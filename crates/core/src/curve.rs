//! Fan curves: how fast a fan should turn at a temperature.
//!
//! A curve is a few points, each a temperature and a place in the fan's range (0 its minimum, 1
//! its maximum), joined by straight lines and flat beyond the ends. A place in the range rather
//! than rpm lets one curve fit fans of different ranges. From point to point the temperature
//! rises by at least [`MIN_GAP`] and the place never falls: a hotter Mac never gets a slower fan.

#[cfg(test)]
mod tests;

pub const MIN_POINTS: usize = 2;
pub const MAX_POINTS: usize = 8;
/// The temperatures a point may sit at, °C.
pub const LOWEST: f64 = 20.0;
pub const HIGHEST: f64 = 110.0;
/// How far apart two points' temperatures must be, °C.
pub const MIN_GAP: f64 = 1.0;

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
    /// The fan stays at its minimum until 55 °C and reaches its maximum at 95 °C.
    Quiet,
    /// From 45 °C to its maximum at 90 °C.
    Balanced,
    /// Already a tenth up at 40 °C, its maximum at 85 °C.
    Cool,
}

impl Preset {
    pub const ALL: [Preset; 3] = [Preset::Quiet, Preset::Balanced, Preset::Cool];

    pub fn curve(self) -> Curve {
        let points = match self {
            Preset::Quiet => {
                vec![Point::new(55.0, 0.0), Point::new(75.0, 0.15), Point::new(88.0, 0.5), Point::new(95.0, 1.0)]
            }
            Preset::Balanced => {
                vec![Point::new(45.0, 0.0), Point::new(60.0, 0.25), Point::new(75.0, 0.6), Point::new(90.0, 1.0)]
            }
            Preset::Cool => {
                vec![Point::new(40.0, 0.1), Point::new(55.0, 0.4), Point::new(70.0, 0.75), Point::new(85.0, 1.0)]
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
        self.points[i] = Point {
            celsius: (p.celsius + celsius).clamp(lo_c, hi_c),
            fraction: ((p.fraction + fraction).clamp(lo_f, hi_f) * 100.0).round() / 100.0,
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
        if pb.celsius - pa.celsius < 2.0 * MIN_GAP {
            return None;
        }
        let celsius = ((pa.celsius + pb.celsius) / 2.0).round();
        let point = Point { celsius, fraction: ((self.fraction_at(celsius)) * 100.0).round() / 100.0 };
        self.points.insert(b, point);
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
