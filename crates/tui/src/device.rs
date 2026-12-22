//! The device thread: it owns the SMC, reads it every interval and carries out fan requests, so
//! SMC calls never interleave. Held fans are tied to its life: when it is told to stop, or the
//! UI goes away, it hands every fan back and says whether all came back; when it panics, its
//! drop hands them back.
//!
//! It holds the control lease (`lease`) as long as it lives: the marker is written before the
//! first request that takes a fan, and removed only once every fan came back and stayed back.
//! While another anemo has the lease it tries for it every [`LOCK_EVERY`], and controls the fans
//! once it gets it, a killed anemo's handed back first, as when anemo starts.
//!
//! A tick it could not keep (the UI was busy, the process was stopped, the Mac slept) is
//! skipped, never caught up with a burst, and counted as missed so the charts keep real time.
//! `Instant` stops while the Mac sleeps, so the wall clock tells how many intervals passed. The
//! time since boot does not stop, and nobody sets it: running ahead, it tells that the Mac slept
//! (for the controller's `woke`). And the kernel tells whether it is awake for its user again
//! (`awake`), or in the dark. While
//! anemo holds a fan, the guard reads the sensors every `GUARD_EVERY` even when the interval is
//! longer; those readings do not reach the charts.

#[cfg(test)]
mod tests;

use std::io;
use std::panic::{self, AssertUnwindSafe};
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::time::{Duration, Instant, SystemTime};

use anemo_core::control::{ControlStatus, Controller, GUARD_EVERY, RETRY_EVERY, Request};
use anemo_core::fan::FanReading;
use anemo_core::sample::{Sampler, Snapshot};
use anemo_core::smc::{self, SmcIo};
use anemo_core::system;
use tokio::sync::mpsc::Sender;
use tokio::sync::mpsc::error::TrySendError;

use crate::app::ReadOnly;
use crate::lease::{Lease, Refused, Taken};

/// How often anemo tries for the lease another anemo has.
const LOCK_EVERY: Duration = Duration::from_secs(1);

/// Tries to take the lease.
pub type Take<S> = Box<dyn Fn(&S) -> Result<Taken, Refused> + Send>;

/// What the UI asks of the device thread.
pub enum Command {
    Control(Request),
    /// Hand every fan back and stop.
    Quit,
}

/// What the device thread tells the UI.
pub enum Message {
    /// A reading, after `missed` samples that never came, with the state of control.
    Sample { snapshot: Snapshot, missed: usize, control: Option<ControlStatus> },
    /// Control changed between readings: a request was carried out, a fan was taken.
    Control(ControlStatus),
    /// The fans read again right after a request, to show its effect before the next sample.
    Fans(Vec<FanReading>),
    /// A request was not carried out, and why.
    Refused(String),
    /// anemo still only reads, now for this reason.
    ReadOnly(ReadOnly),
    /// anemo still only reads: the control lease cannot be taken, and why.
    NoLease(String),
}

pub struct Device<S: SmcIo> {
    sampler: Sampler<S>,
    /// `None` when anemo may not control fans: it only reads.
    control: Option<Controller>,
    /// Without it no fan is taken: `None` when anemo only reads, or the Mac has no fans.
    lease: Option<Lease>,
    /// How to take the lease, while another anemo has it.
    waiting: Option<Take<S>>,
    power: Box<dyn FnMut() -> Power + Send>,
}

impl<S: SmcIo> Device<S> {
    pub fn new(sampler: Sampler<S>, control: Option<Controller>, lease: Option<Lease>) -> Device<S> {
        Device { sampler, control, lease, waiting: None, power: Box::new(Power::now) }
    }

    /// The same device, trying for the lease another anemo has with `take`.
    pub fn waiting(mut self, take: Take<S>) -> Device<S> {
        self.waiting = Some(take);
        self
    }

    /// Runs until told to quit or the UI goes away, then hands every fan back, after a panic
    /// too. Whether every fan anemo owned came back.
    pub fn run(mut self, interval: Duration, commands: Receiver<Command>, out: Sender<Message>) -> bool {
        // A panic is reported by the hook; the UI learns of it from the channel closing.
        let _ = panic::catch_unwind(AssertUnwindSafe(|| self.serve(interval, &commands, &out)));
        let back = self.hand_back();
        // Done: the drop is left nothing to hand back.
        self.control = None;
        back
    }

    fn serve(&mut self, interval: Duration, commands: &Receiver<Command>, out: &Sender<Message>) {
        let mut next = Instant::now() + interval;
        let mut next_guard = Instant::now() + GUARD_EVERY;
        let mut next_lock = Instant::now() + LOCK_EVERY;
        let mut last_sample_wall = SystemTime::now();
        let mut clocks = Clocks::new(Instant::now(), &(self.power)());
        let mut dropped = 0;
        loop {
            let owns = self.control.as_ref().is_some_and(Controller::owns_any);
            let busy = self.control.as_ref().is_some_and(Controller::busy);
            if !owns && !busy {
                self.unmark();
            }
            let guard_between = owns && interval > GUARD_EVERY;
            let now = Instant::now();
            // A reading that is due comes before the next command, so a run of slow requests
            // cannot hold the guard back.
            if now < next && !(guard_between && now >= next_guard) {
                let until = if guard_between { next.min(next_guard) } else { next };
                let mut wait = until.saturating_duration_since(now);
                if busy {
                    wait = wait.min(RETRY_EVERY);
                }
                if self.waiting.is_some() {
                    wait = wait.min(next_lock.saturating_duration_since(now));
                }
                match commands.recv_timeout(wait) {
                    Ok(Command::Control(request)) => {
                        if let Err(e) = self.mark_for(&request) {
                            let _ = out.try_send(Message::Refused(format!("fans left as they are: {e}")));
                            continue;
                        }
                        if let Some(control) = &mut self.control {
                            control.request(self.sampler.smc(), request, Instant::now());
                            // When the channel is full, the next sample carries the change.
                            let _ = out.try_send(Message::Control(control.status()));
                            let _ = out.try_send(Message::Fans(self.sampler.read_fans()));
                        }
                        continue;
                    }
                    Ok(Command::Quit) | Err(RecvTimeoutError::Disconnected) => return,
                    Err(RecvTimeoutError::Timeout) => {}
                }
            }
            let now = Instant::now();
            if now >= next {
                next = if next + interval <= now { now + interval } else { next + interval };
                next_guard = now + GUARD_EVERY;
                let wall = SystemTime::now();
                // A clock set back counts as one interval.
                let passed = wall.duration_since(last_sample_wall).unwrap_or(interval);
                last_sample_wall = wall;
                let intervals = (passed.as_secs_f64() / interval.as_secs_f64()).round() as usize;
                let snapshot = self.sample(&mut clocks, now);
                let missed = intervals.saturating_sub(1) + dropped;
                let control = self.control.as_ref().map(Controller::status);
                match out.try_send(Message::Sample { snapshot, missed, control }) {
                    Ok(()) => dropped = 0,
                    // The UI is behind: this sample is lost, and so are the ones it carried.
                    Err(TrySendError::Full(_)) => dropped = missed + 1,
                    Err(TrySendError::Closed(_)) => return,
                }
                continue;
            }
            if self.waiting.is_some() && now >= next_lock {
                self.try_lease(out);
                next_lock = Instant::now() + LOCK_EVERY;
                continue;
            }
            let Some(before) = self.control.as_ref().map(Controller::status) else { continue };
            if guard_between && now >= next_guard {
                next_guard = now + GUARD_EVERY;
                self.sample(&mut clocks, now);
            } else if busy && let Some(control) = &mut self.control {
                control.step(self.sampler.smc(), None, now);
            }
            if let Some(status) = self.control.as_ref().map(Controller::status).filter(|status| *status != before) {
                let _ = out.try_send(Message::Control(status));
            }
        }
    }

    /// Reads the sensors and moves control along with that, and with whether the Mac slept.
    fn sample(&mut self, clocks: &mut Clocks, now: Instant) -> Snapshot {
        let (woke, awake) = clocks.look(now, &(self.power)());
        let snapshot = self.sampler.sample(now);
        let Some(control) = &mut self.control else { return snapshot };
        if woke {
            control.woke(now);
        }
        if awake {
            control.awake(now);
        }
        control.step(self.sampler.smc(), Some(&snapshot), now);
        for request in control.again(now) {
            // One that cannot be marked stays as it is: not held.
            if self.mark_for(&request).is_ok()
                && let Some(control) = &mut self.control
            {
                control.request(self.sampler.smc(), request, now);
            }
        }
        snapshot
    }

    /// Tries for the lease another anemo has, and with it takes up control: the lease, a killed
    /// anemo's fans handed back, a reading, the controller, in the order of a start. No fan is
    /// taken for it: that is the user's to ask.
    fn try_lease(&mut self, out: &Sender<Message>) {
        let Some(take) = &self.waiting else { return };
        // A message lost to a full channel comes again: with the next try, or the next sample.
        let taken = match take(self.sampler.smc()) {
            Ok(taken) => taken,
            Err(Refused::Busy) => {
                let _ = out.try_send(Message::ReadOnly(ReadOnly::OtherAnemo));
                return;
            }
            Err(Refused::Unusable(e)) => {
                let _ = out.try_send(Message::NoLease(format!("the control lease cannot be taken: {e}")));
                return;
            }
        };
        let now = Instant::now();
        let snapshot = self.sampler.sample(now);
        let Some((control, lease)) = taken.control(self.sampler.smc(), &snapshot, now) else {
            let _ = out.try_send(Message::ReadOnly(ReadOnly::NoGuard));
            return;
        };
        let _ = out.try_send(Message::Control(control.status()));
        self.control = Some(control);
        self.lease = Some(lease);
        self.waiting = None;
    }

    /// Removes the marker, when there is one, while anemo has no fan and none it handed back is
    /// still watched: a fan that turns manual from here on is another app's, and stays so if
    /// anemo is killed. One that will not go is tried again.
    fn unmark(&mut self) {
        if let Some(lease) = self.lease.as_mut().filter(|l| l.marked()) {
            let _ = lease.clear();
        }
    }

    /// Marks the fans as anemo's before a request that may take one: a kill from here on is
    /// recovered by the next anemo. When it cannot be marked, the request must not be carried out.
    fn mark_for(&mut self, request: &Request) -> io::Result<()> {
        let Some(control) = &self.control else { return Ok(()) };
        let takes_none = matches!(request, Request::Release { .. } | Request::ReleaseAll | Request::Curve { .. });
        if takes_none || control.status().fans.is_empty() {
            return Ok(());
        }
        match &mut self.lease {
            Some(lease) => lease.mark().map_err(|e| io::Error::new(e.kind(), format!("cannot mark them as held: {e}"))),
            None => Err(io::Error::other("anemo has no control lease")),
        }
    }

    /// Hands every fan back, and removes the marker once all are. Whether all came back.
    fn hand_back(&mut self) -> bool {
        let Some(control) = &mut self.control else { return true };
        let back = control.release_all(self.sampler.smc());
        if let (Some(then), Some(lease)) = (control.relocked(Instant::now()), &self.lease) {
            lease.note_relocked(then.elapsed());
        }
        if back && let Some(lease) = &mut self.lease {
            // A marker that stays only has the next anemo hand the fans back once more.
            let _ = lease.clear();
        }
        back
    }
}

/// What tells whether the Mac slept.
#[derive(Clone, Copy)]
struct Power {
    /// The time since it started, its sleep included.
    up: Duration,
    /// It is awake only for its own upkeep.
    dark: bool,
}

impl Power {
    fn now() -> Power {
        // When the kernel does not say, a wake counts as one for the user.
        Power { up: system::since_boot(), dark: smc::dark_wake().unwrap_or(false) }
    }
}

/// Both clocks at the last reading. `Instant` stops while the Mac sleeps and the time since it
/// started does not, so that running ahead means the Mac slept in between; a thread that was merely
/// late moves both, and a wall clock that is set moves neither.
struct Clocks {
    mono: Instant,
    up: Duration,
    /// It slept, or was in the dark, and has not been awake for its user since. One may lead to the
    /// other with no sleep between.
    down: bool,
}

impl Clocks {
    fn new(now: Instant, power: &Power) -> Clocks {
        Clocks { mono: now, up: power.up, down: power.dark }
    }

    /// Whether the Mac slept, or went dark, since the last call; and whether it is awake for its
    /// user since.
    fn look(&mut self, now: Instant, power: &Power) -> (bool, bool) {
        let slept = slept_between(now.saturating_duration_since(self.mono), power.up.saturating_sub(self.up));
        let woke = slept || (power.dark && !self.down);
        let awake = (self.down || woke) && !power.dark;
        *self = Clocks { mono: now, up: power.up, down: power.dark };
        (woke, awake)
    }
}

/// Whether the time since the start ran more than [`GUARD_EVERY`] ahead of the monotonic clock.
fn slept_between(mono: Duration, up: Duration) -> bool {
    up.saturating_sub(mono) > GUARD_EVERY
}

impl<S: SmcIo> Drop for Device<S> {
    /// After `run` this has nothing to do; it hands the fans back only when `run` itself was cut
    /// short (a panic while handing back).
    fn drop(&mut self) {
        self.hand_back();
    }
}
