//! The device thread: it owns the SMC, reads it every interval and carries out fan requests, so
//! SMC calls never interleave. Held fans are tied to its life: when it is told to stop, or the
//! UI goes away, it hands every fan back and says whether all came back; when it panics, its
//! drop hands them back.
//!
//! A tick it could not keep (the UI was busy, the process was stopped, the Mac slept) is
//! skipped, never caught up with a burst, and counted as missed so the charts keep real time.
//! `Instant` stops while the Mac sleeps, so the wall clock tells how many intervals passed, and
//! the two clocks drifting apart tells that the Mac slept (for the controller's `woke`). While
//! anemo holds a fan, the guard reads the sensors every `GUARD_EVERY` even when the interval is
//! longer; those readings do not reach the charts.

#[cfg(test)]
mod tests;

use std::panic::{self, AssertUnwindSafe};
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::time::{Duration, Instant, SystemTime};

use anemo_core::control::{ControlStatus, Controller, GUARD_EVERY, RETRY_EVERY, Request};
use anemo_core::fan::FanReading;
use anemo_core::sample::{Sampler, Snapshot};
use anemo_core::smc::SmcIo;
use tokio::sync::mpsc::Sender;
use tokio::sync::mpsc::error::TrySendError;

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
}

pub struct Device<S: SmcIo> {
    sampler: Sampler<S>,
    /// `None` when anemo may not control fans: it only reads.
    control: Option<Controller>,
}

impl<S: SmcIo> Device<S> {
    pub fn new(sampler: Sampler<S>, control: Option<Controller>) -> Device<S> {
        Device { sampler, control }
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
        let mut last_sample_wall = SystemTime::now();
        let mut clocks = Clocks::now();
        let mut dropped = 0;
        loop {
            let owns = self.control.as_ref().is_some_and(Controller::owns_any);
            let busy = self.control.as_ref().is_some_and(Controller::busy);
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
                match commands.recv_timeout(wait) {
                    Ok(Command::Control(request)) => {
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
                let slept = clocks.slept(now);
                let snapshot = self.sampler.sample(now);
                if let Some(control) = &mut self.control {
                    if slept {
                        control.woke(now);
                    }
                    control.step(self.sampler.smc(), Some(&snapshot), now);
                }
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
            let Some(control) = &mut self.control else { continue };
            let before = control.status();
            if guard_between && now >= next_guard {
                next_guard = now + GUARD_EVERY;
                let slept = clocks.slept(now);
                let snapshot = self.sampler.sample(now);
                if slept {
                    control.woke(now);
                }
                control.step(self.sampler.smc(), Some(&snapshot), now);
            } else if busy {
                control.step(self.sampler.smc(), None, now);
            }
            if control.status() != before {
                let _ = out.try_send(Message::Control(control.status()));
            }
        }
    }

    /// Hands every fan back. Whether all came back.
    fn hand_back(&mut self) -> bool {
        match &mut self.control {
            Some(control) => control.release_all(self.sampler.smc()),
            None => true,
        }
    }
}

/// Both clocks at the last reading. `Instant` stops while the Mac sleeps and the wall clock does
/// not, so the wall clock running ahead means the Mac slept in between; a thread that was merely
/// late moves both.
struct Clocks {
    mono: Instant,
    wall: SystemTime,
}

impl Clocks {
    fn now() -> Clocks {
        Clocks { mono: Instant::now(), wall: SystemTime::now() }
    }

    /// Whether the Mac slept since the last call.
    fn slept(&mut self, now: Instant) -> bool {
        let wall = SystemTime::now();
        let mono_passed = now.saturating_duration_since(self.mono);
        let wall_passed = wall.duration_since(self.wall).unwrap_or(mono_passed);
        *self = Clocks { mono: now, wall };
        slept_between(mono_passed, wall_passed)
    }
}

/// Whether the wall clock ran more than [`GUARD_EVERY`] ahead of the monotonic one.
fn slept_between(mono: Duration, wall: Duration) -> bool {
    wall.saturating_sub(mono) > GUARD_EVERY
}

impl<S: SmcIo> Drop for Device<S> {
    /// After `run` this has nothing to do; it hands the fans back only when `run` itself was cut
    /// short (a panic while handing back).
    fn drop(&mut self) {
        self.hand_back();
    }
}
