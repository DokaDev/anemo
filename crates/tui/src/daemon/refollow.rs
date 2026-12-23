//! When the daemon asks for a fan to follow its curve or to be held at its speed, at first and again.
//!
//! In the terminal a fan that could not be held waits for the user. The daemon has none, so it
//! asks again by itself, later each time, so a fan never goes back and forth. It knows no clock:
//! it is given one, which stands still while the Mac sleeps and does not jump. In a dark wake the
//! firmware keeps its fans, so the waits get long in a night: they start anew once the Mac wakes for
//! its user, and only then. The controller asks once by itself before (`Controller::again`), for what
//! the fan was held at when it was lost: when that has changed since, it is asked for what it is now.

#[cfg(test)]
mod tests;

use std::time::{Duration, Instant};

use anemo_core::control::{ControlError, ControlStatus, FanControl, Request};
use anemo_core::curve::Curve;
use anemo_core::fan::FanMode;
use anemo_core::sample::Snapshot;

/// How long before a fan that is held no more is asked for again; twice that each time after.
pub const FIRST: Duration = Duration::from_secs(60);
/// The longest it gets, and what a fan held elsewhere is left for at once.
pub const LONGEST: Duration = Duration::from_secs(30 * 60);
/// How long a fan must be held before the wait starts from [`FIRST`] again.
const STEADY: Duration = Duration::from_secs(30 * 60);
/// How long a temperature must read, once none did, before any fan is asked for.
const SEES_FOR: Duration = Duration::from_secs(60);
/// How long a state may still be from before the request.
const SETTLE: Duration = Duration::from_secs(5);

/// How a fan is to run that is not the Mac's.
#[derive(Clone, Debug, PartialEq)]
pub enum Want {
    /// Following this curve.
    Curve(Curve),
    /// Held at this speed, in rpm.
    Speed(f64),
}

impl From<Curve> for Want {
    fn from(curve: Curve) -> Want {
        Want::Curve(curve)
    }
}

struct Fan {
    index: u8,
    want: Want,
    /// It was held, or being taken, when last looked at.
    held: bool,
    /// It is known to have failed since it was last asked for.
    failed: bool,
    /// When it is due to be asked for; `None` while that is not needed, or not worked out yet.
    next: Option<Instant>,
    /// How long the next wait is.
    wait: Duration,
    held_since: Option<Instant>,
    asked: Option<Instant>,
}

pub struct Refollow {
    fans: Vec<Fan>,
    /// Since when a temperature reads without a gap.
    sees_since: Option<Instant>,
    /// None did, and none has read for [`SEES_FOR`] since.
    was_blind: bool,
    /// When the Mac last woke for its user.
    awake: Option<Instant>,
}

impl Refollow {
    /// The fans to have run so, due from then.
    pub fn new<W: Into<Want>>(wants: Vec<(u8, W)>, from: Instant) -> Refollow {
        let fans = wants.into_iter().map(|(index, want)| Fan::new(index, want.into(), from)).collect();
        Refollow { fans, sees_since: None, was_blind: false, awake: None }
    }

    /// Has a fan run so from now on, `None` leaving it to the Mac. What to ask for at once.
    ///
    /// One that was the Mac's is taken at once, unless no temperature reads. One that is to be held
    /// already but is not, since that failed, is asked for when it was due anyway: a change of its
    /// speed or its curve is no reason to take it sooner. `later`: one that was the Mac's is taken only
    /// then.
    pub fn set(&mut self, index: u8, want: Option<Want>, later: Option<Instant>, now: Instant) -> Option<Request> {
        let Some(want) = want else {
            self.fans.retain(|fan| fan.index != index);
            return Some(Request::Release { fan: index });
        };
        if let Some(fan) = self.fans.iter_mut().find(|fan| fan.index == index) {
            fan.want = want;
            // Just asked for, it may be held by now.
            return (fan.held || (fan.just_asked(now) && !fan.failed)).then(|| fan.request());
        }
        self.fans.push(Fan::new(index, want, later.unwrap_or(now)));
        self.fans.last_mut().filter(|_| !self.was_blind && later.is_none()).map(|fan| fan.ask(now))
    }

    /// Whether a fan that is to be held failed, and waits.
    pub fn lost(&self, index: u8) -> bool {
        self.fans.iter().any(|fan| fan.index == index && fan.failed)
    }

    /// Asks for such a fan before it is due, unless no temperature reads. When that fails it is due
    /// when it was before.
    pub fn try_now(&mut self, index: u8, now: Instant) -> Option<Request> {
        let fan = self.fans.iter_mut().find(|fan| fan.index == index && fan.failed).filter(|_| !self.was_blind)?;
        let next = fan.next;
        let request = fan.ask(now);
        fan.next = next;
        Some(request)
    }

    /// When a fan that is to be held and is not is asked for again.
    pub fn again(&self, index: u8, now: Instant) -> Option<Instant> {
        self.fans.iter().find(|fan| fan.index == index)?.next.filter(|next| *next > now)
    }

    /// Whether no temperature reads, or has not for long enough since.
    pub fn blind(&self) -> bool {
        self.was_blind
    }

    /// Whether there is a fan to be held that can be, but for those that wait.
    pub fn any(&self, status: &ControlStatus, waits: impl Fn(u8) -> bool) -> bool {
        self.fans.iter().any(|fan| status.fan(fan.index).is_some() && !waits(fan.index))
    }

    /// What to ask for now, going by a reading and the state of control with it.
    pub fn due(&mut self, status: &ControlStatus, snapshot: &Snapshot, now: Instant) -> Vec<Request> {
        if snapshot.hottest().is_none() {
            self.sees_since = None;
            self.was_blind = true;
        } else {
            let since = *self.sees_since.get_or_insert(now);
            self.was_blind &= now.saturating_duration_since(since) < SEES_FOR;
        }
        let blind = self.was_blind;
        if status.awake.is_some() && status.awake != self.awake {
            self.awake = status.awake;
            for fan in &mut self.fans {
                fan.wait = FIRST;
                // Another program's stays left alone for as long as it was to be.
                if matches!(status.fan(fan.index), Some(FanControl::Failed(e)) if e != ControlError::Busy) {
                    fan.next = None;
                }
            }
        }
        let manual = |index| snapshot.fans.iter().any(|f| f.index == index && f.mode == Some(FanMode::Manual));
        let due = |fan: &mut Fan| {
            let state = status.fan(fan.index)?;
            fan.held = state.target().is_some();
            fan.failed = matches!(state, FanControl::Failed(_));
            // It is held already, so this takes none.
            if fan.held && !fan.as_wanted(state, status, snapshot) {
                return Some(fan.request());
            }
            fan.due(state, manual(fan.index), blind, now)
        };
        self.fans.iter_mut().filter_map(due).collect()
    }
}

impl Fan {
    fn new(index: u8, want: Want, from: Instant) -> Fan {
        Fan { index, want, held: false, failed: false, next: Some(from), wait: FIRST, held_since: None, asked: None }
    }

    /// Whether a fan that is held is so as it is to be.
    fn as_wanted(&self, state: FanControl, status: &ControlStatus, snapshot: &Snapshot) -> bool {
        let fixed = status.fixed(self.index);
        match self.want {
            // Held along with another, it goes on by itself once that one is asked for no more.
            Want::Curve(_) => {
                let along = matches!(state, FanControl::Following { .. }) && status.with(self.index).is_some();
                fixed.is_none() && !along
            }
            Want::Speed(rpm) => {
                let range = snapshot.fans.iter().find(|f| f.index == self.index).and_then(|f| Some((f.min?, f.max?)));
                // As the controller keeps it within the fan's range.
                let within = range.map(|(min, max)| rpm.round().max(min.ceil()).min(max.floor()));
                fixed.is_some_and(|fixed| within.is_none_or(|rpm| (fixed - rpm).abs() < 1.0))
            }
        }
    }

    fn just_asked(&self, now: Instant) -> bool {
        self.asked.is_some_and(|then| now.saturating_duration_since(then) < SETTLE)
    }

    fn ask(&mut self, now: Instant) -> Request {
        (self.failed, self.next, self.asked) = (false, None, Some(now));
        self.request()
    }

    fn due(&mut self, state: FanControl, manual: bool, blind: bool, now: Instant) -> Option<Request> {
        let since = |then: Instant| now.saturating_duration_since(then);
        if let FanControl::Following { .. } | FanControl::Held { .. } = state {
            self.next = None;
            if since(*self.held_since.get_or_insert(now)) >= STEADY {
                self.wait = FIRST;
            }
            return None;
        }
        self.held_since = None;
        // The controller is at it, or root is missing, which no waiting brings.
        if state.owned() || state == FanControl::Failed(ControlError::NotPermitted) {
            self.next = None;
            return None;
        }
        if self.just_asked(now) {
            return None;
        }
        let next = match self.next {
            Some(next) => next,
            None if state == FanControl::Failed(ControlError::Busy) => now + LONGEST,
            None => {
                let next = now + self.wait;
                self.wait = (self.wait * 2).min(LONGEST);
                next
            }
        };
        self.next = Some(next);
        if now < next {
            return None;
        }
        // Someone else's: left alone, and looked at again much later.
        if manual {
            self.next = Some(now + LONGEST);
            return None;
        }
        if blind {
            return None;
        }
        Some(self.ask(now))
    }

    fn request(&self) -> Request {
        match &self.want {
            Want::Curve(curve) => Request::Follow { fan: self.index, curve: curve.clone() },
            Want::Speed(rpm) => Request::Hold { fan: self.index, rpm: *rpm },
        }
    }
}
