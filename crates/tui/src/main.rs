//! anemo: fans and temperatures of your Apple Silicon Mac, in the terminal, and with root, the
//! fans held at a speed.
//!
//! The SMC belongs to the device thread (`device`), which reads it every interval and carries
//! out fan requests; the UI draws what it sends. Ending that thread hands back every fan
//! anemo holds, so the process waits for it before it ends, after a panic too, and says when
//! a fan did not come back. Nothing on the way out may panic again: a panic while panicking
//! aborts, and an abort hands nothing back. So the terminal is restored without printing, and
//! the rest is written to stderr ignoring a closed one.

#[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
compile_error!("anemo runs on Apple Silicon Macs only");

mod app;
mod cli;
mod config;
mod daemon;
mod device;
mod elevate;
mod format;
mod icons;
mod lease;
mod mode;
mod slider;
mod spin;
mod system_curves;
mod theme;
mod ui;

#[cfg(test)]
mod tests;

use std::ffi::OsString;
use std::io::{self, IsTerminal, Write};
use std::mem::ManuallyDrop;
use std::panic::{self, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::{Arc, mpsc as std_mpsc};
use std::time::{Duration, Instant};

use anemo_core::control::{Controller, Request};
use anemo_core::sample::{Sampler, Snapshot};
use anemo_core::smc::{AppleSmc, SmcError, SmcIo};
use anemo_core::system::{self, Machine};
use crossterm::cursor::Show;
use crossterm::event::{Event, EventStream, KeyEventKind};
use crossterm::execute;
use crossterm::terminal::{EnterAlternateScreen, enable_raw_mode};
use futures_util::StreamExt;
use ratatui::backend::CrosstermBackend;
use ratatui::{DefaultTerminal, Terminal};
use tokio::signal::unix::{SignalKind, signal};
use tokio::sync::mpsc;
use tokio::time::{self, MissedTickBehavior};

use crate::app::{App, ReadOnly};
use crate::cli::Parsed;
use crate::config::Curves;
use crate::daemon::aside::{self, Link};
use crate::device::{Command, Device, Message};
use crate::elevate::{Screen, Step, Want};
use crate::icons::Icons;
use crate::lease::{Lease, Refused, Taken};
use crate::system_curves::Place;
use crate::theme::Theme;

/// SIGCONT on macOS: the process was stopped and goes on, so the screen needs drawing again.
const SIGCONT: i32 = 19;
/// SIGTSTP on macOS: taken and ignored, so a stop cannot freeze a held fan and its guard.
const SIGTSTP: i32 = 18;
/// The fan app anemo would fight over the fans with.
const OTHER_FAN_APP: &str = "Macs Fan Control";
/// How many times the sensors are read for the first reading while no CPU sensor reads, and how
/// long between.
const FIRST_TRIES: u32 = 5;
const FIRST_AGAIN: Duration = Duration::from_millis(250);
/// How long anemo counts as starting while it waits for the lease: the daemon, or another anemo,
/// takes up to about 13 s to hand back the fans of a killed one.
const STARTING: Duration = Duration::from_secs(15);
/// How often anemo looks whether another anemo runs, while a fan is held elsewhere.
const OTHER_ANEMO_EVERY: Duration = Duration::from_secs(3);

fn main() -> ExitCode {
    install_panic_hook();
    let Started { asked, args, parsed, curves, screen } = started(std::env::args_os().skip(1).collect());
    let step = |want, fans| elevate::step(want, system::is_root(), asked, fans, io::stdin().is_terminal());
    let opts = match parsed {
        Parsed::Run(opts) => opts,
        Parsed::Restore => {
            return match step(Want::Restore, true) {
                Step::Go => restore(),
                step => ask_or_say(step, "handing the fans back", &args),
            };
        }
        Parsed::Daemon => return daemon(system::is_root()),
        Parsed::CurvesRead(path) => return curves_read(&path),
        Parsed::CurvesWrite(path) => return curves_write(&path),
        Parsed::Exit(text) => {
            let _ = writeln!(io::stdout(), "{text}");
            return ExitCode::SUCCESS;
        }
        Parsed::Fail(why) => {
            say(format!("{why}\n\n{}", cli::USAGE));
            return ExitCode::from(2);
        }
    };
    if !io::stdout().is_terminal() {
        say("it draws a full-screen view, and its output is not a terminal");
        return ExitCode::from(2);
    }
    let mut sampler = match AppleSmc::open().and_then(Sampler::discover) {
        Ok(sampler) => sampler,
        Err(e) => {
            say(describe(&e));
            return ExitCode::FAILURE;
        }
    };
    // An SMC that does not open ended anemo above, before any password: root would not open it.
    let has_fans = !sampler.read_fans().is_empty();
    let allowed = match allowed(&opts, |want| step(want, has_fans)) {
        Ok(allowed) => allowed,
        Err(step) => return ask_or_say(step, "controlling the fans", &args),
    };
    let boot = if allowed.is_ok() { system::boot_session() } else { None };
    // The daemon steps aside for as long as this is kept: until the fans are handed back below, or
    // until this process is gone, however it ends.
    let link = Arc::new(Link::new(Path::new(lease::DIR), lease::OWNER));
    if allowed.is_ok()
        && has_fans
        && let Some(why) = link.ask(ASIDE_WITHIN)
    {
        say(format!("the daemon does not step aside: {why}"));
    }
    let place = Place::system();
    let take =
        move |smc: &AppleSmc, found: fn()| Lease::take(smc, Path::new(lease::DIR), lease::OWNER, boot.clone(), found);
    let (first, control, lease) = start(&mut sampler, allowed, |smc| {
        take(smc, || say("handing back the fans a killed anemo left held, which can take a few seconds…"))
    });
    let busy = matches!(control, Err(ReadOnly::OtherAnemo));
    let other_app = system::running(OTHER_FAN_APP) == Some(true);
    let mut app = App::new(Machine::detect(), opts.interval, Theme::new(screen.depth()));
    if screen.no_color {
        crossterm::style::force_color_output(false);
    }
    app.icons = if opts.icons { Icons::NERD } else { Icons::NONE };
    app.set_control(control.as_ref().map(Controller::status).map_err(|r| *r), other_app);
    let mut curves_file = curves;
    if let Some(path) = &curves_file {
        match config::load(path) {
            Ok(curves) => app.curves = curves,
            Err(why) => {
                // Not saved over this session: the user's file stays as it is, to be fixed.
                app.curves_problem = Some(format!("{why} · default curves, edits not saved"));
                curves_file = None;
            }
        }
    }
    app.on_snapshot(first, 0);
    // In control, the fans whose curve is followed as anemo starts.
    let follow = if control.is_ok() { saved_curves(&app) } else { Vec::new() };

    let (out, messages) = mpsc::channel(8);
    let (commands, inbox) = std_mpsc::channel();
    let mut device = Device::new(sampler, control.ok(), lease);
    if busy {
        let link = link.clone();
        device = device.waiting(Box::new(move |smc| {
            let taken = take(smc, || {});
            // Whoever has it may be a daemon that started since. Its answer is not waited for long:
            // the next try finds the lease free.
            if matches!(taken, Err(Refused::Busy)) {
                link.ask(Duration::from_secs(1));
            }
            taken
        }));
    }
    for request in follow {
        let _ = commands.send(Command::Control(request));
    }
    let interval = opts.interval;
    let thread = match std::thread::Builder::new().name("device".into()).spawn(move || device.run(interval, inbox, out))
    {
        Ok(thread) => thread,
        Err(e) => {
            say(format!("cannot start the device thread: {e}"));
            return ExitCode::FAILURE;
        }
    };
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build();
    let outcome = match runtime {
        Ok(runtime) => panic::catch_unwind(AssertUnwindSafe(|| {
            let files = CurveFiles { own: curves_file.as_deref(), daemon: Some((&place, &|| link.daemon())) };
            runtime.block_on(run(app, messages, commands.clone(), files))
        })),
        Err(e) => Ok(Ended { result: Err(e), owned: false, no_lease: None, curves: None }),
    };
    // Ending the device thread hands back every fan anemo holds: wait for it, whatever happened.
    if outcome.as_ref().map_or(true, |ended| ended.owned) {
        say("handing the fans back to the system…");
    }
    // Before the lease is let go: a daemon that started meanwhile waits for it, and reads them then.
    if let Ok(Ended { curves: Some(curves), .. }) = &outcome
        && link.daemon()
        && let Err(e) = place.write(curves)
    {
        say(format!("the daemon goes on with the curves it had: {e}"));
    }
    let _ = commands.send(Command::Quit);
    drop(commands);
    let all_back = matches!(thread.join(), Ok(true));
    if !all_back {
        say("not every fan went back to the system: run `anemo --restore`, or restart the Mac");
    }
    // Now the daemon goes on.
    link.end();
    if let Ok(Ended { no_lease: Some(why), .. }) = &outcome {
        say(why);
    }
    match outcome.map(|ended| ended.result) {
        Err(panic) => panic::resume_unwind(panic),
        Ok(Err(e)) => {
            say(e);
            ExitCode::FAILURE
        }
        Ok(Ok(())) if !all_back => ExitCode::FAILURE,
        Ok(Ok(())) => ExitCode::SUCCESS,
    }
}

/// A panic restores the terminal without printing, then the default hook reports it (that
/// hook ignores a closed stderr). ratatui's own hook prints when restoring fails, which panics
/// on a dead terminal: a panic in the hook aborts, and an abort hands no fan back.
fn install_panic_hook() {
    let report = panic::take_hook();
    panic::set_hook(Box::new(move |info| {
        restore_terminal();
        report(info);
    }));
}

/// Leaves the full-screen view, gives the mouse back and shows the cursor, printing nothing
/// whatever fails.
fn restore_terminal() {
    let _ = give_back_mouse(&mut io::stdout());
    let _ = ratatui::try_restore();
    let _ = execute!(io::stdout(), Show);
}

/// Stops the terminal reporting the mouse to anemo.
fn give_back_mouse(out: &mut impl Write) -> io::Result<()> {
    execute!(out, MouseOff)
}

/// Has the terminal report mouse presses, releases and drags, not mere moves (those would wake
/// anemo at every twitch of the pointer), in SGR form, which has no column limit.
struct MouseOn;

impl crossterm::Command for MouseOn {
    fn write_ansi(&self, f: &mut impl std::fmt::Write) -> std::fmt::Result {
        f.write_str("\x1b[?1000h\x1b[?1002h\x1b[?1006h")
    }
}

/// Stops every mouse report `MouseOn` or anything else asked for.
struct MouseOff;

impl crossterm::Command for MouseOff {
    fn write_ansi(&self, f: &mut impl std::fmt::Write) -> std::fmt::Result {
        f.write_str("\x1b[?1006l\x1b[?1015l\x1b[?1003l\x1b[?1002l\x1b[?1000l")
    }
}

/// Writes a line to stderr, ignoring a closed one.
fn say(text: impl std::fmt::Display) {
    let _ = writeln!(io::stderr(), "anemo: {text}");
}

/// What anemo was started with.
struct Started {
    /// sudo ran it, for a user it asked.
    asked: bool,
    /// The arguments as that user gave them.
    args: Vec<OsString>,
    parsed: Parsed,
    /// Where the curves file lives.
    curves: Option<PathBuf>,
    screen: Screen,
}

fn started(args: Vec<OsString>) -> Started {
    let (asked, args) = elevate::asked(args);
    let parsed = match args.iter().cloned().map(OsString::into_string).collect::<Result<Vec<String>, _>>() {
        Ok(words) => cli::parse(words),
        Err(_) => Parsed::Fail("an argument is not text".into()),
    };
    let screen = asked.as_ref().map_or_else(Screen::detect, |a| a.screen);
    Started { asked: asked.is_some(), args, parsed, curves: config::path(asked.map(|a| a.home)), screen }
}

/// Whether the screen opens in control of the fans or only reading, and why; or the step to take
/// instead of opening it.
fn allowed(opts: &cli::Opts, step: impl FnOnce(Want) -> Step) -> Result<Result<(), ReadOnly>, Step> {
    match step(if opts.view { Want::View } else { Want::Control }) {
        Step::Go => Ok(Ok(())),
        Step::View => Ok(Err(ReadOnly::View)),
        Step::NoFans => Ok(Err(ReadOnly::NoFans)),
        step => Err(step),
    }
}

/// Asks for root through sudo, for `what`, or says why it cannot. On success this process becomes
/// sudo, and its exit status is sudo's.
fn ask_or_say(step: Step, what: &str, args: &[OsString]) -> ExitCode {
    match step {
        Step::Ask => {
            say(format!("{what} needs root: sudo asks for your password (anemo --view only reads, without it)"));
            // A link is left as one (see `config`): Homebrew's outlives the version it leads to.
            let failed = match std::env::current_exe().and_then(std::path::absolute) {
                Ok(anemo) => elevate::through_sudo(&anemo, args),
                Err(e) => e,
            };
            say(format!("cannot run sudo: {failed}"));
            ExitCode::FAILURE
        }
        Step::NoTerminal => {
            say(format!(
                "{what} needs root, and there is no terminal to ask for the password in: run it in one, or with sudo (anemo --view only reads)"
            ));
            ExitCode::from(2)
        }
        _ => {
            say(format!("{what} needs root, and sudo did not give it (anemo --view only reads)"));
            ExitCode::FAILURE
        }
    }
}

/// The words for an SMC failure at start.
fn describe(e: &SmcError) -> String {
    match e {
        SmcError::NoService => "this Mac has no AppleSMC service to read".into(),
        SmcError::Open(kr) => format!("cannot open the SMC (IOKit {:#x})", *kr as u32),
        other => format!("cannot read the SMC ({other})"),
    }
}

/// `--curves-read`: prints the curves file, for anemo run with sudo. Never as root: its whole
/// point is to touch the user's file as that user.
fn curves_read(path: &Path) -> ExitCode {
    if system::is_root() {
        say("--curves-read is for anemo itself, run as a user");
        return ExitCode::from(2);
    }
    match config::read_file(path) {
        Ok(Some(text)) => {
            let _ = io::stdout().write_all(text.as_bytes());
            ExitCode::SUCCESS
        }
        Ok(None) => ExitCode::from(config::NO_FILE as u8),
        Err(e) => {
            let _ = writeln!(io::stderr(), "{e}");
            ExitCode::FAILURE
        }
    }
}

/// `--curves-write`: writes the curves file from stdin, for anemo run with sudo. Never as root.
fn curves_write(path: &Path) -> ExitCode {
    if system::is_root() {
        say("--curves-write is for anemo itself, run as a user");
        return ExitCode::from(2);
    }
    let mut text = String::new();
    if let Err(e) = io::Read::read_to_string(&mut io::stdin(), &mut text) {
        let _ = writeln!(io::stderr(), "{e}");
        return ExitCode::FAILURE;
    }
    match config::write_text(path, &text) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            let _ = writeln!(io::stderr(), "{e}");
            ExitCode::FAILURE
        }
    }
}

/// The first reading, and control of the fans with its lease, or why anemo only reads. The lease
/// comes first: the reading, and the controller made from it, then see the fans a killed anemo
/// held as handed back, not as another app's. When it is not `allowed` to control, or without
/// fans, `take` is not called: there is nothing to lock or to mark. What went wrong goes to
/// stderr, which the full-screen view covers until anemo ends, and in short to the screen.
fn start<S: SmcIo>(
    sampler: &mut Sampler<S>,
    allowed: Result<(), ReadOnly>,
    take: impl FnOnce(&S) -> Result<Taken, Refused>,
) -> (Snapshot, Result<Controller, ReadOnly>, Option<Lease>) {
    let taken = if let Err(why) = allowed {
        Err(why)
    } else if sampler.read_fans().is_empty() {
        Ok(None)
    } else {
        match take(sampler.smc()) {
            Ok(taken) => {
                for (key, e) in &taken.stuck {
                    say(format!("a killed anemo left {key} held, and it did not come back at once: {e}"));
                }
                Ok(Some(taken))
            }
            Err(Refused::Busy) => Err(ReadOnly::OtherAnemo),
            Err(Refused::Unusable(e)) => {
                say(format!("read-only, the control lease cannot be taken: {e}"));
                Err(ReadOnly::NoLease)
            }
        }
    };
    // Only now: handing fans back can take seconds.
    let (now, first) = first_reading(sampler);
    let control = taken.and_then(|taken| {
        match taken {
            Some(taken) => taken.control(sampler.smc(), &first, now).map(|(control, lease)| (control, Some(lease))),
            None => Controller::new(sampler.smc(), &first, now).map(|control| (control, None)),
        }
        .ok_or(ReadOnly::NoGuard)
    });
    match control {
        Ok((control, lease)) => (first, Ok(control), lease),
        Err(why) => (first, Err(why), None),
    }
}

/// The first reading, and when. CPU sensors that are silent for a moment are let pass, as they are
/// later on: else anemo would only read until it is started again.
fn first_reading<S: SmcIo>(sampler: &mut Sampler<S>) -> (Instant, Snapshot) {
    let mut tries = 1;
    loop {
        let now = Instant::now();
        let first = sampler.sample(now);
        if !first.cpu_lost || tries == FIRST_TRIES {
            return (now, first);
        }
        tries += 1;
        std::thread::sleep(FIRST_AGAIN);
    }
}

/// `anemo daemon run`. It never asks for root: launchd starts it with it, and there is nobody to
/// ask.
fn daemon(root: bool) -> ExitCode {
    if !root {
        say("the daemon controls the fans, which needs root, and it does not ask for it");
        return ExitCode::from(2);
    }
    // Its output is a log, not a screen to put right.
    let _ = panic::take_hook();
    match tokio::runtime::Builder::new_current_thread().enable_all().build() {
        Ok(runtime) => ExitCode::from(
            runtime.block_on(daemon::serve(daemon::Setup::system(system::boot_session()), AppleSmc::open)),
        ),
        Err(e) => {
            say(e);
            ExitCode::FAILURE
        }
    }
}

/// Why the fans are not handed back now: who may hold them, and would take them again.
fn in_the_way(daemon: bool, others: &[u32]) -> Option<String> {
    if daemon {
        let why = "the anemo daemon runs, and hands back by itself what a killed anemo held";
        Some(format!("{why}; to have a fan it follows a curve with back, set it to Mac in anemo"))
    } else if !others.is_empty() {
        Some(format!("another anemo runs as root (pid {others:?}) and may hold the fans: quit it first"))
    } else {
        None
    }
}

/// `--restore`: hands every fan back to the system, for when anemo was killed holding one.
fn restore() -> ExitCode {
    // anemo 0.2.0 takes no lease; without root (a view) it cannot take a fan.
    let others = system::root_others_named("anemo").unwrap_or_default();
    if let Some(why) = in_the_way(aside::runs(Path::new(lease::DIR), lease::OWNER), &others) {
        say(why);
        return ExitCode::from(2);
    }
    let lease = Lease::acquire(Path::new(lease::DIR), lease::OWNER, system::boot_session());
    ExitCode::from(restore_with(lease, AppleSmc::open, &mut io::stdout()))
}

/// Hands every fan back, unless another anemo has the lease. The marker is written first and
/// removed once all are back: when one is not, whoever held it, the next anemo tries again.
/// Each key goes to `out`. The exit code: 0 when all came back, 1 when not, 2 when refused.
fn restore_with<S: SmcIo>(
    lease: Result<Lease, Refused>,
    open: impl FnOnce() -> Result<S, SmcError>,
    out: &mut impl Write,
) -> u8 {
    let mut lease = match lease {
        Ok(lease) => Some(lease),
        Err(Refused::Busy) => {
            say("another anemo controls the fans and would take them again: quit it first");
            return 2;
        }
        // Handing the fans back matters more than the lease.
        Err(Refused::Unusable(e)) => {
            say(format!("going on without the control lease: {e}"));
            None
        }
    };
    if let Some(Err(e)) = lease.as_mut().map(Lease::mark) {
        say(format!("the next anemo will not know of a fan that does not come back: {e}"));
    }
    let smc = match open() {
        Ok(smc) => smc,
        Err(e) => {
            say(describe(&e));
            return 1;
        }
    };
    let mut all_back = true;
    for (key, result) in lease::recover(&smc) {
        let line = match result {
            Ok(v) => format!("{key} reads {v}: the system's"),
            Err(e) => {
                all_back = false;
                format!("{key} did not come back: {e}")
            }
        };
        let _ = writeln!(out, "{line}");
    }
    if !all_back {
        say(
            "not everything came back; a fan that did not was set to its maximum if it took it; restarting the Mac resets the fans",
        );
        return 1;
    }
    if let Some(Err(e)) = lease.as_mut().map(Lease::clear) {
        say(format!("the next anemo hands the fans back once more: {e}"));
    }
    0
}

/// How long anemo waits for the daemon to step aside: longer than handing back two fans that refuse
/// takes it. If it takes longer still, anemo waits for the lease with its screen open.
const ASIDE_WITHIN: Duration = Duration::from_secs(15);

/// Where the curves are saved.
#[derive(Clone, Copy)]
struct CurveFiles<'a> {
    /// The user's, when it can be used.
    own: Option<&'a Path>,
    /// The daemon's, and whether there is a daemon to read it.
    daemon: Option<(&'a Place, &'a dyn Fn() -> bool)>,
}

/// How the UI ended.
struct Ended {
    result: io::Result<()>,
    /// anemo owned a fan: the caller says that it hands them back.
    owned: bool,
    /// Why the control lease could not be taken meanwhile, when it could not.
    no_lease: Option<String>,
    /// The curves a daemon is to go on with, when they are anemo's to say.
    curves: Option<Curves>,
}

/// The curves the daemon is to have: those of an anemo that controls the fans, read from the
/// user's file and saved there. A fan set to Mac, or to a fixed speed, follows none.
fn for_daemon(app: &App, own: Option<&Path>) -> Option<Curves> {
    let theirs = app.control().is_some() && own.is_some() && app.curves_problem.is_none();
    theirs.then(|| app.curves.clone())
}

/// Writes the daemon's curves at once when what is to follow changed since it was last `handed`
/// on: were anemo killed, no fan may come back under a curve it was taken off.
fn hand_on(app: &mut App, files: CurveFiles<'_>, handed: &mut Option<Vec<u8>>) {
    let Some(curves) = for_daemon(app, files.own) else { return };
    let follow: Vec<u8> = curves.fans.iter().filter(|(_, fan)| fan.follow).map(|(fan, _)| *fan).collect();
    if handed.as_ref() != Some(&follow) {
        *handed = Some(follow);
        write_daemons(app, files, &curves);
    }
}

fn write_daemons(app: &mut App, files: CurveFiles<'_>, curves: &Curves) {
    if let Some((place, there)) = files.daemon
        && there()
        && let Err(e) = place.write(curves)
    {
        app.notice = Some(format!("the daemon does not get these curves: {e}"));
    }
}

/// Runs the UI.
async fn run(
    mut app: App,
    mut messages: mpsc::Receiver<Message>,
    commands: std_mpsc::Sender<Command>,
    files: CurveFiles<'_>,
) -> Ended {
    let result = match open_terminal() {
        // Never dropped: ratatui's Terminal prints from its drop when it cannot show the cursor,
        // and printing to a dead terminal panics (see install_panic_hook).
        Ok(terminal) => {
            let mut terminal = ManuallyDrop::new(terminal);
            event_loop(&mut terminal, &mut app, &mut messages, &commands, files).await
        }
        Err(e) => Err(e),
    };
    restore_terminal();
    let curves = for_daemon(&app, files.own);
    Ended { result, owned: app.owns_any(), no_lease: app.no_lease, curves }
}

/// The full-screen terminal, set up without ratatui's panic hook (see `install_panic_hook`).
fn open_terminal() -> io::Result<DefaultTerminal> {
    enable_raw_mode()?;
    execute!(io::stdout(), EnterAlternateScreen, MouseOn)?;
    Terminal::new(CrosstermBackend::new(io::stdout()))
}

/// Looks whether another anemo runs that may hold a fan. It goes by the processes: the lock says
/// so only to whoever tries to take it, which a view must not, and an older anemo has none.
struct Others {
    answer: mpsc::Sender<Option<bool>>,
    answers: mpsc::Receiver<Option<bool>>,
    asking: bool,
    asked_at: Option<Instant>,
}

impl Others {
    fn new() -> Others {
        let (answer, answers) = mpsc::channel(1);
        Others { answer, answers, asking: false, asked_at: None }
    }

    /// Asks anew every [`OTHER_ANEMO_EVERY`] while a fan is held elsewhere, on a thread of its
    /// own: neither the screen nor the guard waits for it.
    fn look(&mut self, app: &mut App, now: Instant, ask: impl FnOnce() -> Option<bool> + Send + 'static) {
        if app.held_elsewhere().is_none() {
            app.other_anemo = None;
            return;
        }
        let recent = self.asked_at.is_some_and(|at| now.saturating_duration_since(at) < OTHER_ANEMO_EVERY);
        if self.asking || recent {
            return;
        }
        self.asked_at = Some(now);
        let answer = self.answer.clone();
        self.asking = std::thread::Builder::new()
            .name("others".into())
            .spawn(move || {
                let _ = answer.blocking_send(ask());
            })
            .is_ok();
    }
}

/// What has every fan follow whose curve is saved as followed.
fn saved_curves(app: &App) -> Vec<Request> {
    let fans = app.snapshot().map_or(&[][..], |s| &s.fans);
    fans.iter()
        .map(|f| (f.index, app.curves.fan(f.index)))
        .filter(|(_, fan)| fan.follow)
        .map(|(fan, curve)| Request::Follow { fan, curve: curve.curve })
        .collect()
}

/// anemo has just got the lease it waited for: the curves are read anew, since the anemo that had
/// it may have changed them, unless there are edits of this one's not saved yet. What has the
/// fans follow them, when that is so soon (`up`) after it started that it is starting still:
/// another only handed back a killed one's fans, say. Later on it is the user's to ask, who has
/// looked at another anemo's fans until now.
fn take_over(app: &mut App, curves_file: Option<&Path>, unsaved: bool, up: Duration) -> Vec<Request> {
    if let Some(path) = curves_file.filter(|_| !unsaved) {
        match config::load(path) {
            Ok(curves) => {
                app.curves = curves;
                app.point = 0;
            }
            Err(why) => {
                app.notice = Some(format!("{why} · no curve is followed"));
                // Neither saved over nor handed on.
                app.curves_problem = Some(format!("{why} · edits not saved"));
                return Vec::new();
            }
        }
    }
    if up < STARTING { saved_curves(app) } else { Vec::new() }
}

async fn event_loop(
    terminal: &mut DefaultTerminal,
    app: &mut App,
    messages: &mut mpsc::Receiver<Message>,
    commands: &std_mpsc::Sender<Command>,
    files: CurveFiles<'_>,
) -> io::Result<()> {
    let began = Instant::now();
    let mut events = EventStream::new();
    // Asked to end from outside: leave through the same door as `q`. Registering SIGINT and
    // SIGQUIT also keeps Ctrl-C and Ctrl-\ from killing the process while it hands the fans back.
    let mut terminate = signal(SignalKind::terminate())?;
    let mut hangup = signal(SignalKind::hangup())?;
    let mut interrupt = signal(SignalKind::interrupt())?;
    let mut quit = signal(SignalKind::quit())?;
    let mut stop = signal(SignalKind::from_raw(SIGTSTP))?;
    let mut resumed = signal(SignalKind::from_raw(SIGCONT))?;
    // Curve edits are saved at most once a second (each save may start a process, under sudo),
    // and once more as anemo ends.
    let mut unsaved = false;
    let mut saved_at = Instant::now();
    // While a fan drawing turns, the screen is drawn every frame; else only when something comes.
    // The mouse as the terminal was told (it is turned on as the terminal opens).
    let mut mouse_on = true;
    let mut frames = time::interval(spin::FRAME);
    frames.set_missed_tick_behavior(MissedTickBehavior::Skip);
    let mut others = Others::new();
    let mut handed = None;
    let result = loop {
        hand_on(app, files, &mut handed);
        others.look(app, Instant::now(), || system::root_others_named("anemo").map(|pids| !pids.is_empty()));
        app.advance_spin(Instant::now());
        if let Err(e) = terminal.draw(|frame| ui::render(frame, app)) {
            break Err(e);
        }
        tokio::select! {
            message = messages.recv() => match message {
                Some(message) => {
                    let waited = app.read_only() == Some(ReadOnly::OtherAnemo);
                    app.on_message(message);
                    // Take what else has arrived, then draw once.
                    while let Ok(message) = messages.try_recv() {
                        app.on_message(message);
                    }
                    if waited && app.control().is_some() {
                        for request in take_over(app, files.own, unsaved, began.elapsed()) {
                            let _ = commands.send(Command::Control(request));
                        }
                    }
                }
                None => break Err(io::Error::other("the device thread stopped")),
            },
            event = events.next() => match event {
                Some(Ok(Event::Key(key))) if key.kind == KeyEventKind::Press => {
                    let request = app.on_key(key);
                    hand_on(app, files, &mut handed);
                    if let Some(request) = request {
                        // The device thread outlives this loop; a failed send means it died,
                        // which the next message reports.
                        let _ = commands.send(Command::Control(request));
                    }
                    unsaved |= app.take_curves_changed();
                    if app.mouse != mouse_on {
                        mouse_on = app.mouse;
                        let _ = if mouse_on { execute!(io::stdout(), MouseOn) } else { execute!(io::stdout(), MouseOff) };
                    }
                }
                Some(Ok(Event::Mouse(mouse))) => {
                    let request = app.on_mouse(mouse);
                    hand_on(app, files, &mut handed);
                    if let Some(request) = request {
                        let _ = commands.send(Command::Control(request));
                    }
                    unsaved |= app.take_curves_changed();
                }
                Some(Ok(_)) => {}
                Some(Err(e)) => break Err(e),
                None => break Ok(()),
            },
            Some(other) = others.answers.recv() => {
                others.asking = false;
                app.other_anemo = other;
            }
            _ = terminate.recv() => break Ok(()),
            _ = hangup.recv() => break Ok(()),
            _ = interrupt.recv() => break Ok(()),
            _ = quit.recv() => break Ok(()),
            _ = stop.recv() => {}
            _ = frames.tick(), if app.spin_drawn() => {}
            _ = resumed.recv() => {
                // Whatever ran meanwhile may have turned the mouse off.
                if mouse_on {
                    let _ = execute!(io::stdout(), MouseOn);
                }
                if let Err(e) = terminal.clear() {
                    break Err(e);
                }
            }
        }
        if app.quit {
            break Ok(());
        }
        if unsaved && saved_at.elapsed() >= Duration::from_secs(1) {
            save_curves(app, files);
            unsaved = false;
            saved_at = Instant::now();
        }
    };
    if unsaved {
        save_curves(app, files);
    }
    result
}

/// Saves the curves, leaving a notice when it cannot.
fn save_curves(app: &mut App, files: CurveFiles<'_>) {
    let Some(path) = files.own.filter(|_| app.curves_problem.is_none()) else { return };
    if let Err(e) = config::save(path, &app.curves) {
        app.notice = Some(format!("cannot save the curves to {}: {e}", path.display()));
    }
    if let Some(curves) = for_daemon(app, files.own) {
        write_daemons(app, files, &curves);
    }
}
