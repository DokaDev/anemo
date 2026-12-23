//! The app's state: the last snapshot, the histories behind the charts, the state of fan
//! control, and what the keys do. Keys that act on a fan come back from [`App::on_key`] as a
//! request for the device thread, or for the daemon where this is a remote control for it
//! ([`remote`]).

pub mod remote;
#[cfg(test)]
mod tests;

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use anemo_core::control::{ControlError, ControlStatus, FanControl, Request};
use anemo_core::curve::{self, Curve, Preset};
use anemo_core::fan::{FanMode, FanReading};
use anemo_core::history::Ring;
use anemo_core::sample::Snapshot;
use anemo_core::sensor::Group;
use anemo_core::smc::SmcError;
use anemo_core::system::Machine;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::layout::{Position, Rect};

use self::remote::Remote;
use crate::config::Curves;
use crate::daemon::remote::wire::Now;
use crate::device::Message;
use crate::format;
use crate::icons::Icons;
use crate::mode::{self, Choice, Mode, Shown};
use crate::settings::Setting;
use crate::slider::{Slider, Slides, shared_range};
use crate::spin::Spin;
use crate::theme::Theme;

/// Why anemo only reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReadOnly {
    /// It was asked to (`--view`).
    View,
    /// This Mac has no fans, so it runs without root.
    NoFans,
    /// No CPU temperature reads (nor a GPU one, on a Mac without CPU sensors), so nothing could guard a held fan.
    NoGuard,
    /// Another anemo has the control lease.
    OtherAnemo,
    /// The control lease cannot be taken (its folder or files; `main` says why).
    NoLease,
    /// A remote control that has no answer from the daemon yet, or for a moment.
    Connecting,
    /// No daemon is installed.
    NoDaemon,
    /// One is, and does not answer.
    DaemonDown,
    /// The daemon is gone, and left a fan held.
    LeftHeld,
    /// Another user installed the daemon.
    NotAllowed,
    /// The daemon and this window do not understand each other.
    OtherProtocol,
    /// The same, and the daemon is the newer one.
    NewerDaemon,
    /// The daemon has as many windows as it takes.
    TooMany,
    /// What is in the daemon's place cannot be trusted.
    Unusable,
}

impl ReadOnly {
    pub fn words(self) -> &'static str {
        match self {
            ReadOnly::View => "read-only: started with --view · start anemo without it to control the fans",
            ReadOnly::NoFans => "read-only: this Mac has no fans to control",
            ReadOnly::NoGuard => "read-only: no CPU temperature reads to guard a held fan with",
            ReadOnly::OtherAnemo => "read-only: another anemo controls the fans · this one can once it ends",
            ReadOnly::NoLease => "read-only: /var/run/anemo cannot be used · quit to see why",
            ReadOnly::Connecting => "read-only: no answer from the anemo daemon yet · tried on",
            ReadOnly::NoDaemon => "read-only: controlling the fans needs the daemon · anemo daemon install",
            ReadOnly::DaemonDown => {
                "read-only: the anemo daemon does not answer · anemo daemon install, or anemo --restore"
            }
            ReadOnly::LeftHeld => "read-only: the daemon is gone, a fan may be held still · anemo --restore",
            ReadOnly::NotAllowed => "read-only: only the user who installed the daemon may control the fans",
            ReadOnly::OtherProtocol => "read-only: the daemon is of an older version · anemo daemon install",
            ReadOnly::NewerDaemon => "read-only: the daemon is newer than this anemo · update anemo",
            ReadOnly::TooMany => "read-only: the daemon has too many windows · this one can once another closes",
            ReadOnly::Unusable => "read-only: the daemon does not answer as it should · anemo daemon status",
        }
    }
}

/// What `m` says.
pub const MOUSE_ON: &str = "mouse on: drag a fan's bar to set its speed · m lets the terminal select text";
pub const MOUSE_OFF: &str = "mouse off: the terminal selects text · m to drag the fans' bars again";

/// What a key for a fan says where the pane does not show which fan is picked.
pub const TOO_SMALL: &str = "too small to set a fan";

/// How far back the histories go.
pub const HISTORY_SPAN: Duration = Duration::from_secs(600);
/// How long `Ftst` must not have gone back before it is said. A read just after the write can still
/// show the value before it, and the next look is a second later: that is no trouble yet.
pub const UNLOCK_SAID_AFTER: Duration = Duration::from_secs(3);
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
    /// The first line of the help that shows, and the last it can be, as the last frame drew it.
    pub help_scroll: u16,
    help_scroll_max: Cell<u16>,
    pub quit: bool,
    /// The state of fan control, or why anemo only reads.
    control: Result<ControlStatus, ReadOnly>,
    /// Since when `Ftst` has not gone back, and whether that is long enough to say so.
    unlock_since: Option<Instant>,
    pub unlock_stays: bool,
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
    /// Why the curves file was not used, kept on screen: edits are not saved this session.
    pub curves_problem: Option<String>,
    /// Why the control lease could not be taken while anemo ran: said as it ends.
    pub no_lease: Option<String>,
    /// Who else runs that may hold a fan, when that is known. Asked while a fan is
    /// held elsewhere.
    pub other_anemo: Option<Other>,
    /// A daemon is installed: what does not go back is tried on by it too, once anemo ends, and
    /// `--restore` is refused while it runs.
    pub daemon: bool,
    /// The daemon as this window knows it over its socket: this is then a remote control for it, or
    /// shows what it says.
    pub remote: Option<Remote>,
    /// The daemon's install is offered, and waits for a `y`; and that was said.
    pub offer: bool,
    pub install: bool,
    /// There is a terminal to ask for the password in.
    pub can_install: bool,
    /// The fans the daemon holds at a speed, when only its file tells ([`Other::Daemon`]).
    pub daemon_fixed: Vec<u8>,
    /// The hottest CPU or GPU sensor smoothed as curves read it, for the curve page.
    smoothed: Option<f64>,
    /// How far each fan's drawing has turned.
    pub spin: Spin,
    /// Where the last frame drew fans that turn, if it did: the screen must be drawn again soon.
    spin_area: Cell<Option<Rect>>,
    /// The one-cell drawings that turn in the last frame: the fan, the shape it showed, and where.
    spinners: RefCell<Vec<(u8, usize, Position)>>,
    /// The last frame showed which fan the fan keys act on. Where it did not they do nothing.
    shows_pick: Cell<bool>,
    /// On the overview, the fans together are picked (the line below the fans), not one fan.
    pub together: bool,
    /// The fans' bars as the last frame drew them, for the mouse.
    sliders: RefCell<Vec<Slider>>,
    /// The mode words (Mac, Fixed, Curve) as the last frame drew them, for the mouse.
    choices: RefCell<Vec<Choice>>,
    /// The bar being dragged, and the speed last asked for from it.
    drag: Option<Drag>,
    /// The mode word pressed, picked if the button lifts on it.
    pressed: Option<Choice>,
    /// anemo takes the mouse: a bar can be dragged. Off, the terminal selects text as usual.
    pub mouse: bool,
    /// Nerd Font icons, or none (the default; `main` turns them on).
    pub icons: Icons,
}

/// A bar held down with the mouse.
#[derive(Clone, Copy, Debug)]
struct Drag {
    slider: Slider,
    last: Option<f64>,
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
            help_scroll: 0,
            help_scroll_max: Cell::new(0),
            quit: false,
            control: Err(ReadOnly::View),
            unlock_since: None,
            unlock_stays: false,
            other_app: false,
            selected: 0,
            notice: None,
            curves: Curves::default(),
            point: 0,
            curves_problem: None,
            no_lease: None,
            other_anemo: None,
            daemon: false,
            remote: None,
            offer: false,
            install: false,
            can_install: false,
            daemon_fixed: Vec::new(),
            smoothed: None,
            spin: Spin::default(),
            spin_area: Cell::new(None),
            spinners: RefCell::default(),
            shows_pick: Cell::new(true),
            together: false,
            sliders: RefCell::new(Vec::new()),
            choices: RefCell::new(Vec::new()),
            drag: None,
            pressed: None,
            mouse: true,
            icons: Icons::NONE,
        }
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
        self.settle();
    }

    pub fn control(&self) -> Option<&ControlStatus> {
        self.control.as_ref().ok()
    }

    /// Why anemo only reads, when it does.
    pub fn read_only(&self) -> Option<ReadOnly> {
        self.control.as_ref().err().copied()
    }

    /// The fan that the one of this index goes along with, when nobody asked for it.
    pub fn along_with(&self, index: u8) -> Option<u8> {
        self.control().and_then(|c| c.with(index))
    }

    /// The Mac runs no fan now, because one is held.
    fn runs_none(&self) -> bool {
        match &self.control {
            Ok(control) => control.unlocked || self.unlock_stays,
            Err(_) => self.snapshot.as_ref().is_some_and(|s| s.unlocked),
        }
    }

    /// Why this fan does not go to the Mac when it is given back, if it does not.
    pub fn stays(&self, index: u8) -> Option<String> {
        if let Some(other) = self.along_with(index) {
            return Some(format!(
                "fan {index} goes with fan {other}: the Mac runs none until fan {other} is given back too"
            ));
        }
        let fan = self.snapshot.as_ref()?.fans.iter().find(|f| f.index == index)?;
        let held = self.control().and_then(|c| c.fans.iter().find(|(_, state)| state.owned()));
        // Who set it is not known then.
        let why = held.map_or_else(|| "Ftst is set".into(), |(other, _)| format!("fan {other} is held"));
        (self.shown(fan) == Shown::Parked)
            .then(|| format!("fan {index} stays at its minimum: the Mac runs no fan while {why}"))
    }

    /// What anemo does with the fan of this index, when it may control fans.
    pub fn fan_control(&self, index: u8) -> Option<FanControl> {
        self.control().and_then(|c| c.fan(index))
    }

    /// Whether anemo owns a fan: it must hand it back. A remote control owns none.
    pub fn owns_any(&self) -> bool {
        self.remote.is_none() && self.control().is_some_and(|c| c.fans.iter().any(|(_, f)| f.owned()))
    }

    /// Whether this fan's mode reads manual although anemo does not own it: another program
    /// holds it, or an anemo that was killed.
    pub fn is_held_elsewhere(&self, index: u8) -> bool {
        if let Some(fan) = self.remote.as_ref().and_then(|remote| remote.fan(index)) {
            return fan.now == Now::Elsewhere;
        }
        let Some(snapshot) = &self.snapshot else { return false };
        snapshot.fans.iter().any(|f| {
            f.index == index
                && f.mode == Some(FanMode::Manual)
                && !self.fan_control(index).is_some_and(FanControl::owned)
        })
    }

    /// The first fan held elsewhere (see [`is_held_elsewhere`](Self::is_held_elsewhere)), but for
    /// those the daemon has: that is as it should be.
    pub fn held_elsewhere(&self) -> Option<u8> {
        let snapshot = self.snapshot.as_ref()?;
        snapshot.fans.iter().map(|f| f.index).find(|i| self.is_held_elsewhere(*i) && !self.is_the_daemons(*i))
    }

    /// Whether the daemon has this fan, as far as is known.
    pub fn is_the_daemons(&self, index: u8) -> bool {
        self.daemons().is_some_and(|d| d.follows.contains(&index) || d.stuck.contains(&index))
            && !self.fan_control(index).is_some_and(FanControl::owned)
    }

    /// What the daemon said last, when it is the one that has the fans.
    pub fn daemons(&self) -> Option<&Daemons> {
        match &self.other_anemo {
            Some(Other::Daemon(daemons)) => Some(daemons),
            _ => None,
        }
    }

    /// What of the fans is not this anemo's doing: the modes of those it does not own, and whether
    /// they are unlocked. `None` when none is held or unlocked by another.
    pub fn others_doing(&self) -> Option<(Vec<(u8, bool)>, bool)> {
        let snapshot = self.snapshot.as_ref()?;
        let manual: Vec<_> = snapshot.fans.iter().map(|f| (f.index, self.is_held_elsewhere(f.index))).collect();
        let unlocked = snapshot.unlocked && self.control.is_err();
        (unlocked || manual.iter().any(|(_, held)| *held)).then_some((manual, unlocked))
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
            Message::Refused(why) => self.notice = Some(why),
            Message::NoLease(why) => {
                self.no_lease = Some(why);
                self.on_message(Message::ReadOnly(ReadOnly::NoLease));
            }
            Message::ReadOnly(why) => {
                // A notice from before may give the old reason.
                if self.read_only() != Some(why) {
                    self.notice = None;
                }
                self.control = Err(why);
            }
            Message::Fans(fans) => {
                if let Some(snapshot) = &mut self.snapshot {
                    snapshot.fans = fans;
                }
            }
        }
    }

    /// Takes a new state of control, with a word for what changed that the fan line cannot
    /// say in full: why a fan was not held, that a fan held at its minimum no longer speeds up
    /// with heat, and why one is held that nobody asked for.
    fn on_control(&mut self, new: ControlStatus) {
        self.no_lease = None;
        if matches!(self.read_only(), Some(ReadOnly::NoGuard | ReadOnly::OtherAnemo | ReadOnly::NoLease)) {
            self.notice = Some("the other anemo ended: this one controls the fans now".into());
        }
        if let Ok(old) = &self.control {
            for &(index, state) in &new.fans {
                let was = old.fan(index);
                if was == Some(state) {
                    continue;
                }
                match state {
                    // The daemon says it with the time (`remote`).
                    FanControl::Failed(TOO_OFTEN) => {}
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
            // It may come long after the other was taken: as it cools, the Mac wants its fans at rest.
            // One whose curve is followed is about to be asked for itself, or was refused before.
            let news = |(fan, _): &&(u8, u8)| old.with(*fan).is_none() && !self.curves.fan(*fan).follow;
            if let Some((fan, other)) = new.along.iter().find(news)
                && self.notice.is_none()
            {
                self.notice = Some(format!(
                    "to hold fan {other} the Mac must now let go of all fans: fan {fan} follows its curve"
                ));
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
        self.smoothed = curve::smoothed(self.smoothed, snapshot.hottest(), elapsed);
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
        self.settle();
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

    /// Sees how long `Ftst` has not gone back.
    pub fn watch_unlock(&mut self, now: Instant) {
        if self.control().is_some_and(|c| c.unlock_not_back) {
            let since = *self.unlock_since.get_or_insert(now);
            self.unlock_stays = now.saturating_duration_since(since) >= UNLOCK_SAID_AFTER;
        } else {
            (self.unlock_since, self.unlock_stays) = (None, false);
        }
    }

    /// Turns the fans' drawings by the time since the last frame.
    pub fn advance_spin(&mut self, now: Instant) {
        if let Some(snapshot) = &self.snapshot {
            self.spin.advance(now, &snapshot.fans);
        }
    }

    /// Whether the last frame showed a fan that turns.
    pub fn spin_drawn(&self) -> bool {
        self.spin_area.get().is_some() || !self.spinners.borrow().is_empty()
    }

    /// Whether the fans turned so far since the last frame that another shows it. A one-cell drawing
    /// has few shapes: most frames would be the same again.
    pub fn spins_anew(&self) -> bool {
        let turned = |(fan, shape, _): &(u8, usize, Position)| self.spin.shape(*fan) != *shape;
        self.spin_area.get().is_some() || self.spinners.borrow().iter().any(turned)
    }

    /// Called as a frame begins: it shows nothing that turns yet, and no pick.
    pub fn begin_frame(&self) {
        self.spin_area.set(None);
        self.spinners.borrow_mut().clear();
        self.shows_pick.set(false);
        self.set_sliders(Vec::new());
        self.set_choices(Vec::new());
    }

    /// Called as a one-cell drawing of a fan is drawn at `at`.
    pub fn set_spinner(&self, index: u8, at: Position) {
        if self.spin.turning(index) {
            self.spinners.borrow_mut().push((index, self.spin.shape(index), at));
        }
    }

    /// The one-cell drawings that turn in the last frame, and where.
    #[cfg(test)]
    pub fn spinners(&self) -> Vec<(u8, Position)> {
        self.spinners.borrow().iter().map(|(fan, _, at)| (*fan, *at)).collect()
    }

    /// Called as something is drawn over the whole of `area`: what turns wholly under it needs no
    /// frames; any part in view does.
    pub fn cover(&self, area: Rect) {
        if self.spin_area.get().is_some_and(|fans| fans.intersection(area) == fans) {
            self.spin_area.set(None);
        }
        self.spinners.borrow_mut().retain(|(_, _, at)| !area.contains(*at));
    }

    /// Called as a frame draws which fan the fan keys act on.
    pub fn set_shows_pick(&self) {
        self.shows_pick.set(true);
    }

    /// Called as a frame draws: where it drew fans that turn, or none.
    pub fn set_spin_area(&self, area: Option<Rect>) {
        self.spin_area.set(area);
    }

    /// Called by the fans panel as it draws: where its bars are.
    pub fn set_sliders(&self, sliders: Vec<Slider>) {
        *self.sliders.borrow_mut() = sliders;
    }

    /// The bars as the last frame drew them.
    #[cfg(test)]
    pub fn sliders(&self) -> Vec<Slider> {
        self.sliders.borrow().clone()
    }

    /// Called by the fans panel as it draws: where its mode words are.
    pub fn set_choices(&self, choices: Vec<Choice>) {
        *self.choices.borrow_mut() = choices;
    }

    /// The mode words as the last frame drew them.
    #[cfg(test)]
    pub fn choices(&self) -> Vec<Choice> {
        self.choices.borrow().clone()
    }

    /// How a fan runs: Mac, Fixed or Curve (or on its way), held elsewhere, not back, or nobody's.
    pub fn shown(&self, fan: &FanReading) -> Shown {
        if let Some(shown) = self.shown_by_daemon(fan) {
            return shown;
        }
        if self.is_the_daemons(fan.index) {
            let mode = if self.daemon_fixed.contains(&fan.index) { Mode::Fixed } else { Mode::Curve };
            let stuck = self.daemons().is_some_and(|d| d.stuck.contains(&fan.index));
            return match fan.mode {
                _ if stuck => Shown::NotBack,
                Some(FanMode::Manual) => Shown::In(mode, fan.target),
                _ => Shown::Going(mode),
            };
        }
        let follows = self.curves.fan(fan.index).follow || self.along_with(fan.index).is_some();
        mode::shown(self.fan_control(fan.index), fan.mode, follows, self.runs_none())
    }

    /// How the fans run together, when they all run one way.
    pub fn shown_together(&self) -> Option<Shown> {
        let fans = &self.snapshot.as_ref()?.fans;
        mode::together(&fans.iter().map(|f| self.shown(f)).collect::<Vec<_>>())
    }

    /// Picks how a fan (or the fans together) runs: Mac hands it back, Fixed holds it where it
    /// is (anemo's target, else its speed in hundreds), Curve has it follow its curve, and
    /// follow it as anemo starts too. Refused, with a word, while anemo only reads.
    pub fn choose(&mut self, slides: Slides, mode: Mode) -> Option<Request> {
        let fans: Vec<u8> = self.snapshot.iter().flat_map(|s| s.fans.iter().map(|f| f.index)).collect();
        let request = match (slides, mode) {
            (Slides::Fan { index, .. }, Mode::Mac) => Request::Release { fan: index },
            (Slides::Fan { index, .. }, Mode::Fixed) => Request::Step { fan: index, by: 0.0 },
            (Slides::Fan { index, .. }, Mode::Curve) => {
                Request::Follow { fan: index, curve: self.curves.fan(index).curve }
            }
            (Slides::All, Mode::Mac) => Request::ReleaseAll,
            (Slides::All, Mode::Fixed) => Request::FixAll,
            (Slides::All, Mode::Curve) => {
                Request::FollowAll { curves: fans.iter().map(|&f| (f, self.curves.fan(f).curve)).collect() }
            }
        };
        // Already on its curve, and not only along with another: there is nothing to ask for.
        let (now, along) = match slides {
            Slides::Fan { position, index } => {
                let fan = self.snapshot.as_ref().and_then(|s| s.fans.get(position));
                (fan.map(|f| self.shown(f)), self.along_with(index).is_some())
            }
            Slides::All => (self.shown_together(), self.control().is_some_and(|c| !c.along.is_empty())),
        };
        // Unless it was just asked to be something else.
        let wished = self.wished_mode(slides).is_some_and(|wished| wished != Mode::Curve);
        if mode == Mode::Curve && matches!(now, Some(Shown::In(Mode::Curve, _))) && !along && !wished {
            return None;
        }
        let request = self.manual(request)?;
        if mode == Mode::Curve {
            let followed = match slides {
                Slides::Fan { index, .. } => vec![index],
                Slides::All => fans,
            };
            for fan in followed {
                self.curves.fan_mut(fan).follow = true;
            }
        }
        Some(request)
    }

    /// The range the fans share, when they can be moved together.
    pub fn shared_range(&self) -> Option<(f64, f64)> {
        shared_range(&self.snapshot.as_ref()?.fans)
    }

    /// The speed every fan is held at by anemo, when they are all held (not following curves)
    /// at one, and each reads manual, as a fan's own line says `held`.
    pub fn held_together(&self) -> Option<f64> {
        let fans = &self.snapshot.as_ref()?.fans;
        let targets: Option<Vec<f64>> = fans
            .iter()
            .map(|f| match self.fan_control(f.index) {
                Some(FanControl::Held { target }) if f.mode == Some(FanMode::Manual) => Some(target),
                _ => None,
            })
            .collect();
        let targets = targets?;
        let first = *targets.first()?;
        targets.iter().all(|t| (t - first).abs() < 1.0).then_some(first)
    }

    /// Why anemo only reads, as a notice.
    fn read_only_words(&self, why: ReadOnly) -> String {
        format!("{}{}", self.icons.read_only(), why.words())
    }

    /// Where a bar's handle goes: the speed being dragged to, else the one anemo holds.
    pub fn thumb(&self, slides: Slides) -> Option<f64> {
        if let Some(Drag { slider, last: Some(rpm) }) = self.drag
            && slider.slides == slides
        {
            return Some(rpm);
        }
        if let Some(rpm) = self.wished_speed(slides) {
            return Some(rpm);
        }
        match slides {
            Slides::Fan { index, .. } => self.fan_control(index).and_then(FanControl::target),
            Slides::All => self.held_together(),
        }
    }

    /// The mouse. The wheel scrolls as the arrow keys do (the terminal turned it into arrows
    /// before anemo took the mouse), but not on the curve page, where arrows move a point. On
    /// the overview a press on a fan's lines picks it; dragging along its bar then holds it at
    /// the speed under the pointer until the button lifts. A press alone asks for nothing, so a
    /// click that only brings the window or pane forward cannot set a fan. The line below the
    /// fans moves them all together.
    pub fn on_mouse(&mut self, event: MouseEvent) -> Option<Request> {
        if !self.mouse {
            self.drag = None;
            self.pressed = None;
            return None;
        }
        let arrow = match event.kind {
            MouseEventKind::ScrollUp => Some(KeyCode::Up),
            MouseEventKind::ScrollDown => Some(KeyCode::Down),
            _ => None,
        };
        if let Some(code) = arrow {
            if self.page == Page::Curve && !self.help {
                return None;
            }
            return self.on_key(KeyEvent::new(code, KeyModifiers::NONE));
        }
        if self.help || self.page != Page::Overview {
            self.drag = None;
            self.pressed = None;
            return None;
        }
        match event.kind {
            MouseEventKind::Down(MouseButton::Left) => {
                (self.notice, self.offer) = (None, false);
                self.drag = None;
                // A mode word is a button: pressed and let go on it, it picks that mode (a press
                // alone, as a click that only brings the window forward, picks nothing).
                let choice = self.choices.borrow().iter().find(|c| c.under(event.column, event.row)).copied();
                if let Some(choice) = choice {
                    self.pick(choice.slides);
                    self.pressed = Some(choice);
                    return None;
                }
                let slider = self.sliders.borrow().iter().find(|s| s.on_lines(event.column, event.row)).copied()?;
                self.pick(slider.slides);
                if !slider.on_bar(event.column, event.row) {
                    return None;
                }
                if let Some(why) = self.read_only() {
                    self.refuse(why);
                    return None;
                }
                self.drag = Some(Drag { slider, last: None });
                None
            }
            MouseEventKind::Drag(MouseButton::Left) => self.slide(event.column),
            MouseEventKind::Up(_) => {
                self.drag = None;
                let pressed = self.pressed.take()?;
                // Still there, and not only where it was: the pane may have been resized meanwhile.
                let there = self.choices.borrow().contains(&pressed);
                (there && pressed.under(event.column, event.row)).then_some(())?;
                self.choose(pressed.slides, pressed.mode)
            }
            _ => None,
        }
    }

    /// Makes a fan (or the fans together) the one the keys act on.
    fn pick(&mut self, slides: Slides) {
        match slides {
            Slides::Fan { position, .. } => {
                self.selected = position;
                self.together = false;
            }
            Slides::All => self.together = true,
        }
    }

    /// The dragged bar at this column: a request when the speed there is new.
    fn slide(&mut self, column: u16) -> Option<Request> {
        // The bar is not where it was, or gone: the pane was resized under the button.
        self.drag.take_if(|drag| !self.sliders.borrow().contains(&drag.slider));
        let drag = self.drag.as_mut()?;
        let rpm = drag.slider.rpm_at(column);
        if drag.last == Some(rpm) {
            return None;
        }
        drag.last = Some(rpm);
        let request = match drag.slider.slides {
            Slides::Fan { index, .. } => Request::Hold { fan: index, rpm },
            Slides::All => Request::HoldAll { rpm },
        };
        self.manual(request)
    }

    /// Called by the sensor list as it draws: the last line it can start at.
    pub fn set_scroll_max(&self, max: u16) {
        self.scroll_max.set(max);
    }

    /// Called by the help as it draws: the last line it can start at.
    pub fn set_help_scroll_max(&self, max: u16) {
        self.help_scroll_max.set(max);
    }

    /// Acts on a key; a key that acts on a fan comes back as a request for the device thread.
    pub fn on_key(&mut self, key: KeyEvent) -> Option<Request> {
        self.notice = None;
        // A key ends a drag: the handle no longer stands for what the fans are asked.
        self.drag = None;
        self.pressed = None;
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        if ctrl && key.code == KeyCode::Char('c') {
            self.quit = true;
            return None;
        }
        if std::mem::take(&mut self.offer) {
            // Any other key is a no, and does nothing else: it was not meant for the fans.
            self.install = key.code == KeyCode::Char('y');
            return None;
        }
        if self.help {
            match key.code {
                KeyCode::Char('q') => self.quit = true,
                KeyCode::Esc | KeyCode::Char('?') => self.help = false,
                KeyCode::Char('j') | KeyCode::Down => {
                    self.help_scroll = (self.help_scroll + 1).min(self.help_scroll_max.get());
                }
                KeyCode::Char('k') | KeyCode::Up => {
                    self.help_scroll = self.help_scroll.min(self.help_scroll_max.get()).saturating_sub(1);
                }
                _ => {}
            }
            return None;
        }
        match key.code {
            KeyCode::Char('q') | KeyCode::Esc => self.quit = true,
            KeyCode::Char('?') => (self.help, self.help_scroll) = (true, 0),
            KeyCode::Char('w') => self.window = (self.window + 1) % WINDOWS.len(),
            KeyCode::Tab => self.page = self.page.step(1),
            KeyCode::BackTab => self.page = self.page.step(-1),
            KeyCode::Char('1') => self.page = Page::Overview,
            KeyCode::Char('2') => self.page = Page::Sensors,
            KeyCode::Char('3') => self.page = Page::Curve,
            KeyCode::Char('m') => {
                self.mouse = !self.mouse;
                self.drag = None;
                let words = if self.mouse { MOUSE_ON } else { MOUSE_OFF };
                self.notice = Some(format!("{}{words}", self.icons.mouse()));
            }
            _ if self.page == Page::Sensors => self.scroll_sensors(key.code, ctrl),
            KeyCode::Char('c') if self.page == Page::Overview => self.page = Page::Curve,
            // A key for a fan that is not to be seen could set any of them.
            _ if !self.shows_pick.get() => self.notice = Some(TOO_SMALL.into()),
            _ if self.page == Page::Curve => return self.curve_key(key.code),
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
        // What the daemon has cannot be edited here while it does not hear of it.
        let changes = match code {
            KeyCode::Up | KeyCode::Down | KeyCode::Enter => true,
            KeyCode::Char(c) => "HLkjKJndpfa".contains(c),
            _ => false,
        };
        let view = self.read_only() == Some(ReadOnly::View);
        let daemons = self.daemons_curves() || self.remote.is_some() && self.daemon && !view;
        if let Some(why) = self.read_only().filter(|_| daemons && changes) {
            self.refuse(why);
            return None;
        }
        let sets = matches!(code, KeyCode::Enter | KeyCode::Char('f' | 'a'));
        if changes
            && !sets
            && self.read_only().is_none()
            && let Some(why) = self.no_edit(fan)
        {
            self.notice = Some(why);
            return None;
        }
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
                    self.refuse(why);
                    return None;
                }
                self.curves.fan_mut(fan).follow = true;
                return Some(Request::Follow { fan, curve: self.curves.fan(fan).curve });
            }
            KeyCode::Char('a') => {
                self.curves.fan_mut(fan).follow = false;
                if self.read_only().is_some() {
                    return None;
                }
                self.notice = self.stays(fan);
                return Some(Request::Release { fan });
            }
            _ => return None,
        }
        if !edited || self.curves.fan(fan).curve == before {
            return None;
        }
        let own = !self.daemons_curves();
        if let Some(remote) = self.remote.as_mut().filter(|_| own) {
            remote.drew = true;
        }
        // A fan that follows this curve, or is being taken to, follows the edit. For another it is
        // what it goes by once it goes along.
        let following = matches!(self.fan_control(fan), Some(FanControl::Following { .. }))
            || (self.curves.fan(fan).follow && matches!(self.fan_control(fan), Some(FanControl::Taking { .. })));
        let curve = self.curves.fan(fan).curve;
        if following && self.along_with(fan).is_none() {
            Some(Request::Follow { fan, curve })
        } else {
            self.fan_control(fan).map(|_| Request::Curve { fan, curve })
        }
    }

    fn nudge(&mut self, fan: u8, celsius: f64, fraction: f64) {
        self.curves.fan_mut(fan).curve.nudge(self.point, celsius, fraction);
    }

    /// The overview's keys: they pick a fan, or below the last the fans together, and ask for a
    /// speed for it.
    fn fan_key(&mut self, code: KeyCode) -> Option<Request> {
        let count = self.snapshot.as_ref().map_or(0, |s| s.fans.len());
        match code {
            KeyCode::Char('j') | KeyCode::Down if !self.together => {
                if self.selected + 1 < count {
                    self.selected += 1;
                } else if self.shared_range().is_some() {
                    self.together = true;
                }
            }
            KeyCode::Char('k') | KeyCode::Up if self.together => self.together = false,
            KeyCode::Char('k') | KeyCode::Up => self.selected = self.selected.saturating_sub(1),
            KeyCode::Char('j') | KeyCode::Down => {}
            // Space goes round Mac, Fixed and Curve. A fan that nobody asked for is where Mac puts it.
            KeyCode::Char(' ') => {
                let (slides, now) = if self.together {
                    (Slides::All, self.shown_together().and_then(Shown::mode))
                } else {
                    let fan = self.selected_fan()?;
                    let shown = self.shown(fan);
                    let nobodys = shown == Shown::Parked || self.along_with(fan.index).is_some();
                    let now = if nobodys { Some(Mode::Mac) } else { shown.mode() };
                    (Slides::Fan { position: self.selected, index: fan.index }, now)
                };
                // Pressed again before the daemon answered: on from what was asked.
                let now = self.wished_mode(slides).or(now);
                let next = now.map_or(Mode::Mac, Mode::next);
                return self.choose(slides, next);
            }
            _ => return self.fan_request(code).and_then(|request| self.manual(request)),
        }
        None
    }

    /// A speed asked for by hand, by key or mouse: refused while anemo only reads, and a fan set
    /// by hand no longer follows its curve as anemo starts either.
    fn manual(&mut self, request: Request) -> Option<Request> {
        if let Some(why) = self.read_only() {
            self.refuse(why);
            return None;
        }
        // The daemon may be told to leave a fan that another has now, and it waits for.
        let set = |fan| {
            let its = self.remote.as_ref().and_then(|remote| remote.fan(fan));
            its.is_some_and(|its| its.setting != Some(Setting::Mac))
        };
        match request {
            Request::Release { fan } if self.is_held_elsewhere(fan) && !set(fan) => {
                self.notice = Some(elsewhere_words(fan, self.other_anemo.as_ref(), self.read_only().is_none()));
                return None;
            }
            Request::Release { fan } => self.notice = self.stays(fan),
            Request::ReleaseAll | Request::HoldAll { .. } | Request::StepAll { .. } | Request::FixAll => {
                self.notice = self
                    .held_elsewhere()
                    .map(|fan| elsewhere_words(fan, self.other_anemo.as_ref(), self.read_only().is_none()));
            }
            _ => {}
        }
        let every_fan = || -> Vec<u8> {
            let mut fans: Vec<u8> = self.curves.fans.keys().copied().collect();
            fans.extend(self.snapshot.iter().flat_map(|s| s.fans.iter().map(|f| f.index)));
            fans
        };
        let manual: Vec<u8> = match &request {
            Request::Hold { fan, .. } | Request::Step { fan, .. } | Request::Release { fan } => vec![*fan],
            Request::ReleaseAll | Request::HoldAll { .. } | Request::StepAll { .. } | Request::FixAll => every_fan(),
            Request::Follow { .. } | Request::FollowAll { .. } | Request::Curve { .. } => Vec::new(),
        };
        for fan in manual {
            if self.curves.fan(fan).follow {
                self.curves.fan_mut(fan).follow = false;
            }
        }
        Some(request)
    }

    fn fan_request(&self, code: KeyCode) -> Option<Request> {
        if code == KeyCode::Char('A') {
            return Some(Request::ReleaseAll);
        }
        if self.together
            && let Some((_, high)) = self.shared_range()
        {
            let by = match code {
                KeyCode::Char('+') | KeyCode::Char('=') => 100.0,
                KeyCode::Char('-') | KeyCode::Char('_') => -100.0,
                KeyCode::PageUp => 500.0,
                KeyCode::PageDown => -500.0,
                KeyCode::Char('x') => return Some(Request::HoldAll { rpm: high }),
                KeyCode::Char('a') => return Some(Request::ReleaseAll),
                _ => return None,
            };
            // The device thread steps from the speed it holds them at, so quick presses all count.
            return Some(Request::StepAll { by });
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

/// The SMC refused, and the daemon does not say with what: this is no answer that it gives.
pub const UNSAID: ControlError = ControlError::Refused(SmcError::Result(0));
/// Not a refusal of the SMC's, nor one it could give: the daemon has the fan wait, since fans were
/// taken too often. Only the daemon knows of this, so the controller has no word for it.
pub const TOO_OFTEN: ControlError = ControlError::Refused(SmcError::Kern(0));

/// Why anemo could not hold a fan, in words.
pub fn control_error(e: ControlError) -> String {
    match e {
        ControlError::NotPermitted => "it needs root".into(),
        ControlError::Busy => "another program holds it".into(),
        ControlError::Timeout => "the firmware kept it".into(),
        ControlError::TakenBack => "the system kept taking it back".into(),
        ControlError::Blind => "no CPU temperature reads".into(),
        UNSAID => "the SMC refused".into(),
        TOO_OFTEN => "fans were taken too often, it waits".into(),
        ControlError::Refused(e) => format!("the SMC refused ({e})"),
    }
}

/// What the daemon says of the fans it has.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Daemons {
    /// Those that follow their curves, or are being taken to.
    pub follows: Vec<u8>,
    /// Those that did not go back.
    pub stuck: Vec<u8>,
    /// It has them all at their maximum, for the Mac is too hot.
    pub hot: bool,
}

impl Daemons {
    /// It has no fan.
    pub fn none(&self) -> bool {
        self.follows.is_empty() && self.stuck.is_empty()
    }
}

/// Who else runs that may hold a fan.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Other {
    /// The daemon, which has fans, or idles.
    Daemon(Daemons),
    /// Another anemo with a screen.
    Anemo,
    Nobody,
}

/// What to say about a fan that reads manual though this anemo does not hold it. Who does cannot
/// be read; who else runs can (`other`), and only when nobody does is handing the fan back advice.
/// While this one controls the fans (`in_control`) it has the lock, so another that runs only
/// waits for it, unless it is 0.2.0, which knows no lock.
pub fn elsewhere_words(fan: u8, other: Option<&Other>, in_control: bool) -> String {
    let who = match other {
        Some(Other::Daemon(_)) => " · by another app: the anemo daemon leaves it",
        Some(Other::Anemo) if in_control => " · by another app, or anemo 0.2.0 if it runs",
        Some(Other::Anemo) => " · another anemo runs and may hold it",
        Some(Other::Nobody) => " · killed anemo? anemo --restore",
        None => ": by another app or anemo",
    };
    format!("fan {fan} held elsewhere{who}")
}

/// The preset a curve is, when it is one.
pub fn preset_of(curve: &Curve) -> Option<Preset> {
    Preset::ALL.into_iter().find(|p| p.curve() == *curve)
}
