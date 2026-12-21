//! `anemo daemon run`: follows root's curves (`system_curves`) without a screen, for launchd.
//!
//! It takes the control lease as any anemo does, so only one writes the SMC: while another has
//! it, the daemon waits. A killed anemo's fans, its own of last time among them, are handed back
//! first. With nothing to follow it lets the lease go and sits idle. It controls the fans with
//! the same device thread as the screen, with two differences: when no temperature reads, the
//! fans go back to the Mac rather than to their maximum, and a fan that stopped following is
//! asked for again later (`refollow`).
//!
//! It keeps two files beside the lease, written only while it has it: `status.toml`, what it does,
//! for anyone to read; and `starts`, when it started and has not ended well since. After too many
//! of those in a short time it leaves the fans to the Mac.

#[cfg(test)]
mod tests;

mod refollow;

use std::collections::BTreeMap;
use std::fs;
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::pin::{Pin, pin};
use std::sync::mpsc as std_mpsc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anemo_core::control::{BlindPolicy, ControlError, ControlStatus, FanControl, GUARD_EVERY, Guard};
use anemo_core::curve::Curve;
use anemo_core::fan::FanMode;
use anemo_core::sample::{Sampler, Snapshot, fan_count};
use anemo_core::smc::{SmcError, SmcIo};
use serde::Serialize;
use tokio::signal::unix::{SignalKind, signal};
use tokio::sync::mpsc;
use tokio::time::timeout;

use crate::app::control_error;
use crate::config;
use crate::device::{Command, Device, Message};
use crate::lease::{self, Lease, Refused, Taken};
use crate::system_curves::Place;
use refollow::{FIRST, LONGEST, Refollow};

// A panic hands the fans back by unwinding; an abort would hand nothing back.
#[cfg(not(panic = "unwind"))]
compile_error!("anemo must be built with panic = \"unwind\"");

/// How often it tries for the lease another anemo has.
const LOCK_EVERY: Duration = Duration::from_secs(5);
/// This many starts that did not end well, within [`CRASH_WINDOW`], and it stops following.
const MAX_CRASHES: usize = 5;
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
    /// How often it reads the sensors.
    pub interval: Duration,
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
            interval: GUARD_EVERY,
        }
    }
}

/// Runs until a signal says to end. The exit status: 0 when every fan is back, or there is none
/// to control, so launchd leaves it at that; 1 when not, so launchd starts it again to go on.
pub async fn serve<S: SmcIo + Send + 'static>(setup: Setup, open: impl Fn() -> Result<S, SmcError>) -> u8 {
    let signals = [SignalKind::terminate(), SignalKind::interrupt(), SignalKind::hangup(), SignalKind::quit()];
    let [Ok(mut terminate), Ok(mut interrupt), Ok(mut hangup), Ok(mut quit)] = signals.map(signal) else {
        log_line("cannot be told to end: not started");
        return 1;
    };
    // Taken and ignored, so a stop cannot freeze a followed fan and its guard.
    let _stop = signal(SignalKind::from_raw(crate::SIGTSTP));
    let stop = async {
        tokio::select! {
            _ = terminate.recv() => "SIGTERM",
            _ = interrupt.recv() => "SIGINT",
            _ = hangup.recv() => "SIGHUP",
            _ = quit.recv() => "SIGQUIT",
        }
    };
    run(&setup, open, &mut Log::new(log_line), stop).await
}

/// One line on stderr, which launchd keeps in a file, with the time. A closed one is ignored.
fn log_line(text: &str) {
    let _ = writeln!(io::stderr(), "{} anemo daemon: {text}", utc(unix_now()));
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
}

impl<'a> Log<'a> {
    fn new(write: impl FnMut(&str) + 'a) -> Log<'a> {
        Log { write: Box::new(write), last: String::new() }
    }

    fn say(&mut self, text: impl Into<String>) {
        let text = text.into();
        if text != self.last {
            (self.write)(&text);
            self.last = text;
        }
    }
}

/// How one go at it ended.
enum End {
    /// Told to end, or nothing to control. Whether every fan is back.
    Over { back: bool },
    /// It cannot go on: launchd is to start it anew.
    Broken(&'static str),
    /// It could not start, and why: tried again later.
    Retry(String),
}

type Stop<'a, F> = Pin<&'a mut F>;

/// The signal that said to end, when one does within `wait`.
async fn stops_within<F: Future<Output = &'static str>>(stop: &mut Stop<'_, F>, wait: Duration) -> Option<F::Output> {
    timeout(wait, stop.as_mut()).await.ok()
}

async fn run<S: SmcIo + Send + 'static>(
    setup: &Setup,
    open: impl Fn() -> Result<S, SmcError>,
    log: &mut Log<'_>,
    stop: impl Future<Output = &'static str>,
) -> u8 {
    let mut stop = pin!(stop);
    let mut files = Files::new(&setup.lease_dir);
    let mut wait = setup.retry_first;
    log.say(format!("{} started, pid {}", env!("CARGO_PKG_VERSION"), std::process::id()));
    let end = loop {
        match go(setup, &open, log, &mut files, &mut stop).await {
            End::Retry(why) => {
                log.say(format!("{why}: no curve is followed, trying again in {} s", wait.as_secs()));
                if let Some(signal) = stops_within(&mut stop, wait).await {
                    log.say(format!("{signal}: ending"));
                    // What a killed anemo left may not have been handed back yet.
                    break End::Over { back: !setup.lease_dir.join(lease::MARKER).exists() };
                }
                wait = (wait * 2).min(LONGEST);
            }
            end => break end,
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
    stop: &mut Stop<'_, F>,
) -> End {
    let smc = match open() {
        Ok(smc) => smc,
        Err(e) => return End::Retry(crate::describe(&e)),
    };
    match fan_count(&smc) {
        Ok(0) => {
            log.say("this Mac has no fans: nothing to do");
            return End::Over { back: true };
        }
        Ok(_) => {}
        Err(e) => return End::Retry(crate::describe(&e)),
    }
    let taken = match lease(setup, &smc, log, stop).await {
        Ok(taken) => taken,
        Err(end) => return end,
    };
    for (key, e) in &taken.stuck {
        log.say(format!("a killed anemo left {key} held, and it did not come back at once: {e}"));
    }
    // Handing back takes seconds in which a signal may have come: it is seen once this waits.
    if let Some(signal) = stops_within(stop, Duration::from_millis(10)).await {
        log.say(format!("{signal}: ending"));
        return End::Over { back: taken.stuck.is_empty() };
    }

    let mut wanted = wanted(setup, log);
    if !wanted.is_empty() && files.crashing(unix_now(), log) {
        log.say("it ended badly too often lately: no curve is followed until it is started anew");
        wanted.clear();
    }
    if wanted.is_empty() && taken.stuck.is_empty() {
        files.status("idle", None, log);
        drop(taken);
        return idle(log, stop).await;
    }
    let mut sampler = match Sampler::discover(smc) {
        Ok(sampler) => sampler,
        Err(e) => return End::Retry(crate::describe(&e)),
    };
    let now = Instant::now();
    let snapshot = sampler.sample(now);
    // What is stuck is handed back whether a temperature reads or not.
    let Some((control, lease)) = taken.control(sampler.smc(), &snapshot, now) else {
        return End::Retry("no CPU or GPU temperature reads".into());
    };
    let controllable = control.status();
    wanted.retain(|(fan, _)| {
        let known = controllable.fan(*fan).is_some();
        if !known {
            log.say(format!("fan {fan} cannot be controlled: its curve is not followed"));
        }
        known
    });
    let device = Device::new(sampler, Some(control.with_blind(BlindPolicy::Release)), Some(lease));
    follow(device, setup.interval, wanted, log, files, stop).await
}

/// Takes the lease, waiting for as long as another anemo has it, and hands back what a killed one
/// left held.
async fn lease<S: SmcIo, F: Future<Output = &'static str>>(
    setup: &Setup,
    smc: &S,
    log: &mut Log<'_>,
    stop: &mut Stop<'_, F>,
) -> Result<Taken, End> {
    let mut waiting = false;
    loop {
        let found = || log.say("a killed anemo left its mark: handing the fans back first");
        match Lease::take(smc, &setup.lease_dir, setup.owner, setup.boot.clone(), found) {
            Ok(taken) => return Ok(taken),
            Err(Refused::Unusable(e)) => return Err(End::Retry(format!("the control lease cannot be taken: {e}"))),
            Err(Refused::Busy) if !waiting => {
                waiting = true;
                log.say("another anemo controls the fans: waiting until it ends");
            }
            Err(Refused::Busy) => {}
        }
        if let Some(signal) = stops_within(stop, setup.lock_every).await {
            log.say(format!("{signal}: ending"));
            return Err(End::Over { back: true });
        }
    }
}

/// The curves to follow. Whatever is wrong with the file, there are none.
fn wanted(setup: &Setup, log: &mut Log<'_>) -> Vec<(u8, Curve)> {
    let file = setup.curves.file();
    let curves = match setup.curves.read() {
        Ok(Some(curves)) => curves,
        Ok(None) => {
            log.say(format!("there is no {}: the fans stay with the Mac", file.display()));
            return Vec::new();
        }
        Err(why) => {
            log.say(format!("the curves are not used, and the fans stay with the Mac: {why}"));
            return Vec::new();
        }
    };
    let wanted: Vec<_> = curves.fans.into_iter().filter(|(_, fan)| fan.follow).map(|(i, fan)| (i, fan.curve)).collect();
    if wanted.is_empty() {
        log.say(format!("no curve in {} is to be followed: the fans stay with the Mac", file.display()));
    }
    wanted
}

/// Nothing to follow, and no lease held: only the signal is waited for.
async fn idle<F: Future<Output = &'static str>>(log: &mut Log<'_>, stop: &mut Stop<'_, F>) -> End {
    let signal = stop.as_mut().await;
    log.say(format!("{signal}: ending"));
    End::Over { back: true }
}

/// The device thread. However this goes, a panic too, the thread is told to hand the fans back
/// and waited for.
struct Running {
    commands: std_mpsc::Sender<Command>,
    thread: Option<JoinHandle<bool>>,
}

impl Running {
    fn start<S: SmcIo + Send + 'static>(
        device: Device<S>,
        interval: Duration,
    ) -> io::Result<(Running, mpsc::Receiver<Message>)> {
        let (out, messages) = mpsc::channel(8);
        let (commands, inbox) = std_mpsc::channel();
        let thread = thread::Builder::new().name("device".into()).spawn(move || device.run(interval, inbox, out))?;
        Ok((Running { commands, thread: Some(thread) }, messages))
    }

    /// Ends the thread. Whether every fan is back.
    fn end(&mut self) -> bool {
        let _ = self.commands.send(Command::Quit);
        self.thread.take().is_none_or(|thread| thread.join().unwrap_or(false))
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        self.end();
    }
}

async fn follow<S: SmcIo + Send + 'static, F: Future<Output = &'static str>>(
    device: Device<S>,
    interval: Duration,
    wanted: Vec<(u8, Curve)>,
    log: &mut Log<'_>,
    files: &mut Files,
    stop: &mut Stop<'_, F>,
) -> End {
    let nothing = wanted.is_empty();
    let mut refollow = Refollow::new(wanted, Instant::now());
    let mut told = Told::default();
    let (mut running, mut messages) = match Running::start(device, interval) {
        Ok(started) => started,
        Err(e) => return End::Retry(format!("cannot start the device thread: {e}")),
    };
    loop {
        let message = tokio::select! {
            signal = stop.as_mut() => {
                log.say(format!("{signal}: handing the fans back"));
                return End::Over { back: running.end() };
            }
            message = messages.recv() => message,
        };
        match message {
            None => {
                running.end();
                return End::Broken("the device thread stopped: ending, to be started anew");
            }
            Some(Message::Sample { snapshot, control: Some(status), .. }) => {
                if told.news(&status, &snapshot, log) {
                    files.status("running", Some(&told), log);
                }
                if nothing && !told.stuck {
                    files.status("idle", None, log);
                    if !running.end() {
                        return End::Over { back: false };
                    }
                    return idle(log, stop).await;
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
            let words = words(state, manual);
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

/// How a fan runs, without its speed, which changes all the time.
fn words(state: FanControl, manual: bool) -> String {
    match state {
        state if manual && !state.owned() => "held elsewhere, left alone".into(),
        FanControl::System | FanControl::Failed(ControlError::Busy) => "with the Mac".into(),
        FanControl::Taking { .. } => "being taken".into(),
        FanControl::Held { .. } | FanControl::Following { .. } => "following its curve".into(),
        FanControl::NotBack => "did not go back: set to its maximum, tried again every second".into(),
        FanControl::Failed(e) => format!("with the Mac: {}", control_error(e)),
    }
}

/// `status.toml`.
#[derive(Serialize)]
struct StatusFile<'a> {
    version: &'a str,
    pid: u32,
    /// `running`, or `idle`: nothing to follow.
    state: &'a str,
    /// A CPU or GPU sensor is too hot, and every followed fan at its maximum.
    hot: bool,
    fans: BTreeMap<String, &'a str>,
}

/// The daemon's own files, in the lease's folder, which the lease has checked by then.
struct Files {
    status: PathBuf,
    starts: PathBuf,
    /// It wrote its status.
    said: bool,
    /// It counted its start, and whether there were too many.
    counted: Option<bool>,
}

impl Files {
    fn new(dir: &Path) -> Files {
        Files { status: dir.join("status.toml"), starts: dir.join("starts"), said: false, counted: None }
    }

    fn status(&mut self, state: &str, told: Option<&Told>, log: &mut Log<'_>) {
        let fans = told.map(|t| t.fans.iter().map(|(i, words)| (i.to_string(), words.as_str())).collect());
        let file = StatusFile {
            version: env!("CARGO_PKG_VERSION"),
            pid: std::process::id(),
            state,
            hot: told.is_some_and(|t| t.hot),
            fans: fans.unwrap_or_default(),
        };
        let written = toml::to_string(&file).map_err(io::Error::other);
        match written.and_then(|text| config::write_file(&self.status, &text)) {
            Ok(()) => self.said = true,
            Err(e) => log.say(format!("cannot write {}: {e}", self.status.display())),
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

    /// The daemon ends: `well`, its starts are forgotten.
    fn end(&self, well: bool) {
        if self.said {
            let _ = fs::remove_file(&self.status);
        }
        if well && self.counted.is_some() {
            let _ = fs::remove_file(&self.starts);
        }
    }
}
