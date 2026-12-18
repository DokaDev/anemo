//! The app's state: the last snapshot, the histories behind the charts, the state of fan
//! control, and what the keys do. Keys that act on a fan come back from [`App::on_key`] as a
//! request for the device thread.

#[cfg(test)]
mod tests;

use std::cell::Cell;
use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use anemo_core::control::{ControlError, ControlStatus, FanControl, Request};
use anemo_core::curve::{self, Curve, Preset};
use anemo_core::fan::{FanMode, FanReading};
use anemo_core::history::Ring;
use anemo_core::sample::Snapshot;
use anemo_core::sensor::Group;
use anemo_core::system::Machine;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::layout::Rect;

use crate::config::Curves;
use crate::device::Message;
use crate::format;
use crate::spin::Spin;
use crate::theme::Theme;

/// Why anemo only reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReadOnly {
    /// It runs without root.
    NotRoot,
    /// No CPU or GPU temperature reads, so nothing could guard a held fan.
    NoGuard,
}

impl ReadOnly {
    pub fn words(self) -> &'static str {
        match self {
            ReadOnly::NotRoot => "read-only: start anemo with sudo to control the fans",
            ReadOnly::NoGuard => "read-only: no CPU or GPU temperature reads to guard a held fan with",
        }
    }
}

/// How far back the histories go.
pub const HISTORY_SPAN: Duration = Duration::from_secs(600);
/// The time windows the charts show, cycled with `w`.
pub const WINDOWS: [Duration; 3] = [Duration::from_secs(60), Duration::from_secs(300), Duration::from_secs(600)];

/// Whether the temperature chart draws a group: all but Other, whose keys mix unrelated parts.
pub fn charted(group: Group) -> bool {
    group != Group::Other
}

/// The pages, switched with Tab and Shift-Tab, or by number.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Page {
    /// Fans and the charts.
    Overview,
    /// Every sensor.
    Sensors,
    /// The selected fan's curve, to edit and follow.
    Curve,
}

impl Page {
    pub const ALL: [Page; 3] = [Page::Overview, Page::Sensors, Page::Curve];

    /// The page `by` places after this one, wrapping around.
    fn step(self, by: isize) -> Page {
        let i = Page::ALL.iter().position(|p| *p == self).unwrap_or(0) as isize;
        Page::ALL[(i + by).rem_euclid(Page::ALL.len() as isize) as usize]
    }
}

pub struct App {
    pub machine: Machine,
    pub interval: Duration,
    pub theme: Theme,
    snapshot: Option<Snapshot>,
    /// The hottest live sensor of each charted group, per sample.
    groups: BTreeMap<Group, Ring>,
    /// Each fan's actual speed, per sample.
    fans: Vec<Ring>,
    cap: usize,
    window: usize,
    pub page: Page,
    /// The first line of the sensor list on screen.
    pub scroll: u16,
    /// The last line the sensor list can scroll to, as the last frame drew it.
    scroll_max: Cell<u16>,
    pub help: bool,
    pub quit: bool,
    /// The state of fan control, or why anemo only reads.
    control: Result<ControlStatus, ReadOnly>,
    /// Another fan app runs, and may fight anemo over the fans.
    pub other_app: bool,
    /// The fan the fan keys act on, by its place among the snapshot's fans.
    pub selected: usize,
    /// A word for the last key, shown in the status line until the next key.
    pub notice: Option<String>,
    /// Each fan's curve, and whether anemo follows it as it starts.
    pub curves: Curves,
    /// The point the curve keys move, on the curve page.
    pub point: usize,
    /// The curves changed since they were last saved.
    curves_changed: bool,
    /// Why the curves file was not used, kept on screen: edits are not saved this session.
    pub curves_problem: Option<String>,
    /// The hottest CPU or GPU sensor smoothed as curves read it, for the curve page.
    smoothed: Option<f64>,
    /// How far each fan's drawing has turned.
    pub spin: Spin,
    /// Where the last frame drew fans that turn, if it did: the screen must be drawn again soon.
    spin_area: Cell<Option<Rect>>,
}

impl App {
    pub fn new(machine: Machine, interval: Duration, theme: Theme) -> App {
        let cap = (HISTORY_SPAN.as_secs_f64() / interval.as_secs_f64()).ceil().max(1.0) as usize;
        App {
            machine,
            interval,
            theme,
            snapshot: None,
            groups: BTreeMap::new(),
            fans: Vec::new(),
            cap,
            window: 1,
            page: Page::Overview,
            scroll: 0,
            scroll_max: Cell::new(0),
            help: false,
            quit: false,
            control: Err(ReadOnly::NotRoot),
            other_app: false,
            selected: 0,
            notice: None,
            curves: Curves::default(),
            point: 0,
            curves_changed: false,
            curves_problem: None,
            smoothed: None,
            spin: Spin::default(),
            spin_area: Cell::new(None),
        }
    }

    /// Whether the curves changed since the last call: the caller saves them.
    pub fn take_curves_changed(&mut self) -> bool {
        std::mem::take(&mut self.curves_changed)
    }

    /// The fan the fan keys and the curve page act on.
    pub fn selected_fan(&self) -> Option<&FanReading> {
        self.snapshot.as_ref()?.fans.get(self.selected)
    }

    /// What the selected fan's curve asks for now: the hottest CPU or GPU sensor smoothed as the
    /// controller smooths it, the place in the range there, and the rpm for that place.
    pub fn curve_now(&self) -> Option<(f64, f64, f64)> {
        let fan = self.selected_fan()?;
        let hottest = self.smoothed?;
        let fraction = self.curves.fan(fan.index).curve.fraction_at(hottest);
        let (min, max) = (fan.min?, fan.max?);
        Some((hottest, fraction, (min + fraction * (max - min)).round()))
    }

    /// The first state of control, or why anemo only reads, and whether another fan app runs.
    pub fn set_control(&mut self, control: Result<ControlStatus, ReadOnly>, other_app: bool) {
        self.control = control;
        self.other_app = other_app;
    }

    pub fn control(&self) -> Option<&ControlStatus> {
        self.control.as_ref().ok()
    }

    /// Why anemo only reads, when it does.
    pub fn read_only(&self) -> Option<ReadOnly> {
        self.control.as_ref().err().copied()
    }

    /// What anemo does with the fan of this index, when it may control fans.
    pub fn fan_control(&self, index: u8) -> Option<FanControl> {
        self.control().and_then(|c| c.fan(index))
    }

    /// Whether anemo owns a fan: it must hand it back.
    pub fn owns_any(&self) -> bool {
        self.control().is_some_and(|c| c.fans.iter().any(|(_, f)| f.owned()))
    }

    /// Whether this fan's mode reads manual although anemo does not own it: another program
    /// holds it, or an anemo that was killed.
    pub fn is_held_elsewhere(&self, index: u8) -> bool {
        let Some(snapshot) = &self.snapshot else { return false };
        snapshot.fans.iter().any(|f| {
            f.index == index
                && f.mode == Some(FanMode::Manual)
                && !self.fan_control(index).is_some_and(FanControl::owned)
        })
    }

    /// The first fan held elsewhere (see [`is_held_elsewhere`](Self::is_held_elsewhere)).
    pub fn held_elsewhere(&self) -> Option<u8> {
        let snapshot = self.snapshot.as_ref()?;
        snapshot.fans.iter().map(|f| f.index).find(|i| self.is_held_elsewhere(*i))
    }

    pub fn on_message(&mut self, message: Message) {
        match message {
            Message::Sample { snapshot, missed, control } => {
                self.on_snapshot(snapshot, missed);
                if let Some(control) = control {
                    self.on_control(control);
                }
            }
            Message::Control(control) => self.on_control(control),
            Message::Fans(fans) => {
                if let Some(snapshot) = &mut self.snapshot {
                    snapshot.fans = fans;
                }
            }
        }
    }

    /// Takes a new state of control, with a word for what changed that the fan line cannot
    /// say in full: why a fan was not held, and that a fan held at its minimum no longer
    /// speeds up with heat.
    fn on_control(&mut self, new: ControlStatus) {
        if let Ok(old) = &self.control {
            for &(index, state) in &new.fans {
                let was = old.fan(index);
                if was == Some(state) {
                    continue;
                }
                match state {
                    FanControl::Failed(e) => self.notice = Some(format!("fan {index} not held: {}", control_error(e))),
                    FanControl::Held { target } if !was.is_some_and(FanControl::owned) => {
                        let min = self
                            .snapshot
                            .as_ref()
                            .and_then(|s| s.fans.iter().find(|f| f.index == index))
                            .and_then(|f| f.min);
                        if min.is_some_and(|m| target <= m.ceil()) {
                            self.notice = Some(format!(
                                "fan {index} held at its minimum, {} rpm: it no longer speeds up with heat · a gives it back",
                                format::rpm(target)
                            ));
                        }
                    }
                    _ => {}
                }
            }
        }
        self.control = Ok(new);
    }

    pub fn snapshot(&self) -> Option<&Snapshot> {
        self.snapshot.as_ref()
    }

    /// Takes a snapshot, after `missed` samples that never came (the Mac slept, the sampler fell
    /// behind): those stay in the histories as gaps, so the charts keep real time.
    pub fn on_snapshot(&mut self, snapshot: Snapshot, missed: usize) {
        let elapsed = self.interval * u32::try_from(missed + 1).unwrap_or(u32::MAX);
        self.smoothed = curve::smoothed(self.smoothed, hottest_cpu_or_gpu(&snapshot), elapsed);
        let gaps = missed.min(self.cap);
        for group in snapshot.groups().into_iter().filter(|g| charted(*g)) {
            let ring = self.groups.entry(group).or_insert_with(|| Ring::new(self.cap));
            for _ in 0..gaps {
                ring.push(None);
            }
            ring.push(snapshot.summary(group).max);
        }
        for fan in &snapshot.fans {
            let i = usize::from(fan.index);
            while self.fans.len() <= i {
                self.fans.push(Ring::new(self.cap));
            }
            for _ in 0..gaps {
                self.fans[i].push(None);
            }
            self.fans[i].push(fan.actual);
        }
        self.snapshot = Some(snapshot);
    }

    pub fn group_history(&self, group: Group) -> Option<&Ring> {
        self.groups.get(&group)
    }

    pub fn fan_history(&self, index: usize) -> Option<&Ring> {
        self.fans.get(index)
    }

    /// How far back the charts reach.
    pub fn window(&self) -> Duration {
        WINDOWS[self.window]
    }

    /// Turns the fans' drawings by the time since the last frame.
    pub fn advance_spin(&mut self, now: Instant) {
        if let Some(snapshot) = &self.snapshot {
            self.spin.advance(now, &snapshot.fans);
        }
    }

    /// Whether the last frame showed a fan that turns.
    pub fn spin_drawn(&self) -> bool {
        self.spin_area.get().is_some()
    }

    /// Where the last frame drew fans that turn, if it did.
    pub fn spin_area(&self) -> Option<Rect> {
        self.spin_area.get()
    }

    /// Called as a frame draws: where it drew fans that turn, or none.
    pub fn set_spin_area(&self, area: Option<Rect>) {
        self.spin_area.set(area);
    }

    /// Called by the sensor list as it draws: the last line it can start at.
    pub fn set_scroll_max(&self, max: u16) {
        self.scroll_max.set(max);
    }

    /// Acts on a key; a key that acts on a fan comes back as a request for the device thread.
    pub fn on_key(&mut self, key: KeyEvent) -> Option<Request> {
        self.notice = None;
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        if ctrl && key.code == KeyCode::Char('c') {
            self.quit = true;
            return None;
        }
        if self.help {
            match key.code {
                KeyCode::Char('q') => self.quit = true,
                KeyCode::Esc | KeyCode::Char('?') => self.help = false,
                _ => {}
            }
            return None;
        }
        match key.code {
            KeyCode::Char('q') | KeyCode::Esc => self.quit = true,
            KeyCode::Char('?') => self.help = true,
            KeyCode::Char('w') => self.window = (self.window + 1) % WINDOWS.len(),
            KeyCode::Tab => self.page = self.page.step(1),
            KeyCode::BackTab => self.page = self.page.step(-1),
            KeyCode::Char('1') => self.page = Page::Overview,
            KeyCode::Char('2') => self.page = Page::Sensors,
            KeyCode::Char('3') => self.page = Page::Curve,
            _ if self.page == Page::Sensors => self.scroll_sensors(key.code, ctrl),
            _ if self.page == Page::Curve => return self.curve_key(key.code),
            KeyCode::Char('c') => self.page = Page::Curve,
            _ => return self.fan_key(key.code),
        }
        None
    }

    /// The curve page's keys: they pick a fan and a point, move it, add and remove points, try
    /// a preset, and start or stop following. An edit to a curve the fan follows takes effect
    /// at once.
    fn curve_key(&mut self, code: KeyCode) -> Option<Request> {
        let count = self.snapshot.as_ref().map_or(0, |s| s.fans.len());
        let fan = self.selected_fan()?.index;
        let points = self.curves.fan(fan).curve.points().len();
        // The point may belong to the fan picked before.
        self.point = self.point.min(points - 1);
        let before = self.curves.fan(fan).curve;
        let mut edited = true;
        match code {
            KeyCode::Char('[') => {
                self.selected = self.selected.saturating_sub(1);
                self.point = 0;
                return None;
            }
            KeyCode::Char(']') => {
                self.selected = (self.selected + 1).min(count.saturating_sub(1));
                self.point = 0;
                return None;
            }
            KeyCode::Char('h') | KeyCode::Left => {
                self.point = self.point.saturating_sub(1);
                return None;
            }
            KeyCode::Char('l') | KeyCode::Right => {
                self.point = (self.point + 1).min(points - 1);
                return None;
            }
            KeyCode::Char('H') => self.nudge(fan, -1.0, 0.0),
            KeyCode::Char('L') => self.nudge(fan, 1.0, 0.0),
            KeyCode::Char('k') | KeyCode::Up => self.nudge(fan, 0.0, 0.05),
            KeyCode::Char('j') | KeyCode::Down => self.nudge(fan, 0.0, -0.05),
            KeyCode::Char('K') => self.nudge(fan, 0.0, 0.01),
            KeyCode::Char('J') => self.nudge(fan, 0.0, -0.01),
            KeyCode::Char('n') => match self.curves.fan_mut(fan).curve.insert_after(self.point) {
                Some(i) => self.point = i,
                None => {
                    self.notice = Some(format!("no room for another point here (at most {})", curve::MAX_POINTS));
                    edited = false;
                }
            },
            KeyCode::Char('d') => {
                if self.curves.fan_mut(fan).curve.remove(self.point) {
                    self.point = self.point.min(points - 2);
                } else {
                    self.notice = Some(format!("a curve keeps at least {} points", curve::MIN_POINTS));
                    edited = false;
                }
            }
            KeyCode::Char('p') => {
                let next = preset_of(&self.curves.fan(fan).curve).map_or(Preset::Quiet, Preset::next);
                self.curves.fan_mut(fan).curve = next.curve();
                self.point = 0;
            }
            KeyCode::Enter | KeyCode::Char('f') => {
                if let Some(why) = self.read_only() {
                    self.notice = Some(why.words().into());
                    return None;
                }
                self.curves.fan_mut(fan).follow = true;
                self.curves_changed = true;
                return Some(Request::Follow { fan, curve: self.curves.fan(fan).curve });
            }
            KeyCode::Char('a') => {
                self.curves.fan_mut(fan).follow = false;
                self.curves_changed = true;
                if self.read_only().is_some() {
                    return None;
                }
                return Some(Request::Release { fan });
            }
            _ => return None,
        }
        if !edited || self.curves.fan(fan).curve == before {
            return None;
        }
        self.curves_changed = true;
        // A fan that follows this curve, or is being taken to, follows the edit.
        let following = matches!(self.fan_control(fan), Some(FanControl::Following { .. }))
            || (self.curves.fan(fan).follow && matches!(self.fan_control(fan), Some(FanControl::Taking { .. })));
        following.then(|| Request::Follow { fan, curve: self.curves.fan(fan).curve })
    }

    fn nudge(&mut self, fan: u8, celsius: f64, fraction: f64) {
        self.curves.fan_mut(fan).curve.nudge(self.point, celsius, fraction);
    }

    /// The overview's keys: they pick a fan and ask for a speed for it.
    fn fan_key(&mut self, code: KeyCode) -> Option<Request> {
        let count = self.snapshot.as_ref().map_or(0, |s| s.fans.len());
        match code {
            KeyCode::Char('j') | KeyCode::Down => self.selected = (self.selected + 1).min(count.saturating_sub(1)),
            KeyCode::Char('k') | KeyCode::Up => self.selected = self.selected.saturating_sub(1),
            _ => {
                let request = self.fan_request(code)?;
                if let Some(why) = self.read_only() {
                    self.notice = Some(why.words().into());
                    return None;
                }
                match request {
                    Request::Release { fan } if self.is_held_elsewhere(fan) => {
                        self.notice = Some(elsewhere_words(fan));
                        return None;
                    }
                    Request::ReleaseAll => self.notice = self.held_elsewhere().map(elsewhere_words),
                    _ => {}
                }
                // A fan set by hand no longer follows its curve as anemo starts either.
                let manual: Vec<u8> = match &request {
                    Request::Hold { fan, .. } | Request::Step { fan, .. } | Request::Release { fan } => vec![*fan],
                    Request::ReleaseAll => self.curves.fans.keys().copied().collect(),
                    Request::Follow { .. } => Vec::new(),
                };
                for fan in manual {
                    if self.curves.fan(fan).follow {
                        self.curves.fan_mut(fan).follow = false;
                        self.curves_changed = true;
                    }
                }
                return Some(request);
            }
        }
        None
    }

    fn fan_request(&self, code: KeyCode) -> Option<Request> {
        if code == KeyCode::Char('A') {
            return Some(Request::ReleaseAll);
        }
        let fan = self.snapshot.as_ref()?.fans.get(self.selected)?;
        let by = match code {
            KeyCode::Char('+') | KeyCode::Char('=') => 100.0,
            KeyCode::Char('-') | KeyCode::Char('_') => -100.0,
            KeyCode::PageUp => 500.0,
            KeyCode::PageDown => -500.0,
            KeyCode::Char('x') => return Some(Request::Hold { fan: fan.index, rpm: fan.max? }),
            KeyCode::Char('a') => return Some(Request::Release { fan: fan.index }),
            _ => return None,
        };
        // The device thread steps from the target it holds, so quick presses all count.
        Some(Request::Step { fan: fan.index, by })
    }

    /// The sensor page's keys: they move the list, from where it shows (the list may have grown
    /// shorter since the last key).
    fn scroll_sensors(&mut self, code: KeyCode, ctrl: bool) {
        let max = self.scroll_max.get();
        let at = self.scroll.min(max);
        self.scroll = match code {
            KeyCode::Char('j') | KeyCode::Down => at.saturating_add(1).min(max),
            KeyCode::Char('k') | KeyCode::Up => at.saturating_sub(1),
            KeyCode::Char('d') if ctrl => at.saturating_add(10).min(max),
            KeyCode::Char('u') if ctrl => at.saturating_sub(10),
            KeyCode::PageDown => at.saturating_add(10).min(max),
            KeyCode::PageUp => at.saturating_sub(10),
            KeyCode::Char('g') | KeyCode::Home => 0,
            KeyCode::Char('G') | KeyCode::End => max,
            _ => return,
        };
    }
}

/// Why anemo could not hold a fan, in words.
pub fn control_error(e: ControlError) -> String {
    match e {
        ControlError::NotPermitted => "it needs root".into(),
        ControlError::Busy => "another program holds it".into(),
        ControlError::Timeout => "the firmware kept it".into(),
        ControlError::TakenBack => "the system kept taking it back".into(),
        ControlError::Refused(e) => format!("the SMC refused ({e})"),
    }
}

/// What to say about a fan that reads manual though anemo does not hold it.
pub fn elsewhere_words(fan: u8) -> String {
    format!("fan {fan} manual, not anemo's · killed anemo? sudo anemo --restore")
}

/// The preset a curve is, when it is one.
pub fn preset_of(curve: &Curve) -> Option<Preset> {
    Preset::ALL.into_iter().find(|p| p.curve() == *curve)
}

/// The hottest CPU or GPU sensor that reads, parked or not: what curves follow.
pub fn hottest_cpu_or_gpu(snapshot: &Snapshot) -> Option<f64> {
    use anemo_core::sensor::Group;
    snapshot
        .sensors
        .iter()
        .filter(|s| matches!(s.group, Group::CpuPerformance | Group::CpuEfficiency | Group::Gpu))
        .filter_map(|s| s.celsius)
        .reduce(f64::max)
}
