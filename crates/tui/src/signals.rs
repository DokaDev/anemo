//! The signals anemo takes over from the system, which would end or stop it on the spot. With a fan
//! held that leaves the fan manual, with nobody to speed it up. So they are taken over before
//! anything can take a fan, and one that comes before anemo waits for them is acted on then.

use std::io;

use futures_util::FutureExt as _;
use tokio::runtime::Runtime;
use tokio::signal::unix::{Signal, SignalKind, signal};

/// SIGCONT on macOS: the process was stopped and goes on.
const SIGCONT: i32 = 19;
/// SIGTSTP on macOS: taken and ignored, so a stop cannot freeze a held fan and its guard.
pub const SIGTSTP: i32 = 18;

/// The signals, taken over from the system: they stay so when this is dropped.
pub struct Signals {
    terminate: Signal,
    hangup: Signal,
    interrupt: Signal,
    quit: Signal,
    resumed: Signal,
    _stop: Signal,
}

/// What a signal says.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Told {
    /// To end, through the same door as `q`.
    End,
    /// That anemo was stopped and goes on: the screen needs drawing again.
    Resumed,
}

impl Signals {
    pub fn take(runtime: &Runtime) -> io::Result<Signals> {
        let _context = runtime.enter();
        Ok(Signals {
            terminate: signal(SignalKind::terminate())?,
            hangup: signal(SignalKind::hangup())?,
            interrupt: signal(SignalKind::interrupt())?,
            quit: signal(SignalKind::quit())?,
            resumed: signal(SignalKind::from_raw(SIGCONT))?,
            _stop: signal(SignalKind::from_raw(SIGTSTP))?,
        })
    }

    /// The next one, at once when it came before. When this is dropped before, nothing is lost.
    pub async fn next(&mut self) -> Told {
        tokio::select! {
            _ = self.terminate.recv() => Told::End,
            _ = self.hangup.recv() => Told::End,
            _ = self.interrupt.recv() => Told::End,
            _ = self.quit.recv() => Told::End,
            _ = self.resumed.recv() => Told::Resumed,
        }
    }
}

impl Signals {
    /// Forgets what the keys sent (Ctrl-C) while another program had the terminal: it was meant for
    /// that one. Those to end that came otherwise are kept.
    pub fn forget_keys(&mut self) {
        for key in [&mut self.interrupt, &mut self.quit] {
            while key.recv().now_or_never().flatten().is_some() {}
        }
    }
}

/// Takes the signals over, and only then starts what may take a fan.
pub fn before<T>(runtime: &Runtime, start: impl FnOnce() -> io::Result<T>) -> io::Result<(Signals, T)> {
    let signals = Signals::take(runtime)?;
    Ok((signals, start()?))
}
