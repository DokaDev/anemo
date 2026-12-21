//! What keeps the daemon from hanging on to fans it no longer looks after: the SMC as the daemon
//! uses it ([`Link`]), and a thread that watches it ([`watch`]).
//!
//! Every call to the SMC counts, so the thread sees whether the daemon gets on. It goes by calls,
//! not by rounds of the device thread: a round that hands back fans that refuse takes seconds, and
//! rightly so, but makes a call every 50 ms. And it goes by its own looks, not by a clock: when the
//! Mac sleeps, or the process is stopped, both threads stand still, and a clock that ran on
//! would tell of a stall that was none. Only when look after look finds nothing moved, while a
//! call is under way or a session should make one each second, is it stuck.
//!
//! Then it hands the fans back itself, over a connection of its own, and ends the process for
//! launchd to start anew. From the moment it does, the stuck side may not write any more
//! ([`Pulse::close`]). One write may be under way in the kernel and land later, which nothing here
//! can stop: so the marker stays, and as the lock is let go only once the process is gone for
//! good, that write with it, the next daemon finds both and hands back once more.

#[cfg(test)]
mod tests;

use std::cell::{Cell, RefCell};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use anemo_core::smc::{Key, KeyInfo, SmcError, SmcIo};

use crate::lease;

/// How often the thread looks, and how many looks in a row must find nothing moved.
pub const LOOK_EVERY: Duration = Duration::from_secs(2);
const LOOKS: u32 = 5;
/// How long handing back may take then. With the looks before it, less than launchd waits before
/// it kills a daemon it told to end.
pub const RESCUE_WITHIN: Duration = Duration::from_secs(15);
/// How long every read must fail before the connection is opened anew, and between tries.
pub const REOPEN_AFTER: Duration = Duration::from_secs(3);

/// What the two sides know of each other.
#[derive(Debug, Default)]
pub struct Pulse {
    /// Goes up as a call to the SMC begins and as it ends.
    calls: AtomicU64,
    /// One is under way.
    calling: AtomicBool,
    /// A session runs, which makes calls all the time.
    session: AtomicBool,
    /// No write goes through any more.
    closed: AtomicBool,
}

impl Pulse {
    fn around<T>(&self, call: impl FnOnce() -> T) -> T {
        self.calling.store(true, Ordering::SeqCst);
        self.calls.fetch_add(1, Ordering::SeqCst);
        let result = call();
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.calling.store(false, Ordering::SeqCst);
        result
    }

    /// Says whether a session runs.
    pub fn session(&self, runs: bool) {
        self.session.store(runs, Ordering::SeqCst);
    }

    #[cfg(test)]
    pub fn in_session(&self) -> bool {
        self.session.load(Ordering::SeqCst)
    }

    /// Lets no write through from here on.
    fn close(&self) {
        self.closed.store(true, Ordering::SeqCst);
    }
}

/// The SMC as the daemon uses it: its calls counted, its writes stopped once closed, and its
/// connection opened anew when that is what fails.
pub struct Link<S, O> {
    smc: RefCell<S>,
    open: O,
    pulse: Arc<Pulse>,
    reopen_after: Duration,
    say: fn(&str),
    /// Since when no read got through to the SMC.
    failing: Cell<Option<Instant>>,
}

impl<S: SmcIo, O: Fn() -> Result<S, SmcError>> Link<S, O> {
    pub fn open(open: O, pulse: Arc<Pulse>, reopen_after: Duration, say: fn(&str)) -> Result<Link<S, O>, SmcError> {
        let smc = RefCell::new(pulse.around(&open)?);
        Ok(Link { smc, open, pulse, reopen_after, say, failing: Cell::new(None) })
    }

    fn read<T>(&self, call: impl FnOnce(&S) -> Result<T, SmcError>) -> Result<T, SmcError> {
        let result = self.pulse.around(|| call(&self.smc.borrow()));
        // An answer of the SMC's own, a refusal too, came through the connection.
        if !matches!(result, Err(SmcError::Kern(_))) {
            self.failing.set(None);
        } else if self.failing.get().is_none() {
            self.failing.set(Some(Instant::now()));
        } else if self.failing.get().is_some_and(|since| since.elapsed() >= self.reopen_after) {
            // Next tried after as long again.
            self.failing.set(Some(Instant::now()));
            self.pulse.around(|| {
                if let Ok(smc) = (self.open)() {
                    self.smc.replace(smc);
                    (self.say)("the connection to the SMC failed: opened anew");
                }
            });
        }
        result
    }
}

impl<S: SmcIo, O: Fn() -> Result<S, SmcError>> SmcIo for Link<S, O> {
    fn key_count(&self) -> Result<u32, SmcError> {
        self.read(S::key_count)
    }

    fn key_at(&self, index: u32) -> Result<Key, SmcError> {
        self.read(|smc| smc.key_at(index))
    }

    fn key_info(&self, key: Key) -> Result<KeyInfo, SmcError> {
        self.read(|smc| smc.key_info(key))
    }

    fn read_with(&self, key: Key, info: KeyInfo) -> Result<Vec<u8>, SmcError> {
        self.read(|smc| smc.read_with(key, info))
    }

    fn write_with(&self, key: Key, info: KeyInfo, bytes: &[u8]) -> Result<(), SmcError> {
        self.pulse.around(|| {
            if self.pulse.closed.load(Ordering::SeqCst) {
                return Err(SmcError::NoService);
            }
            self.smc.borrow().write_with(key, info, bytes)
        })
    }
}

/// What the looks found so far.
#[derive(Default)]
struct Looks {
    calls: u64,
    same: u32,
}

impl Looks {
    /// One look. Whether it is stuck.
    fn look(&mut self, pulse: &Pulse) -> bool {
        let calls = pulse.calls.load(Ordering::SeqCst);
        let due = pulse.calling.load(Ordering::SeqCst) || pulse.session.load(Ordering::SeqCst);
        self.same = if due && calls == self.calls { self.same + 1 } else { 0 };
        self.calls = calls;
        self.same >= LOOKS
    }
}

/// Watches `pulse` on a thread of its own, and calls `stuck` once when it is.
pub fn watch(pulse: Arc<Pulse>, every: Duration, stuck: impl FnOnce() + Send + 'static) -> std::io::Result<()> {
    let watching = move || {
        let mut looks = Looks::default();
        while !looks.look(&pulse) {
            thread::sleep(every);
        }
        stuck();
    };
    thread::Builder::new().name("watchdog".into()).spawn(watching).map(drop)
}

/// Hands the fans back in place of the side that is stuck, whose writes are stopped first: over a
/// connection of its own, on a thread of its own, since that can get stuck as well. Without a
/// marker no fan is anemo's, and none is touched. The marker stays.
pub fn rescue<S: SmcIo>(
    pulse: &Pulse,
    lease_dir: &Path,
    open: impl FnOnce() -> Result<S, SmcError> + Send + 'static,
    within: Duration,
    say: fn(&str),
) {
    pulse.close();
    if !lease_dir.join(lease::MARKER).exists() {
        say("stuck, with no fan held: ending, to be started anew");
        return;
    }
    say("stuck while it may hold fans: handing them back over a new connection");
    let (done, wait) = mpsc::channel();
    let hand_back = move || {
        let _ = done.send(open().map(|smc| lease::recover(&smc).iter().all(|(_, result)| result.is_ok())));
    };
    let started = thread::Builder::new().name("rescue".into()).spawn(hand_back);
    say(match started.map(|_| wait.recv_timeout(within)) {
        Ok(Ok(Ok(true))) => "every fan is back: ending, to be started anew",
        Ok(Ok(Ok(false))) => "not every fan went back: ending, to be started anew and try on",
        _ => "the SMC does not answer: ending, to be started anew and try on",
    });
}
