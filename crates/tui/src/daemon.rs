//! `anemo daemon run`: runs each fan as it is set to (`settings`), without a screen, for launchd.
//!
//! It takes the control lease as any anemo does, so only one writes the SMC: while another has
//! it, the daemon waits. A killed anemo's fans, its own of last time among them, are handed back
//! first. With every fan the Mac's it lets the lease go and sits idle, but for a request, and for an
//! anemo killed meanwhile, whose fans it hands back. It controls the fans with
//! the same device thread as the screen, with these differences: when no temperature reads, the
//! fans go back to the Mac rather than to their maximum; nobody is there to lower a fan that is held
//! at a speed after it got hot (`Controller::unattended`); and a fan that is held no more is
//! asked for again later (`refollow`).
//!
//! Windows see how the fans are run and change that while it runs, whatever it is at (`windows`, `keep`). A fan held at a
//! speed is so with no window open, after a sleep and after a restart, as one on its curve is.
//!
//! An anemo with a screen that starts has it step aside, and it goes on once that is gone (`aside`).
//!
//! A thread of its own watches that it gets on (`watchdog`), and hands the fans back if it hangs.
//!
//! It keeps files beside the lease, besides the settings. Two are written only while it has it: `status.toml`, what it
//! does, for anyone to read; and `starts`, when it started and has not ended well since. After too
//! many of those in a short time it leaves the fans to the Mac. The third, `hangs`, counts how often
//! in a row it hung with no fan held, after which it waits before it tries again. And `at-max` is there
//! while a fan held at a speed is to stay at its maximum, for the next controller to go on so.

#[cfg(test)]
mod tests;

pub mod aside;
pub mod install;
mod keep;
mod logfile;
mod refollow;
// The window's end of it has no window yet.
#[allow(dead_code)]
pub mod remote;
mod watchdog;
mod windows;

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{self, Write as _};
use std::panic;
use std::path::{Path, PathBuf};
use std::pin::{Pin, pin};
use std::sync::{Arc, Mutex, OnceLock, PoisonError, mpsc as std_mpsc};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anemo_core::control::{ControlError, ControlStatus, FanControl, GUARD_EVERY, Guard, Request};
use anemo_core::fan::FanMode;
use anemo_core::sample::{Sampler, Snapshot, fan_count};
use anemo_core::smc::{SmcError, SmcIo};
use serde::{Deserialize, Serialize};
use tokio::signal::unix::{SignalKind, signal};
use tokio::sync::mpsc;

use crate::app::{Daemons, control_error};
use crate::config;
use crate::device::{Command, Device, Message};
use crate::lease::{self, Lease, Refused, Taken};
use crate::settings::{FanState, Setting, Settings, SettingsFile};
use crate::system_curves::{self, Place};
use aside::{Ask, Server};
use keep::{Change, Keep};
use logfile::LogFile;
use refollow::{FIRST, LONGEST, Refollow, Want};
use remote::wire::{self, Overruled};
use watchdog::{Leased, Link, Pulse, Rescue};
use windows::Windows;

// A panic hands the fans back by unwinding; an abort would hand nothing back.
#[cfg(not(panic = "unwind"))]
compile_error!("anemo must be built with panic = \"unwind\"");

/// How often it tries for the lease another anemo has.
const LOCK_EVERY: Duration = Duration::from_secs(5);
/// How often it tries again while a killed anemo's fans may be held, and looks for such while idle.
const SOON: Duration = Duration::from_secs(3);
/// How many times it tries that soon to read a fan it is to follow.
const UNREAD_TRIES: u32 = 5;
/// How far apart the speeds of a drag reach the fans: the last one always does.
const DRAG_EVERY: Duration = Duration::from_millis(200);
/// How long before what could not be noted beside the lease is tried again.
const NOTE_AGAIN: Duration = Duration::from_secs(60);
/// This many starts that did not end well, within [`CRASH_WINDOW`], and it stops following.
const MAX_CRASHES: usize = 5;
/// The exit status when it hung: `EX_SOFTWARE`.
const STUCK: i32 = 70;
/// Seconds.
const CRASH_WINDOW: u64 = 10 * 60;

/// Where the daemon finds and keeps its things.
pub struct Setup {
    pub lease_dir: PathBuf,
    pub owner: u32,
    pub boot: Option<String>,
    pub settings: SettingsFile,
    /// The curves of 0.4, from which the settings are made when there are none.
    pub curves: Place,
    /// How often it tries for the lease.
    pub lock_every: Duration,
    /// How long before it first tries again when it could not start.
    pub retry_first: Duration,
    /// How long when that cannot wait, and how often it looks for a killed anemo while idle.
    pub soon: Duration,
    /// How often it reads the sensors.
    pub interval: Duration,
    /// Who may control the fans besides root.
    pub user: windows::User,
    /// How often that is looked at.
    pub user_every: Duration,
    /// What the watchdog goes by.
    pulse: Arc<Pulse>,
}

impl Setup {
    pub fn system(boot: Option<String>) -> Setup {
        Setup {
            lease_dir: lease::DIR.into(),
            owner: lease::OWNER,
            boot,
            settings: SettingsFile::system(),
            curves: Place::system(),
            lock_every: LOCK_EVERY,
            retry_first: FIRST,
            soon: SOON,
            interval: GUARD_EVERY,
            user: Arc::new(|| install::Places::system().user(&install::Launchctl)),
            user_every: windows::USER_EVERY,
            pulse: Arc::default(),
        }
    }
}

/// Runs until a signal says to end. The exit status: 0 when every fan is back, or there is none
/// to control, so launchd leaves it at that; 1 when not, so launchd starts it again to go on. When
/// it hangs the watchdog ends the process, with [`STUCK`].
pub async fn serve<S, O>(setup: Setup, open: O) -> u8
where
    S: SmcIo + Send + 'static,
    O: Fn() -> Result<S, SmcError> + Clone + Send + 'static,
{
    let signals = [SignalKind::terminate(), SignalKind::interrupt(), SignalKind::hangup(), SignalKind::quit()];
    let [Ok(mut terminate), Ok(mut interrupt), Ok(mut hangup), Ok(mut quit)] = signals.map(signal) else {
        log_line("cannot be told to end: not started");
        return 1;
    };
    // Taken and ignored, so a stop cannot freeze a followed fan and its guard.
    let _stop = signal(SignalKind::from_raw(crate::signals::SIGTSTP));
    let stop = async {
        tokio::select! {
            _ = terminate.recv() => "SIGTERM",
            _ = interrupt.recv() => "SIGINT",
            _ = hangup.recv() => "SIGHUP",
            _ = quit.recv() => "SIGQUIT",
        }
    };
    let stuck = {
        let (pulse, dir, open) = (setup.pulse.clone(), setup.lease_dir.clone(), open.clone());
        let (owner, boot) = (setup.owner, setup.boot.clone());
        move || {
            // The lock is not let go before the process is gone.
            let (rescue, _lock) = watchdog::rescue(&pulse, (&dir, owner, boot), open, watchdog::RESCUE_WITHIN);
            watchdog::at_most(Duration::from_secs(1), move || {
                Files::new(&dir).hung(rescue);
                log_line(rescue.words());
            });
            std::process::exit(STUCK);
        }
    };
    if let Err(e) = watchdog::watch(setup.pulse.clone(), watchdog::LOOK_EVERY, stuck) {
        log_line(&format!("nothing would watch it: not started: {e}"));
        return 1;
    }
    let pulse = setup.pulse.clone();
    let open = move || Link::open(open.clone(), pulse.clone(), watchdog::REOPEN_AFTER, log_line);
    run(&setup, open, &mut Log::new(log_line), stop).await
}

/// The log's own file, when launchd started the daemon.
static LOG: OnceLock<Mutex<LogFile>> = OnceLock::new();

/// Has the log written to its file from now on, panics too. Until then, and without one, it goes to
/// stderr.
pub fn log_to_file() {
    match LogFile::open(Path::new(logfile::LOG)) {
        Ok(file) => {
            let _ = LOG.set(Mutex::new(file));
        }
        Err(e) => log_line(&format!("no log in {}: {e}", logfile::LOG)),
    }
    panic::set_hook(Box::new(|info| log_line(&info.to_string().replace('\n', " · "))));
}

/// One line of the log, with the time. A closed stderr is ignored.
fn log_line(text: &str) {
    let line = format!("{} anemo daemon: {text}", utc(unix_now()));
    match LOG.get() {
        Some(log) => log.lock().unwrap_or_else(PoisonError::into_inner).line(&line),
        None => {
            let _ = writeln!(io::stderr(), "{line}");
        }
    }
}

fn unix_now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// Seconds since 1970 as `2026-01-31T12:00:00Z`.
fn utc(secs: u64) -> String {
    let (days, rest) = (secs / 86_400, secs % 86_400);
    // Days to a date, in years that begin in March: the leap day is their last.
    let z = days + 719_468;
    let (era, day_of_era) = (z / 146_097, z % 146_097);
    let year_of_era = (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let shifted = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * shifted + 2) / 5 + 1;
    let month = if shifted < 10 { shifted + 3 } else { shifted - 9 };
    let year = year_of_era + era * 400 + u64::from(month <= 2);
    format!("{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z", rest / 3600, rest / 60 % 60, rest % 60)
}

/// The log: a line said twice in a row is written once.
struct Log<'a> {
    write: Box<dyn FnMut(&str) + 'a>,
    last: String,
    /// While set, what was said since is not said again.
    hushed: Option<BTreeSet<String>>,
}

impl<'a> Log<'a> {
    fn new(write: impl FnMut(&str) + 'a) -> Log<'a> {
        Log { write: Box::new(write), last: String::new(), hushed: None }
    }

    fn say(&mut self, text: impl Into<String>) {
        let text = text.into();
        let again = self.hushed.as_mut().is_some_and(|said| !said.insert(text.clone()));
        if text != self.last && !again {
            (self.write)(&text);
            self.last = text;
        }
    }

    /// What follows may come every few seconds: each line of it is said once.
    fn hush(&mut self) {
        self.hushed.get_or_insert_default();
    }

    fn unhush(&mut self) {
        self.hushed = None;
    }
}

/// How one go at it ended.
enum End {
    /// Told to end, or nothing to control. Whether every fan is back.
    Over { back: bool },
    /// It cannot go on: launchd is to start it anew.
    Broken(&'static str),
    /// It could not start, and why, in words for the log and for the windows: tried again, soon or
    /// ever later.
    Retry { why: String, told: Overruled, soon: bool },
    /// Gone through anew at once.
    Again,
    /// It is to step aside, with no fan held any more and no lease.
    Aside,
}

impl End {
    /// What waiting ended with. `back`: whether no fan is held then.
    fn woken(woken: Woken, log: &mut Log<'_>, back: impl FnOnce() -> bool) -> End {
        match woken {
            Woken::Signal(signal) => {
                log.say(format!("{signal}: ending"));
                End::Over { back: back() }
            }
            Woken::Aside => End::Aside,
            Woken::Alone | Woken::Set | Woken::Reread | Woken::Asked(_) => End::Again,
        }
    }

    fn later(told: Overruled, why: impl Into<String>) -> End {
        End::Retry { why: why.into(), told, soon: false }
    }
}

/// What one go leaves for the next.
#[derive(Default)]
struct Past {
    /// How many times a fan it is to follow did not read.
    unread: u32,
    /// A fan was stuck, and has gone back just now: none is taken at once.
    was_stuck: bool,
}

/// Whether a killed anemo left its mark: there is one, and nobody has the lock. The lock is only
/// tried for when there is a mark, which a starting anemo makes after it has the lock, so this is
/// never in its way.
fn left_behind(setup: &Setup) -> bool {
    marked(setup) && !matches!(Lease::acquire(&setup.lease_dir, setup.owner, setup.boot.clone()), Err(Refused::Busy))
}

/// The same, for the last time, as the daemon ends: whether there is none.
fn none_left(setup: &Setup) -> bool {
    !left_behind(setup) || !marked(setup)
}

fn marked(setup: &Setup) -> bool {
    setup.lease_dir.join(lease::MARKER).exists()
}

/// What the daemon is woken by, whatever it waits for.
struct Wake<'a, F> {
    signal: Pin<&'a mut F>,
    windows: Windows,
    /// What their requests change.
    keep: Keep,
    asks: mpsc::UnboundedReceiver<Ask>,
    /// The anemo it is to be aside for.
    clients: BTreeSet<u64>,
    /// Those that wait to hear that it is.
    waiting: Vec<std_mpsc::Sender<()>>,
    /// A request had it try before its time.
    early: bool,
}

enum Woken {
    /// A signal says to end.
    Signal(&'static str),
    /// It is to step aside.
    Aside,
    /// The last anemo it was aside for is gone.
    Alone,
    /// A request, to be answered.
    Asked(wire::Ask),
    /// One was carried out, after which it is not to wait any longer.
    Set,
    /// Settings that did not read were tried again.
    Reread,
}

/// Which requests end a wait. Every one is carried out.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Until {
    /// None: how the fans are set is looked at after it.
    Over,
    /// One that changes something, after which a fan is to be held.
    Set,
    /// One for a fan to be held, for one try at once.
    Retry,
}

impl<F: Future<Output = &'static str>> Wake<'_, F> {
    /// The next thing that wakes it. When this is dropped before, nothing is lost.
    async fn next(&mut self, log: &mut Log<'_>) -> Woken {
        loop {
            let (save_at, next_at) = (self.keep.save_at(), self.keep.next_at());
            let ask = tokio::select! {
                signal = self.signal.as_mut() => return Woken::Signal(signal),
                Some(ask) = self.asks.recv() => ask,
                ask = self.windows.next(next_at, &self.keep, log) => return Woken::Asked(ask),
                () = at(self.keep.reread_at()) => {
                    self.keep.reread(log);
                    self.windows.show(&self.keep);
                    return Woken::Reread;
                }
                () = at(save_at) => {
                    self.keep.save(log);
                    continue;
                }
            };
            match ask {
                Ask::Aside { client, done } => {
                    self.clients.insert(client);
                    self.waiting.push(done);
                    return Woken::Aside;
                }
                Ask::Gone { client } => {
                    if self.clients.remove(&client) && self.clients.is_empty() {
                        return Woken::Alone;
                    }
                }
            }
        }
    }

    /// The same, when it comes within `wait`. That an anemo is gone again is no news here: it was
    /// not stepped aside for. Nor is a request, which is carried out, but for those of `until`.
    async fn within(&mut self, wait: Duration, end: Until, log: &mut Log<'_>) -> Option<Woken> {
        let until = tokio::time::Instant::now() + wait;
        loop {
            match tokio::time::timeout_at(until, self.next(log)).await {
                Ok(Woken::Alone) => {}
                Ok(Woken::Reread) => {
                    if end == Until::Set && self.keep.read_since() && self.keep.wants_any() {
                        return Some(Woken::Set);
                    }
                }
                Ok(Woken::Asked(ask)) => {
                    let (change, tries) = self.answer(&ask, end, log);
                    let read = self.keep.read_since();
                    if end == Until::Set && read && self.keep.wants_any() {
                        return Some(Woken::Set);
                    }
                    let ends = match end {
                        Until::Over => false,
                        Until::Set => change.is_some_and(|change| change != Change::Nothing) && self.keep.wants_any(),
                        Until::Retry => tries,
                    };
                    if ends {
                        return Some(Woken::Set);
                    }
                }
                woken => return woken.ok(),
            }
        }
    }

    /// Carries out a request while no fan is held, and answers it. What it did, unless it was refused,
    /// and whether it is a reason to try at once while the next try is waited for.
    fn answer(&mut self, ask: &wire::Ask, end: Until, log: &mut Log<'_>) -> (Option<Change>, bool) {
        let change = self.keep.change(&ask.request, log);
        let tries = end == Until::Retry && change.is_ok_and(|done| self.keep.try_now(&ask.request, done, log));
        self.reply(ask, change, log);
        (change.ok(), tries)
    }

    /// Answers a request, once the fans were told.
    fn reply(&mut self, ask: &wire::Ask, change: Result<Change, wire::Refusal>, log: &mut Log<'_>) {
        let late = self.keep.late();
        let change = match change {
            Ok(_) if self.keep.replaced() => Err(wire::Refusal::OthersUnread),
            Ok(Change::HandedBack) if !self.keep.handed_back(log) => Err(wire::Refusal::HandedBackNotSaved),
            Ok(_) if late => Err(wire::Refusal::NotYet),
            change => change,
        };
        self.windows.show(&self.keep);
        // It may be too late for anyone to hear.
        let _ = ask.answer.send(change.map(|_| self.keep.settings().revision()));
    }

    /// Has the windows told that no fan is held: why, when they are to be, and for how long.
    fn rest(&mut self, why: Option<Overruled>, left: Option<Duration>) {
        self.windows.rest(why, left, &self.keep);
    }

    /// Stays aside until every anemo that asked for it is gone. The signal, when one ends it.
    async fn aside(&mut self, log: &mut Log<'_>) -> Option<&'static str> {
        log.say("an anemo with a screen controls the fans: standing aside until it ends");
        self.rest(Some(Overruled::Aside), None);
        while !self.clients.is_empty() {
            for done in self.waiting.drain(..) {
                let _ = done.send(());
            }
            match self.next(log).await {
                Woken::Signal(signal) => return Some(signal),
                // Followed once it goes on.
                Woken::Asked(ask) => _ = self.answer(&ask, Until::Over, log),
                _ => {}
            }
        }
        log.say("it ended: going on");
        None
    }
}

/// Waits until then; without a time, for ever.
async fn at(then: Option<tokio::time::Instant>) {
    match then {
        Some(then) => tokio::time::sleep_until(then).await,
        None => std::future::pending().await,
    }
}

async fn run<S: SmcIo + Send + 'static>(
    setup: &Setup,
    open: impl Fn() -> Result<S, SmcError>,
    log: &mut Log<'_>,
    stop: impl Future<Output = &'static str>,
) -> u8 {
    // Before any socket: without it one of a living daemon could be replaced.
    let lock = match windows::lock(&setup.lease_dir, setup.owner) {
        Ok(Some(lock)) => Some(lock),
        Ok(None) => {
            log.say("another daemon runs: ending");
            return 1;
        }
        // Windows are told once it can be had. The fans do not depend on it.
        Err(e) => {
            log.say(format!("it cannot make sure that it is the only daemon: {e}"));
            None
        }
    };
    let (tell, asks) = mpsc::unbounded_channel();
    // One of 0.4 does not know that lock.
    let _server = match Server::start(&setup.lease_dir, setup.owner, tell.clone()) {
        Ok(server) => Some(server),
        Err(e) if e.kind() == io::ErrorKind::AddrInUse => {
            log.say("another daemon runs: ending");
            return 1;
        }
        Err(e) => {
            log.say(format!("an anemo with a screen cannot have it step aside: {e}"));
            None
        }
    };
    log.say(format!("{} started, pid {}", env!("CARGO_PKG_VERSION"), std::process::id()));
    let mut wake = Wake {
        signal: pin!(stop),
        windows: Windows::new(&setup.lease_dir, setup.owner, lock, setup.user.clone(), setup.user_every),
        keep: Keep::load(&setup.settings, &setup.curves, setup.owner, log),
        asks,
        clients: BTreeSet::new(),
        waiting: Vec::new(),
        early: false,
    };
    let mut files = Files::new(&setup.lease_dir);
    let mut wait = setup.retry_first;
    let mut retry_at = None;
    let mut past = Past::default();
    let hangs = files.hangs();
    let mut end = None;
    if hangs > 0 && !left_behind(setup) {
        let pause = (FIRST * 2u32.saturating_pow(hangs - 1)).min(LONGEST);
        log.say(format!("it hung {hangs} times in a row with no fan held: waiting {} s first", pause.as_secs()));
        wake.rest(Some(Overruled::Hung), Some(pause));
        end = watch(setup, log, &mut wake, Some(pause), Until::Over).await;
    }
    let end = loop {
        let ended = match end.take() {
            Some(end) => end,
            None => go(setup, &open, log, &mut files, &mut past, &mut wake).await,
        };
        let early = std::mem::take(&mut wake.early);
        match ended {
            End::Aside => match wake.aside(log).await {
                Some(signal) => {
                    log.say(format!("{signal}: ending"));
                    break End::Over { back: none_left(setup) };
                }
                None => {
                    log.unhush();
                    past = Past::default();
                    wait = setup.retry_first;
                }
            },
            End::Again => {
                log.unhush();
                wait = setup.retry_first;
            }
            End::Retry { why, told, soon } => {
                // A fan may be held with nobody at it: that does not wait ever longer.
                let soon = soon || marked(setup);
                let pause = if soon {
                    log.hush();
                    log.say(format!("{why}: no fan is held, trying again every {} s", setup.soon.as_secs()));
                    setup.soon
                } else {
                    log.unhush();
                    let now = tokio::time::Instant::now();
                    // A try that a request caused changes nothing about when the next is due.
                    let left = retry_at.map(|at: tokio::time::Instant| at.saturating_duration_since(now));
                    let pause = left.filter(|left| early && !left.is_zero()).unwrap_or_else(|| {
                        let pause = wait;
                        wait = (wait * 2).min(LONGEST);
                        pause
                    });
                    retry_at = Some(now + pause);
                    log.say(format!("{why}: no fan is held, trying again in {} s", pause.as_secs()));
                    pause
                };
                wake.rest(Some(told), (!soon).then_some(pause));
                end = watch(setup, log, &mut wake, Some(pause), Until::Retry).await;
            }
            ended => break ended,
        }
    };
    wake.keep.save(log);
    let well = matches!(end, End::Over { back: true });
    files.end(well);
    log.say(match end {
        End::Broken(why) => why,
        _ if well => "ended, no fan is held",
        _ => "ended, but not every fan went back: the next anemo tries again, or anemo --restore",
    });
    u8::from(!well)
}

async fn go<S: SmcIo + Send + 'static, F: Future<Output = &'static str>>(
    setup: &Setup,
    open: &impl Fn() -> Result<S, SmcError>,
    log: &mut Log<'_>,
    files: &mut Files,
    past: &mut Past,
    wake: &mut Wake<'_, F>,
) -> End {
    let smc = match open() {
        Ok(smc) => smc,
        Err(e) => return End::later(Overruled::NoSmc, crate::describe(&e)),
    };
    let none = "this Mac has no fans: nothing to do";
    let count = match fan_count(&smc) {
        // With a mark there were some: it is looked into below.
        Ok(0) if !marked(setup) => {
            log.say(none);
            return End::Over { back: true };
        }
        Ok(count) => count,
        Err(e) => return End::later(Overruled::NoSmc, crate::describe(&e)),
    };
    wake.keep.count = Some(count);
    let (taken, leased) = match lease(setup, &smc, log, wake).await {
        Ok(taken) => taken,
        Err(end) => return end,
    };
    for (key, e) in &taken.stuck {
        log.say(format!("a killed anemo left {key} held, and it did not come back at once: {e}"));
    }
    // Handing back takes seconds in which a signal may have come: it is seen once this waits.
    if let Some(woken) = wake.within(Duration::from_millis(10), Until::Over, log).await {
        return End::woken(woken, log, || taken.stuck.is_empty());
    }
    // The SMC answered all along: whatever hung before is over.
    files.answered();
    let stuck = !taken.stuck.is_empty();
    if count == 0 && !stuck {
        log.say(none);
        return End::Over { back: true };
    }

    let mut wanted = wanted(wake.keep.settings());
    if wanted.is_empty() {
        log.say("no fan is to be held, and no curve is to be followed: the fans stay with the Mac");
    }
    if let Some(left) = wake.keep.left_to_wait() {
        wanted.retain(|(fan, _)| !wake.keep.waits(*fan));
        log.say(format!("fans were taken too often: those that wait are taken in {} s", left.as_secs()));
    }
    if !wanted.is_empty() && files.crashing(unix_now(), log) {
        log.say("it ended badly too often lately: no fan is held until it is started anew");
        wanted.clear();
    }
    if wanted.is_empty() && !stuck {
        past.was_stuck = false;
        files.idle(log);
        drop((taken, leased));
        return idle(setup, log, files, wake).await;
    }
    let mut sampler = match Sampler::discover(smc) {
        Ok(sampler) => sampler,
        Err(e) => return End::later(Overruled::NoSmc, crate::describe(&e)),
    };
    let now = Instant::now();
    let snapshot = sampler.sample(now);
    // What is stuck is handed back whether a temperature reads or not.
    let Some((control, lease)) = taken.control(sampler.smc(), &snapshot, now) else {
        return End::later(Overruled::NoTemperature, "no CPU temperature reads");
    };
    let controllable = control.status();
    let mut unread = Vec::new();
    wanted.retain(|(fan, _)| {
        let known = controllable.fan(*fan).is_some();
        if !known && *fan < count {
            unread.push(fan.to_string());
        } else if !known {
            log.say(format!("this Mac has no fan {fan}: how it is set is kept"));
        }
        known
    });
    // A fan the Mac says it has did not read, or not all of it. The others are not kept waiting
    // for long; without any, there is nothing better to do.
    if !unread.is_empty() && !stuck {
        let fans = unread.join(" and ");
        past.unread += 1;
        let soon = past.unread <= UNREAD_TRIES;
        if soon || wanted.is_empty() {
            return End::Retry { why: format!("fan {fans} did not read"), told: Overruled::FanUnread, soon };
        }
        log.say(format!("fan {fans} did not read: only the others follow, until it is started anew"));
        unread.clear();
    }
    if !unread.is_empty() {
        log.say(format!("fan {} did not read: looked at again once every fan went back", unread.join(" and ")));
    }
    if wanted.is_empty() && !stuck {
        past.was_stuck = false;
        files.idle(log);
        drop((lease, leased));
        return idle(setup, log, files, wake).await;
    }
    let control = control.unattended().keeping_at_max(files.at_max);
    let device = Device::new(sampler, Some(control), Some(lease));
    log.unhush();
    let from = Instant::now() + if std::mem::take(&mut past.was_stuck) { FIRST } else { Duration::ZERO };
    let plan = Plan { wanted, from, until_back: !unread.is_empty() };
    match follow(device, setup, plan, log, files, wake).await {
        // What was stuck is back, or every fan is the Mac's since.
        None if !wake.keep.wants_now() || files.crashed() => {
            drop(leased);
            idle(setup, log, files, wake).await
        }
        None => {
            past.was_stuck = true;
            End::Again
        }
        Some(end) => end,
    }
}

/// Takes the lease, waiting for as long as another anemo has it, and hands back what a killed one
/// left held.
async fn lease<S: SmcIo, F: Future<Output = &'static str>>(
    setup: &Setup,
    smc: &S,
    log: &mut Log<'_>,
    wake: &mut Wake<'_, F>,
) -> Result<(Taken, Leased), End> {
    let mut waiting = false;
    loop {
        let mut leased = None;
        // Called with the lock, before the first write.
        let found = |lease: &Lease| {
            leased = setup.pulse.lease(lease).ok();
            log.say("a killed anemo left its mark: handing the fans back first");
        };
        match Lease::take(smc, &setup.lease_dir, setup.owner, setup.boot.clone(), found) {
            Ok(taken) => {
                let known = leased.map_or_else(|| setup.pulse.lease(&taken.lease), Ok);
                return match known {
                    Ok(leased) => Ok((taken, leased)),
                    Err(e) => Err(End::later(Overruled::Trouble, format!("the control lease cannot be kept: {e}"))),
                };
            }
            Err(Refused::Unusable(e)) => {
                return Err(End::later(Overruled::Trouble, format!("the control lease cannot be taken: {e}")));
            }
            Err(Refused::Busy) if !waiting => {
                waiting = true;
                log.say("another anemo controls the fans: waiting until it ends");
                wake.rest(Some(Overruled::Aside), None);
            }
            Err(Refused::Busy) => {}
        }
        if let Some(woken) = wake.within(setup.lock_every, Until::Over, log).await {
            return Err(End::woken(woken, log, || none_left(setup)));
        }
    }
}

/// The fans to be held, and how.
fn wanted(settings: &Settings) -> Vec<(u8, Want)> {
    settings.fans().filter_map(|(index, fan)| Some((index, want(fan)?))).collect()
}

/// How a fan is to be held, `None` when it is the Mac's.
fn want(fan: &FanState) -> Option<Want> {
    match fan.setting {
        Setting::Mac => None,
        Setting::Fixed(rpm) => Some(Want::Speed(rpm.get())),
        Setting::Custom => Some(Want::Curve(fan.curve.clone())),
    }
}

/// No fan to hold, and no lease held: a request that changes that is waited for, or the end of the
/// time for which the Mac has them, and a killed anemo's mark looked for, whose fans nobody else may
/// hand back.
async fn idle<F: Future<Output = &'static str>>(
    setup: &Setup,
    log: &mut Log<'_>,
    files: &Files,
    wake: &mut Wake<'_, F>,
) -> End {
    log.say("idle");
    let left = wake.keep.left_to_wait();
    let why = left.filter(|_| wake.keep.wants_any()).map(|_| Overruled::TakenTooOften);
    wake.rest(why.or(files.crashed().then_some(Overruled::Crashed)), left);
    let end = if left.is_none() && !files.crashed() { Until::Set } else { Until::Over };
    watch(setup, log, wake, left, end).await.unwrap_or(End::Again)
}

/// Waits for the signal, whose end this is then, for as long as `pause` when there is one; or
/// until a killed anemo's mark is found, which cuts that short, or a request as `end` says.
async fn watch<F: Future<Output = &'static str>>(
    setup: &Setup,
    log: &mut Log<'_>,
    wake: &mut Wake<'_, F>,
    pause: Option<Duration>,
    end: Until,
) -> Option<End> {
    let began = tokio::time::Instant::now();
    loop {
        let left = pause.map_or(setup.soon, |pause| pause.saturating_sub(began.elapsed()));
        if let Some(woken) = wake.within(left.min(setup.soon), end, log).await {
            if matches!(woken, Woken::Set) && end == Until::Retry {
                wake.early = true;
                return None;
            }
            return Some(End::woken(woken, log, || none_left(setup)));
        }
        if pause.is_some_and(|pause| began.elapsed() >= pause) || left_behind(setup) {
            return None;
        }
    }
}

/// The device thread. However this goes, a panic too, the thread is told to hand the fans back
/// and waited for.
struct Running {
    commands: std_mpsc::Sender<Command>,
    thread: Option<JoinHandle<bool>>,
    pulse: Arc<Pulse>,
}

impl Running {
    fn start<S: SmcIo + Send + 'static>(
        device: Device<S>,
        interval: Duration,
        pulse: Arc<Pulse>,
    ) -> io::Result<(Running, mpsc::Receiver<Message>)> {
        let (out, messages) = mpsc::channel(8);
        let (commands, inbox) = std_mpsc::channel();
        let thread = thread::Builder::new().name("device".into()).spawn(move || device.run(interval, inbox, out))?;
        pulse.session(true);
        Ok((Running { commands, thread: Some(thread), pulse }, messages))
    }

    /// Ends the thread. Whether every fan is back.
    fn end(&mut self) -> bool {
        let _ = self.commands.send(Command::Quit);
        let back = self.thread.take().is_none_or(|thread| thread.join().unwrap_or(false));
        self.pulse.session(false);
        back
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        self.end();
    }
}

/// What a session begins with.
struct Plan {
    wanted: Vec<(u8, Want)>,
    /// From when.
    from: Instant,
    /// Only until what was stuck is back: then it is gone through anew, for a fan that did not read.
    until_back: bool,
}

/// The device thread, and what it was told.
struct Session {
    running: Running,
    messages: mpsc::Receiver<Message>,
    refollow: Refollow,
    /// The settings it goes by.
    told: Settings,
    /// When it was last told of a speed.
    told_at: Option<tokio::time::Instant>,
}

impl Session {
    fn send(&self, request: Request) {
        let _ = self.running.commands.send(Command::Control(request));
    }

    /// Has the fans run as they are set now, where that is not what they were told before.
    fn tell(&mut self, keep: &mut Keep) {
        // By the clock of the scheduler.
        let later = keep.left_to_wait().map(|left| Instant::now() + left);
        let settings = keep.settings();
        let mut news: Vec<(u8, &FanState)> =
            settings.fans().filter(|(index, fan)| self.told.fan(*index) != **fan).collect();
        // Those to be held first: with one of them, one that is not may only go along.
        news.sort_by_key(|(_, fan)| fan.setting == Setting::Mac);
        for (index, fan) in news {
            let old = self.told.fan(index);
            if fan.curve != old.curve {
                self.send(Request::Curve { fan: index, curve: fan.curve.clone() });
            }
            let want = want(fan);
            if want != self::want(&old)
                && let Some(request) =
                    self.refollow.set(index, want, later.filter(|_| keep.waits(index)), Instant::now())
            {
                self.send(request);
            }
        }
        self.told = settings.clone();
    }

    /// Has the windows told how the fans are. `snapshot` is the reading that came with the status.
    fn show<F>(&self, status: &ControlStatus, snapshot: Option<&Snapshot>, wake: &mut Wake<'_, F>, files: &Files) {
        let held = status.fans.iter().any(|(_, state)| state.owned());
        let why = match status.guard {
            Some(Guard::Hot(_)) => Some(Overruled::Hot),
            _ if status.kept_at_max => Some(Overruled::HotAgain),
            _ if !held && wake.keep.wants_any() && !wake.keep.wants_now() => Some(Overruled::TakenTooOften),
            _ if files.crashed() => Some(Overruled::Crashed),
            _ if self.refollow.blind() && wake.keep.wants_any() => Some(Overruled::NoTemperature),
            _ => None,
        };
        let now = Instant::now();
        let manual = snapshot.map(|snapshot| move |fan| reads_manual(snapshot, fan));
        let manual = manual.as_ref().map(|manual| manual as &dyn Fn(u8) -> bool);
        wake.windows.saw(status, manual, &|fan| self.refollow.again(fan, now), why, &wake.keep);
    }

    /// Ends it. Whether every fan is back.
    fn end(&mut self, files: &mut Files, log: &mut Log<'_>) -> bool {
        let back = self.running.end();
        // What it said last counts still.
        while let Ok(message) = self.messages.try_recv() {
            if let Message::Sample { control: Some(status), .. } | Message::Control(status) = message {
                files.keep_at_max(&status, log);
            }
        }
        back
    }
}

/// Has the fans run as they are set, and as requests change that, until told to end. `None` once
/// there is nothing to do any more: no fan is to be held that can be, and none is; or, when it is
/// only until then, what was stuck is back.
async fn follow<S: SmcIo + Send + 'static, F: Future<Output = &'static str>>(
    device: Device<S>,
    setup: &Setup,
    plan: Plan,
    log: &mut Log<'_>,
    files: &mut Files,
    wake: &mut Wake<'_, F>,
) -> Option<End> {
    // It only hands back what is stuck. A request is followed after that.
    let only_back = plan.wanted.is_empty();
    let mut told = Told::default();
    let (running, messages) = match Running::start(device, setup.interval, setup.pulse.clone()) {
        Ok(started) => started,
        Err(e) => return Some(End::later(Overruled::Trouble, format!("cannot start the device thread: {e}"))),
    };
    let mut refollow = Refollow::new(plan.wanted, plan.from);
    if let Some(left) = wake.keep.left_to_wait().filter(|_| !only_back) {
        let later = Instant::now() + left;
        for (fan, its) in wake.keep.settings().fans().filter(|(fan, _)| wake.keep.waits(*fan)) {
            refollow.set(fan, want(its), Some(later), Instant::now());
        }
    }
    let mut session = Session { running, messages, refollow, told: wake.keep.settings().clone(), told_at: None };
    // What those not on their curves go by when they go along with another.
    for (fan, its) in wake.keep.settings().fans().filter(|(_, its)| its.setting != Setting::Custom) {
        session.send(Request::Curve { fan, curve: its.curve.clone() });
    }
    // When a speed that came soon after another is to be told.
    let mut tell_at = None;
    loop {
        let message = tokio::select! {
            woken = wake.next(log) => match woken {
                Woken::Signal(signal) => {
                    log.say(format!("{signal}: handing the fans back"));
                    return Some(End::Over { back: session.end(files, log) });
                }
                Woken::Aside => {
                    files.status("aside", None, log);
                    // What does not go back is the other's to go on with, which finds the marker.
                    session.end(files, log);
                    return Some(End::Aside);
                }
                Woken::Asked(ask) if only_back => {
                    wake.answer(&ask, Until::Over, log);
                    continue;
                }
                Woken::Asked(ask) => {
                    let change = wake.keep.change(&ask.request, log);
                    // A fan that failed is tried for at once when its mode is set, if only anew.
                    let lost: Vec<u8> = match &ask.request {
                        wire::Request::Set { fan, .. } => vec![*fan],
                        wire::Request::Import(curves) => curves.fans.keys().copied().collect(),
                        wire::Request::AllMac => Vec::new(),
                    };
                    let mut lost: Vec<u8> = lost.into_iter().filter(|fan| session.refollow.lost(*fan)).collect();
                    if lost.is_empty() || !change.is_ok_and(|change| wake.keep.try_now(&ask.request, change, log)) {
                        lost.clear();
                    }
                    let now = tokio::time::Instant::now();
                    let next = session.told_at.map_or(now, |then| then + DRAG_EVERY);
                    match change {
                        Ok(Change::Speeds) if now < next => tell_at = Some(next),
                        Ok(Change::Speeds | Change::HandedBack | Change::Taken | Change::More) => {
                            session.tell(&mut wake.keep);
                            (session.told_at, tell_at) = (Some(now), None);
                        }
                        Ok(Change::Nothing) | Err(_) => {}
                    }
                    for fan in lost {
                        if let Some(request) = session.refollow.try_now(fan, Instant::now()) {
                            session.send(request);
                        }
                    }
                    wake.reply(&ask, change, log);
                    continue;
                }
                Woken::Alone | Woken::Set | Woken::Reread => continue,
            },
            () = at(tell_at) => {
                session.tell(&mut wake.keep);
                (session.told_at, tell_at) = (tell_at, None);
                continue;
            }
            message = session.messages.recv() => message,
        };
        match message {
            None => {
                session.end(files, log);
                return Some(End::Broken("the device thread stopped: ending, to be started anew"));
            }
            Some(Message::Sample { snapshot, control: Some(status), .. }) => {
                files.keep_at_max(&status, log);
                let news = told.news(&status, &snapshot, log);
                if told.speeds(&status, wake.keep.settings()) || news {
                    files.status("running", Some(&told), log);
                }
                let held = status.unlock_not_back || status.fans.iter().any(|(_, state)| state.owned());
                let over = if plan.until_back {
                    !told.stuck
                } else {
                    !held && !session.refollow.any(&status, |fan| wake.keep.waits(fan))
                };
                if over {
                    files.idle(log);
                    return if session.end(files, log) { None } else { Some(End::Over { back: false }) };
                }
                for request in session.refollow.due(&status, &snapshot, Instant::now()) {
                    session.send(request);
                }
                session.show(&status, Some(&snapshot), wake, files);
            }
            Some(Message::Control(status)) => {
                files.keep_at_max(&status, log);
                session.show(&status, None, wake, files);
            }
            Some(Message::Refused(why)) => log.say(why),
            Some(_) => {}
        }
    }
}

/// What was last said of each fan and of the guard, so only news is.
#[derive(Default)]
struct Told {
    fans: BTreeMap<u8, String>,
    /// The speed of each fan that is held at one, and since when, for the file: a drag is no news.
    speeds: BTreeMap<u8, String>,
    hot: bool,
    /// A fan, or the unlock, has not gone back.
    stuck: bool,
}

impl Told {
    /// Logs what changed. Whether anything did.
    fn news(&mut self, status: &ControlStatus, snapshot: &Snapshot, log: &mut Log<'_>) -> bool {
        let mut news = false;
        for &(fan, state) in &status.fans {
            let manual = reads_manual(snapshot, fan);
            let words = words(state, manual, status.with(fan), status.unlocked);
            if self.fans.get(&fan).is_none_or(|last| *last != words) {
                log.say(format!("fan {fan}: {words}"));
                self.fans.insert(fan, words);
                news = true;
            }
        }
        let hot = matches!(status.guard, Some(Guard::Hot(_)));
        if hot != self.hot {
            log.say(if hot {
                "hot: the fans go to their maximum"
            } else {
                "cooler: the fans go back to their curves and speeds"
            });
            self.hot = hot;
            news = true;
        }
        self.stuck = status.unlock_not_back || status.fans.iter().any(|(_, f)| *f == FanControl::NotBack);
        news
    }
}

impl Told {
    /// Takes note of the speeds the fans are held at. Whether any changed.
    fn speeds(&mut self, status: &ControlStatus, settings: &Settings) -> bool {
        let speeds = status.fixed.iter().filter_map(|(index, rpm)| {
            let since = settings.fan(*index).since.map(|then| format!(", set {}", utc(then))).unwrap_or_default();
            matches!(status.fan(*index), Some(FanControl::Held { .. })).then(|| (*index, format!("{rpm} rpm{since}")))
        });
        let speeds = speeds.collect();
        let changed = speeds != self.speeds;
        self.speeds = speeds;
        changed
    }
}

fn reads_manual(snapshot: &Snapshot, fan: u8) -> bool {
    snapshot.fans.iter().any(|f| f.index == fan && f.mode == Some(FanMode::Manual))
}

/// How a fan runs, without its speed, which changes all the time. `along` is the fan it goes along
/// with, when it does; while the Mac `runs_none`, one that nobody holds is not with it.
fn words(state: FanControl, manual: bool, along: Option<u8>, runs_none: bool) -> String {
    let along = along.map(|other| format!(", along with fan {other}")).unwrap_or_default();
    let nobodys = if runs_none { AT_ITS_MINIMUM } else { WITH_THE_MAC };
    match state {
        state if manual && !state.owned() => ELSEWHERE.into(),
        FanControl::System | FanControl::Failed(ControlError::Busy) => nobodys.into(),
        FanControl::Taking { .. } => format!("being taken{along}"),
        FanControl::Held { .. } => "held at its speed".into(),
        FanControl::Following { .. } => format!("following its curve{along}"),
        FanControl::NotBack => format!("{NOT_BACK}: set to its maximum, tried again every second"),
        FanControl::Failed(e) => format!("{nobodys}: {}", control_error(e)),
    }
}

/// `status.toml`: what the daemon does, for anyone to read.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Status {
    pub version: String,
    pub pid: u32,
    /// `running`; `idle`: no fan is to be held; [`CRASHED`]; or `aside`, for an anemo with a screen.
    pub state: String,
    /// A CPU or GPU sensor is too hot, and every held fan at its maximum.
    pub hot: bool,
    /// How each fan runs, in words.
    pub fans: BTreeMap<String, String>,
}

impl Status {
    /// What the daemon says, when it is one of the `alive` processes: a killed one left its file.
    pub fn read(dir: &Path, owner: u32, alive: &[u32]) -> Option<Status> {
        let meta = fs::symlink_metadata(dir).ok()?;
        lease::check(dir, meta.is_dir(), &meta, owner).ok()?;
        let text = system_curves::read_trusted(&dir.join(STATUS), owner).ok()??;
        toml::from_str::<Status>(&text).ok().filter(|status| alive.contains(&status.pid))
    }

    /// The fans it has, or is taking or handing back.
    pub fn has(&self) -> Daemons {
        let fans = |its: fn(&str) -> bool| {
            self.fans.iter().filter(|(_, how)| its(how)).filter_map(|(fan, _)| fan.parse().ok()).collect()
        };
        Daemons {
            follows: fans(|how| {
                ![ELSEWHERE, WITH_THE_MAC, AT_ITS_MINIMUM, NOT_BACK].iter().any(|w| how.starts_with(w))
            }),
            stuck: fans(|how| how.starts_with(NOT_BACK)),
            hot: self.hot,
        }
    }
}

const STATUS: &str = "status.toml";
/// The state of one that ended badly too often lately, and follows nothing until it is started anew.
pub const CRASHED: &str = "crashed";
/// Not with the Mac, which runs no fan while one is held.
const AT_ITS_MINIMUM: &str = "at its minimum, while another is held";
const ELSEWHERE: &str = "held elsewhere, left alone";
const NOT_BACK: &str = "did not go back";
const WITH_THE_MAC: &str = "with the Mac";

/// The daemon's own files, in the lease's folder, which the lease has checked by then.
struct Files {
    status: PathBuf,
    starts: PathBuf,
    hangs: PathBuf,
    at_max_file: PathBuf,
    /// A fan held at a speed is to stay at its maximum, or was to when that was last known.
    at_max: bool,
    /// When to have the file say so too, when it does not.
    at_max_note: Option<tokio::time::Instant>,
    /// It wrote its status.
    said: bool,
    /// It counted its start, and whether there were too many.
    counted: Option<bool>,
}

impl Files {
    fn new(dir: &Path) -> Files {
        let at_max_file = dir.join("at-max");
        Files {
            at_max: at_max_file.exists(),
            at_max_file,
            at_max_note: None,
            status: dir.join(STATUS),
            starts: dir.join("starts"),
            hangs: dir.join("hangs"),
            said: false,
            counted: None,
        }
    }

    fn status(&mut self, state: &str, told: Option<&Told>, log: &mut Log<'_>) {
        let words = |told: &Told, fan: &u8, words: &String| match told.speeds.get(fan) {
            Some(speed) => format!("{words}: {speed}"),
            None => words.clone(),
        };
        let fans = told.map(|t| t.fans.iter().map(|(i, its)| (i.to_string(), words(t, i, its))).collect());
        let file = Status {
            version: env!("CARGO_PKG_VERSION").into(),
            pid: std::process::id(),
            state: state.into(),
            hot: told.is_some_and(|t| t.hot),
            fans: fans.unwrap_or_default(),
        };
        let written = toml::to_string(&file).map_err(io::Error::other);
        match written.and_then(|text| config::write_file(&self.status, &text)) {
            Ok(()) => self.said = true,
            Err(e) => log.say(format!("cannot write {}: {e}", self.status.display())),
        }
    }

    /// It holds no fan: there is none to, or it ended badly too often.
    fn idle(&mut self, log: &mut Log<'_>) {
        self.status(if self.crashed() { CRASHED } else { "idle" }, None, log);
    }

    /// It ended badly too often, and holds no fan until it is started anew.
    fn crashed(&self) -> bool {
        self.counted == Some(true)
    }

    /// Notes whether a fan held at a speed is to stay at its maximum, for the next controller, and the
    /// next daemon: else a speed that is too low for what the Mac does is held anew each time. The
    /// status only tells while such a fan is held. Until then it is as it was.
    fn keep_at_max(&mut self, status: &ControlStatus, log: &mut Log<'_>) {
        let now = tokio::time::Instant::now();
        if !status.fixed.is_empty() && status.kept_at_max != self.at_max {
            (self.at_max, self.at_max_note) = (status.kept_at_max, Some(now));
            log.say(if self.at_max {
                "it got too hot again and again: a fan held at a speed stays at its maximum until it was cool"
            } else {
                "it was cool for long: the fans go back to their speeds"
            });
        }
        if self.at_max_note.is_none_or(|at| now < at) {
            return;
        }
        let noted = if self.at_max {
            config::write_file(&self.at_max_file, "")
        } else {
            fs::remove_file(&self.at_max_file)
                .or_else(|e| if e.kind() == io::ErrorKind::NotFound { Ok(()) } else { Err(e) })
        };
        self.at_max_note = noted.is_err().then_some(now + NOTE_AGAIN);
        if let Err(e) = noted {
            log.say(format!("cannot note that in {}: {e}", self.at_max_file.display()));
        }
    }

    /// Counts this start, once, as one that did not end well, which [`end`](Self::end) takes back.
    /// Whether there were too many lately.
    fn crashing(&mut self, now: u64, log: &mut Log<'_>) -> bool {
        if let Some(crashing) = self.counted {
            return crashing;
        }
        let before = fs::read_to_string(&self.starts).unwrap_or_default();
        // One in the future is from before the clock was set back: it tells nothing.
        let mut starts: Vec<u64> = before
            .lines()
            .filter_map(|line| line.parse().ok())
            .filter(|then| *then <= now && now - then < CRASH_WINDOW)
            .collect();
        let crashing = starts.len() >= MAX_CRASHES;
        starts.push(now);
        let text: String = starts.iter().map(|then| format!("{then}\n")).collect();
        if let Err(e) = config::write_file(&self.starts, &text) {
            log.say(format!("cannot write {}: {e}", self.starts.display()));
        }
        self.counted = Some(crashing);
        crashing
    }

    /// How many times in a row it hung with no fan held.
    fn hangs(&self) -> u32 {
        fs::read_to_string(&self.hangs).ok().and_then(|text| text.trim().parse().ok()).unwrap_or(0)
    }

    /// It hung, and is about to end. Counted only when that left no fan held: then it waits ever
    /// longer before it tries again. With a fan held it must try again at once, however often.
    fn hung(&self, rescue: Rescue) {
        if matches!(rescue, Rescue::NoneHeld | Rescue::Others) {
            let _ = config::write_file(&self.hangs, &format!("{}\n", self.hangs().saturating_add(1)));
        }
    }

    /// The SMC answers.
    fn answered(&self) {
        let _ = fs::remove_file(&self.hangs);
    }

    /// The daemon ends: `well`, its starts are forgotten.
    fn end(&self, well: bool) {
        if self.said {
            let _ = fs::remove_file(&self.status);
        }
        if well {
            self.answered();
        }
        if well && self.counted.is_some() {
            let _ = fs::remove_file(&self.starts);
        }
    }
}
