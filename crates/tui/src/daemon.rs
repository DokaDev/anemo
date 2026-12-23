//! `anemo daemon run`: follows root's curves (`system_curves`) without a screen, for launchd.
//!
//! It takes the control lease as any anemo does, so only one writes the SMC: while another has
//! it, the daemon waits. A killed anemo's fans, its own of last time among them, are handed back
//! first. With nothing to follow it lets the lease go and sits idle, but for an anemo killed
//! meanwhile, whose fans it hands back. It controls the fans with
//! the same device thread as the screen, with two differences: when no temperature reads, the
//! fans go back to the Mac rather than to their maximum, and a fan that stopped following is
//! asked for again later (`refollow`).
//!
//! An anemo with a screen that starts has it step aside, and it goes on, with the curves that one
//! left it, once that is gone (`aside`).
//!
//! A thread of its own watches that it gets on (`watchdog`), and hands the fans back if it hangs.
//!
//! It keeps files beside the lease. Two are written only while it has it: `status.toml`, what it
//! does, for anyone to read; and `starts`, when it started and has not ended well since. After too
//! many of those in a short time it leaves the fans to the Mac. The third, `hangs`, counts how often
//! in a row it hung with no fan held, after which it waits before it tries again.

#[cfg(test)]
mod tests;

pub mod aside;
pub mod install;
mod logfile;
mod refollow;
// Until the daemon opens the socket.
#[allow(dead_code)]
pub mod remote;
mod watchdog;

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{self, Write as _};
use std::panic;
use std::path::{Path, PathBuf};
use std::pin::{Pin, pin};
use std::sync::{Arc, Mutex, OnceLock, PoisonError, mpsc as std_mpsc};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anemo_core::control::{BlindPolicy, ControlError, ControlStatus, FanControl, GUARD_EVERY, Guard, Request};
use anemo_core::curve::Curve;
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
use crate::system_curves::{self, Place};
use aside::{Ask, Server};
use logfile::LogFile;
use refollow::{FIRST, LONGEST, Refollow};
use watchdog::{Leased, Link, Pulse, Rescue};

// A panic hands the fans back by unwinding; an abort would hand nothing back.
#[cfg(not(panic = "unwind"))]
compile_error!("anemo must be built with panic = \"unwind\"");

/// How often it tries for the lease another anemo has.
const LOCK_EVERY: Duration = Duration::from_secs(5);
/// How often it tries again while a killed anemo's fans may be held, and looks for such while idle.
const SOON: Duration = Duration::from_secs(3);
/// How many times it tries that soon to read a fan it is to follow.
const UNREAD_TRIES: u32 = 5;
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
    pub curves: Place,
    /// How often it tries for the lease.
    pub lock_every: Duration,
    /// How long before it first tries again when it could not start.
    pub retry_first: Duration,
    /// How long when that cannot wait, and how often it looks for a killed anemo while idle.
    pub soon: Duration,
    /// How often it reads the sensors.
    pub interval: Duration,
    /// What the watchdog goes by.
    pulse: Arc<Pulse>,
}

impl Setup {
    pub fn system(boot: Option<String>) -> Setup {
        Setup {
            lease_dir: lease::DIR.into(),
            owner: lease::OWNER,
            boot,
            curves: Place::system(),
            lock_every: LOCK_EVERY,
            retry_first: FIRST,
            soon: SOON,
            interval: GUARD_EVERY,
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
    /// It could not start, and why: tried again, soon or ever later.
    Retry { why: String, soon: bool },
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
            Woken::Alone => End::Again,
        }
    }

    fn later(why: impl Into<String>) -> End {
        End::Retry { why: why.into(), soon: false }
    }
}

/// What one go leaves for the next.
#[derive(Default)]
struct Past {
    /// It found nothing to follow and idled: from then on it only hands back what others leave.
    idled: bool,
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
    asks: mpsc::UnboundedReceiver<Ask>,
    /// The anemo it is to be aside for.
    clients: BTreeSet<u64>,
    /// Those that wait to hear that it is.
    waiting: Vec<std_mpsc::Sender<()>>,
}

enum Woken {
    /// A signal says to end.
    Signal(&'static str),
    /// It is to step aside.
    Aside,
    /// The last anemo it was aside for is gone.
    Alone,
}

impl<F: Future<Output = &'static str>> Wake<'_, F> {
    /// The next thing that wakes it. When this is dropped before, nothing is lost.
    async fn next(&mut self) -> Woken {
        loop {
            let ask = tokio::select! {
                signal = self.signal.as_mut() => return Woken::Signal(signal),
                Some(ask) = self.asks.recv() => ask,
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
    /// not stepped aside for.
    async fn within(&mut self, wait: Duration) -> Option<Woken> {
        let until = tokio::time::Instant::now() + wait;
        loop {
            match tokio::time::timeout_at(until, self.next()).await {
                Ok(Woken::Alone) => {}
                woken => return woken.ok(),
            }
        }
    }

    /// Stays aside until every anemo that asked for it is gone. The signal, when one ends it.
    async fn aside(&mut self, log: &mut Log<'_>) -> Option<&'static str> {
        log.say("an anemo with a screen controls the fans: standing aside until it ends");
        while !self.clients.is_empty() {
            for done in self.waiting.drain(..) {
                let _ = done.send(());
            }
            if let Woken::Signal(signal) = self.next().await {
                return Some(signal);
            }
        }
        log.say("it ended: going on");
        None
    }
}

async fn run<S: SmcIo + Send + 'static>(
    setup: &Setup,
    open: impl Fn() -> Result<S, SmcError>,
    log: &mut Log<'_>,
    stop: impl Future<Output = &'static str>,
) -> u8 {
    let (tell, asks) = mpsc::unbounded_channel();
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
    let mut wake = Wake { signal: pin!(stop), asks, clients: BTreeSet::new(), waiting: Vec::new() };
    let mut files = Files::new(&setup.lease_dir);
    let mut wait = setup.retry_first;
    let mut past = Past::default();
    log.say(format!("{} started, pid {}", env!("CARGO_PKG_VERSION"), std::process::id()));
    let hangs = files.hangs();
    let mut end = None;
    if hangs > 0 && !left_behind(setup) {
        let pause = (FIRST * 2u32.saturating_pow(hangs - 1)).min(LONGEST);
        log.say(format!("it hung {hangs} times in a row with no fan held: waiting {} s first", pause.as_secs()));
        end = watch(setup, log, &mut wake, Some(pause)).await;
    }
    let end = loop {
        let ended = match end.take() {
            Some(end) => end,
            None => go(setup, &open, log, &mut files, &mut past, &mut wake).await,
        };
        match ended {
            End::Aside => match wake.aside(log).await {
                Some(signal) => {
                    log.say(format!("{signal}: ending"));
                    break End::Over { back: none_left(setup) };
                }
                // The curves are read anew.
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
            End::Retry { why, soon } => {
                // A fan may be held with nobody at it: that does not wait ever longer.
                let soon = soon || marked(setup);
                let pause = if soon {
                    log.hush();
                    log.say(format!("{why}: no curve is followed, trying again every {} s", setup.soon.as_secs()));
                    setup.soon
                } else {
                    log.unhush();
                    log.say(format!("{why}: no curve is followed, trying again in {} s", wait.as_secs()));
                    let pause = wait;
                    wait = (wait * 2).min(LONGEST);
                    pause
                };
                end = watch(setup, log, &mut wake, Some(pause)).await;
            }
            ended => break ended,
        }
    };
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
        Err(e) => return End::later(crate::describe(&e)),
    };
    let none = "this Mac has no fans: nothing to do";
    let count = match fan_count(&smc) {
        // With a mark there were some: it is looked into below.
        Ok(0) if !marked(setup) => {
            log.say(none);
            return End::Over { back: true };
        }
        Ok(count) => count,
        Err(e) => return End::later(crate::describe(&e)),
    };
    let (taken, leased) = match lease(setup, &smc, log, wake).await {
        Ok(taken) => taken,
        Err(end) => return end,
    };
    for (key, e) in &taken.stuck {
        log.say(format!("a killed anemo left {key} held, and it did not come back at once: {e}"));
    }
    // Handing back takes seconds in which a signal may have come: it is seen once this waits.
    if let Some(woken) = wake.within(Duration::from_millis(10)).await {
        return End::woken(woken, log, || taken.stuck.is_empty());
    }
    // The SMC answered all along: whatever hung before is over.
    files.answered();
    let stuck = !taken.stuck.is_empty();
    if count == 0 && !stuck {
        log.say(none);
        return End::Over { back: true };
    }

    let (mut wanted, others) = if past.idled { Default::default() } else { wanted(setup, log) };
    if !wanted.is_empty() && files.crashing(unix_now(), log) {
        log.say("it ended badly too often lately: no curve is followed until it is started anew");
        wanted.clear();
    }
    if wanted.is_empty() && !stuck {
        files.idle(log);
        drop((taken, leased));
        return idle(setup, log, past, wake).await;
    }
    let mut sampler = match Sampler::discover(smc) {
        Ok(sampler) => sampler,
        Err(e) => return End::later(crate::describe(&e)),
    };
    let now = Instant::now();
    let snapshot = sampler.sample(now);
    // What is stuck is handed back whether a temperature reads or not.
    let Some((control, lease)) = taken.control(sampler.smc(), &snapshot, now) else {
        return End::later("no CPU temperature reads");
    };
    let controllable = control.status();
    let mut unread = Vec::new();
    wanted.retain(|(fan, _)| {
        let known = controllable.fan(*fan).is_some();
        if !known && *fan < count {
            unread.push(fan.to_string());
        } else if !known {
            log.say(format!("this Mac has no fan {fan}: its curve is not followed"));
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
            return End::Retry { why: format!("fan {fans} did not read"), soon };
        }
        log.say(format!("fan {fans} did not read: only the others follow, until it is started anew"));
        unread.clear();
    }
    if !unread.is_empty() {
        log.say(format!("fan {} did not read: looked at again once every fan went back", unread.join(" and ")));
    }
    if wanted.is_empty() && !stuck {
        files.idle(log);
        drop((lease, leased));
        return idle(setup, log, past, wake).await;
    }
    let device = Device::new(sampler, Some(control.with_blind(BlindPolicy::Release)), Some(lease));
    log.unhush();
    let from = Instant::now() + if std::mem::take(&mut past.was_stuck) { FIRST } else { Duration::ZERO };
    let curves = Curves { wanted, others, from, until_back: !unread.is_empty() };
    match follow(device, setup, curves, log, files, wake).await {
        // What was stuck is back.
        None if unread.is_empty() => {
            drop(leased);
            idle(setup, log, past, wake).await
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
                    Err(e) => Err(End::later(format!("the control lease cannot be kept: {e}"))),
                };
            }
            Err(Refused::Unusable(e)) => return Err(End::later(format!("the control lease cannot be taken: {e}"))),
            Err(Refused::Busy) if !waiting => {
                waiting = true;
                log.say("another anemo controls the fans: waiting until it ends");
            }
            Err(Refused::Busy) => {}
        }
        if let Some(woken) = wake.within(setup.lock_every).await {
            return Err(End::woken(woken, log, || none_left(setup)));
        }
    }
}

/// The curves to follow, and those of the other fans, which they go by when they go along with one
/// that is. Whatever is wrong with the file, there are none.
fn wanted(setup: &Setup, log: &mut Log<'_>) -> (FanCurves, FanCurves) {
    let file = setup.curves.file();
    let curves = match setup.curves.read() {
        Ok(Some(curves)) => curves,
        Ok(None) => {
            log.say(format!("there is no {}: the fans stay with the Mac", file.display()));
            return Default::default();
        }
        Err(why) => {
            log.say(format!("the curves are not used, and the fans stay with the Mac: {why}"));
            return Default::default();
        }
    };
    let (wanted, others): (Vec<_>, Vec<_>) = curves.fans.into_iter().partition(|(_, fan)| fan.follow);
    if wanted.is_empty() {
        log.say(format!("no curve in {} is to be followed: the fans stay with the Mac", file.display()));
    }
    let curves = |fans: Vec<(u8, config::FanCurve)>| fans.into_iter().map(|(i, fan)| (i, fan.curve)).collect();
    (curves(wanted), curves(others))
}

/// Nothing to follow, and no lease held: the signal is waited for, and a killed anemo's mark
/// looked for, whose fans nobody else may hand back.
async fn idle<F: Future<Output = &'static str>>(
    setup: &Setup,
    log: &mut Log<'_>,
    past: &mut Past,
    wake: &mut Wake<'_, F>,
) -> End {
    past.idled = true;
    log.say("idle");
    watch(setup, log, wake, None).await.unwrap_or(End::Again)
}

/// Waits for the signal, whose end this is then, for as long as `pause` when there is one; or
/// until a killed anemo's mark is found, which cuts that short.
async fn watch<F: Future<Output = &'static str>>(
    setup: &Setup,
    log: &mut Log<'_>,
    wake: &mut Wake<'_, F>,
    pause: Option<Duration>,
) -> Option<End> {
    let began = tokio::time::Instant::now();
    loop {
        let left = pause.map_or(setup.soon, |pause| pause.saturating_sub(began.elapsed()));
        if let Some(woken) = wake.within(left.min(setup.soon)).await {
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

/// Fans by index, each with its curve.
type FanCurves = Vec<(u8, Curve)>;

/// What a session follows.
struct Curves {
    wanted: FanCurves,
    /// What the others go by when they go along with one of those.
    others: FanCurves,
    /// From when.
    from: Instant,
    /// Only until what was stuck is back: then it is gone through anew, for a fan that did not read.
    until_back: bool,
}

/// Has the fans follow until told to end. `None` once nothing is stuck any more, when there is
/// nothing to follow or only until then.
async fn follow<S: SmcIo + Send + 'static, F: Future<Output = &'static str>>(
    device: Device<S>,
    setup: &Setup,
    curves: Curves,
    log: &mut Log<'_>,
    files: &mut Files,
    wake: &mut Wake<'_, F>,
) -> Option<End> {
    let until_back = curves.until_back || curves.wanted.is_empty();
    let mut refollow = Refollow::new(curves.wanted, curves.from);
    let mut told = Told::default();
    let (mut running, mut messages) = match Running::start(device, setup.interval, setup.pulse.clone()) {
        Ok(started) => started,
        Err(e) => return Some(End::later(format!("cannot start the device thread: {e}"))),
    };
    for (fan, curve) in curves.others {
        let _ = running.commands.send(Command::Control(Request::Curve { fan, curve }));
    }
    loop {
        let message = tokio::select! {
            woken = wake.next() => match woken {
                Woken::Signal(signal) => {
                    log.say(format!("{signal}: handing the fans back"));
                    return Some(End::Over { back: running.end() });
                }
                Woken::Aside => {
                    files.status("aside", None, log);
                    // What does not go back is the other's to go on with, which finds the marker.
                    running.end();
                    return Some(End::Aside);
                }
                Woken::Alone => continue,
            },
            message = messages.recv() => message,
        };
        match message {
            None => {
                running.end();
                return Some(End::Broken("the device thread stopped: ending, to be started anew"));
            }
            Some(Message::Sample { snapshot, control: Some(status), .. }) => {
                if told.news(&status, &snapshot, log) {
                    files.status("running", Some(&told), log);
                }
                if until_back && !told.stuck {
                    files.idle(log);
                    return if running.end() { None } else { Some(End::Over { back: false }) };
                }
                for request in refollow.due(&status, &snapshot, Instant::now()) {
                    let _ = running.commands.send(Command::Control(request));
                }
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
    hot: bool,
    /// A fan, or the unlock, has not gone back.
    stuck: bool,
}

impl Told {
    /// Logs what changed. Whether anything did.
    fn news(&mut self, status: &ControlStatus, snapshot: &Snapshot, log: &mut Log<'_>) -> bool {
        let mut news = false;
        for &(fan, state) in &status.fans {
            let manual = snapshot.fans.iter().any(|f| f.index == fan && f.mode == Some(FanMode::Manual));
            let words = words(state, manual, status.with(fan), status.unlocked);
            if self.fans.get(&fan).is_none_or(|last| *last != words) {
                log.say(format!("fan {fan}: {words}"));
                self.fans.insert(fan, words);
                news = true;
            }
        }
        let hot = matches!(status.guard, Some(Guard::Hot(_)));
        if hot != self.hot {
            log.say(if hot { "hot: the fans go to their maximum" } else { "cooler: the fans follow their curves" });
            self.hot = hot;
            news = true;
        }
        self.stuck = status.unlock_not_back || status.fans.iter().any(|(_, f)| *f == FanControl::NotBack);
        news
    }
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
        FanControl::Held { .. } | FanControl::Following { .. } => format!("following its curve{along}"),
        FanControl::NotBack => format!("{NOT_BACK}: set to its maximum, tried again every second"),
        FanControl::Failed(e) => format!("{nobodys}: {}", control_error(e)),
    }
}

/// `status.toml`: what the daemon does, for anyone to read.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Status {
    pub version: String,
    pub pid: u32,
    /// `running`; `idle`: nothing to follow; [`CRASHED`]; or `aside`, for an anemo with a screen.
    pub state: String,
    /// A CPU or GPU sensor is too hot, and every followed fan at its maximum.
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
    /// It wrote its status.
    said: bool,
    /// It counted its start, and whether there were too many.
    counted: Option<bool>,
}

impl Files {
    fn new(dir: &Path) -> Files {
        Files {
            status: dir.join(STATUS),
            starts: dir.join("starts"),
            hangs: dir.join("hangs"),
            said: false,
            counted: None,
        }
    }

    fn status(&mut self, state: &str, told: Option<&Told>, log: &mut Log<'_>) {
        let fans = told.map(|t| t.fans.iter().map(|(i, words)| (i.to_string(), words.clone())).collect());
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

    /// It follows nothing: there is nothing to, or it ended badly too often.
    fn idle(&mut self, log: &mut Log<'_>) {
        self.status(if self.counted == Some(true) { CRASHED } else { "idle" }, None, log);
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
