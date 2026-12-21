//! When the daemon asks for a fan to follow its curve, at first and again.
//!
//! In the terminal a fan that could not be held waits for the user. The daemon has none, so it
//! asks again by itself, later each time, so a fan never goes back and forth. It knows no clock:
//! it is given one, which stands still while the Mac sleeps and does not jump.

#[cfg(test)]
mod tests;

use std::time::{Duration, Instant};

use anemo_core::control::{ControlError, ControlStatus, FanControl, Request};
use anemo_core::curve::Curve;
use anemo_core::fan::FanMode;
use anemo_core::sample::Snapshot;

/// How long before a fan that stopped following is asked for again; twice that each time after.
pub const FIRST: Duration = Duration::from_secs(60);
/// The longest it gets, and what a fan held elsewhere is left for at once.
pub const LONGEST: Duration = Duration::from_secs(30 * 60);
/// How long a fan must follow before the wait starts from [`FIRST`] again.
const STEADY: Duration = Duration::from_secs(30 * 60);
/// How long a temperature must read, once none did, before any fan is asked for.
const SEES_FOR: Duration = Duration::from_secs(60);
/// How long a state may still be from before the request.
const SETTLE: Duration = Duration::from_secs(5);

struct Fan {
    index: u8,
    curve: Curve,
    /// When it is due to be asked for; `None` while that is not needed, or not worked out yet.
    next: Option<Instant>,
    /// How long the next wait is.
    wait: Duration,
    following_since: Option<Instant>,
    asked: Option<Instant>,
}

pub struct Refollow {
    fans: Vec<Fan>,
    /// Since when a temperature reads without a gap.
    sees_since: Option<Instant>,
    /// None did, and none has read for [`SEES_FOR`] since.
    was_blind: bool,
}

impl Refollow {
    /// The fans to have follow their curves, due from then.
    pub fn new(curves: Vec<(u8, Curve)>, from: Instant) -> Refollow {
        let fans = curves
            .into_iter()
            .map(|(index, curve)| Fan {
                index,
                curve,
                next: Some(from),
                wait: FIRST,
                following_since: None,
                asked: None,
            })
            .collect();
        Refollow { fans, sees_since: None, was_blind: false }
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
        let manual = |index| snapshot.fans.iter().any(|f| f.index == index && f.mode == Some(FanMode::Manual));
        let due = |fan: &mut Fan| {
            // Held along with another, it goes on by itself once that one is asked for no more.
            if let (Some(FanControl::Following { .. }), Some(_)) = (status.fan(fan.index), status.with(fan.index)) {
                return Some(fan.follow());
            }
            fan.due(status.fan(fan.index)?, manual(fan.index), blind, now)
        };
        self.fans.iter_mut().filter_map(due).collect()
    }
}

impl Fan {
    fn due(&mut self, state: FanControl, manual: bool, blind: bool, now: Instant) -> Option<Request> {
        let since = |then: Instant| now.saturating_duration_since(then);
        if let FanControl::Following { .. } = state {
            self.next = None;
            if since(*self.following_since.get_or_insert(now)) >= STEADY {
                self.wait = FIRST;
            }
            return None;
        }
        self.following_since = None;
        // The controller is at it, or root is missing, which no waiting brings.
        if state.owned() || state == FanControl::Failed(ControlError::NotPermitted) {
            self.next = None;
            return None;
        }
        if self.asked.is_some_and(|then| since(then) < SETTLE) {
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
        self.next = None;
        self.asked = Some(now);
        Some(self.follow())
    }

    fn follow(&self) -> Request {
        Request::Follow { fan: self.index, curve: self.curve.clone() }
    }
}
