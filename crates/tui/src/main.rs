//! anemo: fans and temperatures of your Apple Silicon Mac, in the terminal, and the fans held at a
//! speed.
//!
//! The daemon holds them: the app is a remote control for it, needs no root, and never writes to the
//! SMC (`app::remote`). As root without a daemon, or with one from before 0.5, it takes the fans
//! itself, and the rest of this is about that.
//!
//! The SMC belongs to the device thread (`device`), which reads it every interval and carries
//! out fan requests; the UI draws what it sends. Ending that thread hands back every fan
//! anemo holds, so the process waits for it before it ends, after a panic too, and says when
//! a fan did not come back. Nothing on the way out may panic again: a panic while panicking
//! aborts, and an abort hands nothing back. So the terminal is restored without printing, and
//! the rest is written to stderr ignoring a closed one.

// A demo build never starts the real anemo, which is then dead code.
#![cfg_attr(feature = "demo", allow(dead_code))]

#[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
compile_error!("anemo runs on Apple Silicon Macs only");

mod app;
mod cli;
mod config;
mod daemon;
#[cfg(feature = "demo")]
mod demo;
mod device;
mod edits;
mod elevate;
mod format;
mod icons;
mod lease;
mod mode;
mod settings;
mod signals;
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
use std::os::unix::net::UnixStream;
use std::panic::{self, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::{Arc, mpsc as std_mpsc};
use std::time::{Duration, Instant};

use anemo_core::control::{Controller, Request};
use anemo_core::fan::FanMode;
use anemo_core::sample::{Sampler, Snapshot, fan_count};
use anemo_core::smc::{AppleSmc, SmcError, SmcIo};
use anemo_core::system::{self, Machine};
use crossterm::cursor::Show;
use crossterm::event::{Event, EventStream, KeyEventKind};
use crossterm::execute;
use crossterm::terminal::{EnterAlternateScreen, enable_raw_mode};
use futures_util::StreamExt;
use ratatui::backend::CrosstermBackend;
use ratatui::{DefaultTerminal, Terminal};
use tokio::sync::mpsc;
use tokio::time::{self, MissedTickBehavior};

use crate::app::remote::{done, refused_words};
use crate::app::{App, Other, ReadOnly};
use crate::cli::{Daemon, Parsed};
use crate::daemon::aside::{self, Link};
use crate::daemon::install::{self, Launchctl, Launchd, Places};
use crate::daemon::remote::client::{self, Apart, Client, News};
use crate::daemon::remote::wire::{self, Answer, PROTOCOL, Refusal};
use crate::device::{Command, Device, Message};
use crate::edits::{CurveFiles, Edits, saved_curves};
use crate::elevate::{Screen, Step, Want};
use crate::icons::Icons;
use crate::lease::{Lease, Refused, Taken};
use crate::signals::{Signals, Told};
use crate::system_curves::Place;
use crate::theme::Theme;

/// The fan app anemo would fight over the fans with.
const OTHER_FAN_APP: &str = "Macs Fan Control";
/// How many times the sensors are read for the first reading while no CPU sensor reads, and how
/// long between.
const FIRST_TRIES: u32 = 5;
const FIRST_AGAIN: Duration = Duration::from_millis(250);
/// How often anemo looks which other anemo runs, while a fan is held elsewhere. That starts a
/// process, and a pane may show the daemon's fans all day.
const OTHER_ANEMO_EVERY: Duration = Duration::from_secs(30);
/// How often it reads what the daemon says meanwhile, when it is that.
const DAEMON_EVERY: Duration = Duration::from_secs(3);
/// How long a command tries to get through to the daemon: one that is being started, or has many
/// windows, does not answer at once. And how long it waits for each answer.
const REACH_WITHIN: Duration = Duration::from_secs(6);
const REACH_AGAIN: Duration = Duration::from_millis(250);
const ANSWER_WITHIN: Duration = Duration::from_secs(10);
/// How long the daemon may take to have every fan back: longer than two that refuse take it.
const BACK_WITHIN: Duration = Duration::from_secs(30);

fn main() -> ExitCode {
    install_panic_hook();
    #[cfg(feature = "demo")]
    let start = demo::main;
    #[cfg(not(feature = "demo"))]
    let start = anemo;
    start()
}

fn anemo() -> ExitCode {
    let Started { asked, args, parsed, curves, screen } = started(std::env::args_os().skip(1).collect());
    let step = |want, fans| elevate::step(want, system::is_root(), asked, fans, io::stdin().is_terminal());
    let opts = match parsed {
        Parsed::Run(opts) => opts,
        Parsed::Restore => {
            let stopped = match restore_over_socket(&Places::system()) {
                Restore::Done(code) => return code,
                Restore::AsBefore => false,
                Restore::Stopped => true,
            };
            return match step(Want::Root, true) {
                Step::Go => restore(stopped),
                step => ask_or_say(step, "handing the fans back", &args),
            };
        }
        Parsed::Daemon(Daemon::Run { log }) => return daemon(system::is_root(), log),
        Parsed::Daemon(Daemon::Status) => return daemon_status(),
        Parsed::Daemon(Daemon::Apply) if !old_daemon(&Places::system()) => {
            let places = Places::system();
            let reach = Reach { dir: &places.lease_dir, owner: lease::OWNER, there: places.installed().is_some() };
            let count = AppleSmc::open().and_then(|smc| fan_count(&smc)).ok();
            return match apply_over_socket(&reach, curves.as_deref(), count, REACH_WITHIN) {
                Ok(done) => {
                    let _ = writeln!(io::stdout(), "{done}");
                    ExitCode::SUCCESS
                }
                Err(why) => {
                    say(why);
                    ExitCode::FAILURE
                }
            };
        }
        Parsed::Daemon(what) => {
            // Before any password: root would not find a fan either.
            if what == Daemon::Install
                && let Err((why, code)) = fans_for_a_daemon(AppleSmc::open().and_then(|smc| fan_count(&smc)))
            {
                say(why);
                return ExitCode::from(code);
            }
            return match step(Want::Root, true) {
                Step::Go => change_daemon(what, curves.as_deref()),
                step => ask_or_say(step, "changing the anemo daemon", &args),
            };
        }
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
    let sampler = match AppleSmc::open().and_then(Sampler::discover) {
        Ok(sampler) => sampler,
        Err(e) => {
            say(describe(&e));
            return ExitCode::FAILURE;
        }
    };
    // An SMC that does not open ended anemo above, before any password: root would not open it.
    let has_fans = !sampler.read_fans().is_empty();
    let root = system::is_root();
    let allowed = if (root || !asked) && is_remote(&opts, root, has_fans, || which_daemon(&Places::system())) {
        Err(ReadOnly::Connecting)
    } else {
        match allowed(&opts, |want| step(want, has_fans)) {
            Ok(allowed) => allowed,
            Err(step) => return ask_or_say(step, "controlling the fans", &args),
        }
    };
    let mac = Mac {
        lease_dir: lease::DIR.into(),
        lease_owner: lease::OWNER,
        boot: if allowed.is_ok() { system::boot_session() } else { None },
        place: Place::system(),
        curves,
        machine: Machine::detect,
        other_app: || system::running(OTHER_FAN_APP) == Some(true),
        installed: || Places::system().installed(),
    };
    on_screen(sampler, allowed, opts, screen, mac)
}

/// What the screen uses of the Mac besides its SMC.
struct Mac {
    lease_dir: PathBuf,
    lease_owner: u32,
    boot: Option<String>,
    /// Where the daemon's curves are.
    place: Place,
    /// The user's curves file.
    curves: Option<PathBuf>,
    machine: fn() -> Machine,
    /// Whether another fan app runs.
    other_app: fn() -> bool,
    /// The daemon installed, and its version when that reads.
    installed: fn() -> Option<Option<String>>,
}

/// From an SMC that is open to the end of the screen, with the fans handed back. Not allowed for
/// [`ReadOnly::Connecting`], it is a remote control for the daemon.
fn on_screen<S: SmcIo + Send + 'static>(
    mut sampler: Sampler<S>,
    allowed: Result<(), ReadOnly>,
    opts: cli::Opts,
    screen: Screen,
    mac: Mac,
) -> ExitCode {
    let Mac { lease_dir, lease_owner, boot, place, curves, machine, other_app, installed } = mac;
    let has_fans = !sampler.read_fans().is_empty();
    // The daemon steps aside for as long as this is kept: until the fans are handed back below, or
    // until this process is gone, however it ends.
    let link = Arc::new(Link::new(&lease_dir, lease_owner));
    let watches = has_fans && matches!(allowed, Err(ReadOnly::Connecting | ReadOnly::View));
    let remote_dir = lease_dir.clone();
    if allowed.is_ok()
        && has_fans
        && let Some(why) = link.ask(ASIDE_WITHIN, || {
            let most = ASIDE_WITHIN.as_secs();
            say(format!("waiting for the anemo daemon to hand the fans over, {most} s at most…"));
        })
    {
        say(format!("the daemon does not step aside: {why}"));
    }
    let take = move |smc: &S, found: fn()| Lease::take(smc, &lease_dir, lease_owner, boot.clone(), |_| found());
    let (first, control, lease) = start(&mut sampler, allowed, &link, |smc| {
        take(smc, || say("handing back the fans a killed anemo left held, which can take a few seconds…"))
    });
    let busy = matches!(control, Err(ReadOnly::OtherAnemo));
    let other_app = other_app();
    let mut app = App::new(machine(), opts.interval, Theme::new(screen.depth()));
    if screen.no_color {
        crossterm::style::force_color_output(false);
    }
    app.icons = if opts.icons { Icons::NERD } else { Icons::NONE };
    app.set_control(control.as_ref().map(Controller::status).map_err(|r| *r), other_app);
    if watches {
        app.follow_daemon();
        app.can_install = !cfg!(feature = "demo") && io::stdin().is_terminal();
    }
    let files = CurveFiles { own: curves.as_deref(), daemon: &place };
    let edits = Edits::open(&mut app, files);
    app.on_snapshot(first, 0);
    let its = installed();
    app.daemon = its.is_some();
    app.notice = app.notice.take().or(other_version(its, env!("CARGO_PKG_VERSION")));
    let has_daemon = app.daemon;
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
                link.ask(Duration::from_secs(1), || {});
            }
            taken
        }));
    }
    for request in follow {
        let _ = commands.send(Command::Control(request));
    }
    let interval = opts.interval;
    let device = || std::thread::Builder::new().name("device".into()).spawn(move || device.run(interval, inbox, out));
    let started = tokio::runtime::Builder::new_current_thread().enable_all().build().and_then(|runtime| {
        let (signals, thread) = signals::before(&runtime, device)?;
        Ok((runtime, signals, thread))
    });
    let (runtime, signals, thread) = match started {
        Ok(started) => started,
        Err(e) => {
            say(format!("cannot start: {e}"));
            return ExitCode::FAILURE;
        }
    };
    let (tell, news) = mpsc::unbounded_channel();
    let client = watches.then(|| Client::start(&remote_dir, lease_owner, move |news| drop(tell.send(news))));
    let client = client.and_then(|client| client.map_err(|e| say(format!("cannot reach the daemon: {e}"))).ok());
    let window = client.map(|client| Window { client, marker: remote_dir.join(lease::MARKER), installed });
    let inbox = Inbox { messages, news, signals };
    let outcome = panic::catch_unwind(AssertUnwindSafe(|| {
        runtime.block_on(run(app, inbox, commands.clone(), files, edits, window))
    }));
    // Ending the device thread hands back every fan anemo holds: wait for it, whatever happened.
    if outcome.as_ref().map_or(true, |ended| ended.owned) {
        say("handing the fans back to the system…");
    }
    let _ = commands.send(Command::Quit);
    drop(commands);
    let all_back = matches!(thread.join(), Ok(true));
    if !all_back {
        say(if has_daemon {
            "not every fan went back to the system: the anemo daemon tries on; restart the Mac if one stays"
        } else {
            "not every fan went back to the system: run `anemo --restore`, or restart the Mac"
        });
    }
    // Now the daemon goes on.
    link.end();
    if let Ok(ended) = &outcome {
        ended.no_lease.iter().for_each(say);
        ended
            .not_handed
            .iter()
            .for_each(|e| say(format!("the daemon goes on as before, not knowing what was changed here: {e}")));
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

/// Which daemon there is, as far as it matters for who holds the fans.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum There {
    None,
    /// One from before 0.5.
    Old,
    /// One that windows control, whether it answers now or not.
    New,
}

fn which_daemon(places: &Places) -> There {
    if old_daemon(places) {
        There::Old
    } else if places.installed().is_some() || listens(&places.lease_dir) {
        There::New
    } else {
        There::None
    }
}

/// Whether the screen is a remote control for the daemon. With root too: what is set must not be
/// lost, and a daemon that does not answer must not find its fans taken. A user also gets one with
/// none installed: it can be, from there.
fn is_remote(opts: &cli::Opts, root: bool, has_fans: bool, daemon: impl FnOnce() -> There) -> bool {
    has_fans
        && !opts.view
        && match daemon() {
            There::New => true,
            There::Old => false,
            There::None => !root,
        }
}

/// Whether the daemon is one from before 0.5, which has no socket for windows: anemo then takes the
/// fans itself, and that one steps aside.
fn old_daemon(places: &Places) -> bool {
    let version = places.installed().flatten();
    version.is_some_and(|its| before_windows(&its, env!("CARGO_PKG_VERSION"))) && !listens(&places.lease_dir)
}

fn before_windows(version: &str, this: &str) -> bool {
    let mut numbers = version.split('.').map(|n| n.parse::<u32>().ok());
    let first = (numbers.next().flatten(), numbers.next().flatten());
    version != this && matches!(first, (Some(major), Some(minor)) if (major, minor) < (0, 5))
}

/// Whether there is a daemon's socket for windows with someone behind it, whoever may use it.
fn listens(dir: &Path) -> bool {
    let gone = |e: io::Error| matches!(e.kind(), io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused);
    !UnixStream::connect(dir.join(daemon::remote::SOCKET)).is_err_and(gone)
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
/// stderr, which the full-screen view covers until anemo ends, and in short to the screen. One that
/// only reads from here on lets the daemon go on: nobody else would look after a killed anemo's fans.
fn start<S: SmcIo>(
    sampler: &mut Sampler<S>,
    allowed: Result<(), ReadOnly>,
    link: &aside::Link,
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
        Err(why) => {
            // It still tries for the lease another anemo has.
            if why != ReadOnly::OtherAnemo {
                link.end();
            }
            (first, Err(why), None)
        }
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
fn daemon(root: bool, log: bool) -> ExitCode {
    if !root {
        say("the daemon controls the fans, which needs root, and it does not ask for it");
        return ExitCode::from(2);
    }
    // Its output is a log, not a screen to put right.
    let _ = panic::take_hook();
    if log {
        daemon::log_to_file();
    }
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

/// Whether this Mac has fans for a daemon; else why not, and the exit status.
fn fans_for_a_daemon(count: Result<u8, SmcError>) -> Result<(), (String, u8)> {
    match count {
        Ok(0) => Err(("this Mac has no fans: there is nothing for a daemon to do".into(), 2)),
        Ok(_) => Ok(()),
        Err(e) => Err((describe(&e), 1)),
    }
}

/// `anemo daemon install`, `uninstall` and `apply`, as root. `own` is the curves file of the user
/// who asks for it.
fn change_daemon(what: Daemon, own: Option<&Path>) -> ExitCode {
    let mut tell = |line: String| {
        let _ = writeln!(io::stdout(), "{line}");
    };
    let places = Places::system();
    // Read as that user. One that does not read is not passed over: its curves would be missed.
    let own = || own.map_or(Ok(None), config::load_saved);
    let back = || install::hand_back(&places, system::boot_session(), AppleSmc::open);
    let done = match what {
        Daemon::Install => own().and_then(|own| {
            let anemo = std::env::current_exe().map_err(|e| e.to_string())?;
            let this = (anemo.as_path(), env!("CARGO_PKG_VERSION"));
            install::install(&places, &Launchctl, this, &own.unwrap_or_default(), back, &mut tell)
        }),
        Daemon::Apply => own().and_then(|own| {
            let own = own.ok_or("you have no curves saved yet: draw one in anemo")?;
            install::apply(&places, &own, ASIDE_WITHIN, &mut tell)
        }),
        _ => install::uninstall(&places, &Launchctl, back, &mut tell).map_err(|wrong| wrong.join("\nanemo: ")),
    };
    match done {
        Ok(()) => {
            if what == Daemon::Uninstall {
                tell("the anemo daemon is uninstalled".into());
            }
            ExitCode::SUCCESS
        }
        Err(why) => {
            say(why);
            say("not all of it was done: it can be run again; anemo daemon status says how things are");
            ExitCode::FAILURE
        }
    }
}

/// `anemo daemon status`, as anyone. The exit status is 0 when it runs, 1 when it does not.
fn daemon_status() -> ExitCode {
    let places = Places::system();
    let alive = system::root_others_named("anemo").unwrap_or_default();
    let told = daemon::Status::read(&places.lease_dir, lease::OWNER, &alive);
    let (words, runs) = install::status(&places, &Launchctl, env!("CARGO_PKG_VERSION"), told);
    for line in words {
        let _ = writeln!(io::stdout(), "{line}");
    }
    ExitCode::from(u8::from(!runs))
}

/// Where a command finds the daemon.
struct Reach<'a> {
    dir: &'a Path,
    owner: u32,
    /// There is one: when it does not answer, that is not the end of it.
    there: bool,
}

impl Reach<'_> {
    /// Asks for one thing, again for `within` that time while the daemon cannot be reached or is
    /// busy. Each request may come twice: it says what is to be.
    fn ask(&self, request: &wire::Request, within: Duration) -> Result<Answer, Apart> {
        let until = Instant::now() + within;
        loop {
            let answer = client::request(self.dir, self.owner, request.clone(), ANSWER_WITHIN);
            let last = match &answer {
                Ok(Err(Refusal::Busy)) => false,
                Ok(_) | Err(Apart::OtherProtocol(_)) => true,
                Err(Apart::NoDaemon) => !self.there,
                // Early after a start of the Mac it does not know its user yet.
                Err(_) => false,
            };
            if last || Instant::now() >= until {
                return answer;
            }
            std::thread::sleep(REACH_AGAIN);
        }
    }
}

/// Why the daemon was not reached, in words.
fn apart_words(why: &Apart) -> String {
    match why {
        Apart::NoDaemon => format!("the anemo daemon does not run: {} starts it", install::INSTALL),
        Apart::NotAllowed => refused_words(Refusal::NotAllowed).into(),
        Apart::OtherProtocol(its) if its.protocol > PROTOCOL => {
            format!("the daemon is anemo {}, which is newer than this one: update anemo", its.version)
        }
        Apart::OtherProtocol(its) => {
            format!("the daemon is anemo {}, which this one does not understand: {}", its.version, install::INSTALL)
        }
        Apart::TooMany => refused_words(Refusal::TooMany).into(),
        Apart::Lost => "the daemon does not answer".into(),
        Apart::Unusable(why) => format!("the daemon cannot be used: {why}"),
    }
}

/// `anemo daemon apply`, as the user who installed the daemon: it takes the curves in their file. It
/// leaves out those of fans that this Mac, with `count` of them, does not have.
fn apply_over_socket(reach: &Reach, own: Option<&Path>, count: Option<u8>, within: Duration) -> Result<String, String> {
    let own = own.map_or(Ok(None), config::load_saved)?.ok_or("you have no curves saved: there is nothing to apply")?;
    let fans: Vec<String> = own
        .fans
        .iter()
        .filter(|(index, fan)| fan.follow && count.is_none_or(|count| **index < count))
        .map(|(fan, _)| fan.to_string())
        .collect();
    match reach.ask(&wire::Request::Import(own), within) {
        Ok(answer) => {
            let said = done(answer).map_err(refused_words)?.map(|why| format!(" · {}", refused_words(why)));
            let what = if fans.is_empty() {
                "the daemon has your curves, and is to follow none".into()
            } else {
                format!("the daemon is to follow your curves: fan {}", fans.join(", "))
            };
            Ok(what + &said.unwrap_or_default())
        }
        Err(Apart::NoDaemon) if !reach.there => {
            Err(format!("there is no daemon to give them to: {}", install::INSTALL))
        }
        Err(why) => Err(apart_words(&why)),
    }
}

/// Whether a fan's mode reads as the Mac's: automatic, or held by the firmware.
fn by_system(mode: Option<FanMode>) -> bool {
    mode.is_some_and(|mode| mode != FanMode::Manual)
}

/// What came of asking the daemon for every fan.
#[derive(Debug, PartialEq)]
enum Asked {
    /// It was, and this is the exit status.
    Done(u8),
    NoDaemon,
    /// It did not do it, and why.
    Not(String),
}

/// `--restore` by the daemon: every fan is set to Mac, and read until it is.
fn restore_by_daemon<S: SmcIo>(
    reach: &Reach,
    (within, back): (Duration, Duration),
    open: impl FnOnce() -> Result<S, SmcError>,
    out: &mut impl Write,
) -> Asked {
    match reach.ask(&wire::Request::AllMac, within) {
        Ok(answer) => match done(answer) {
            Ok(said) => said.into_iter().for_each(|why| say(refused_words(why))),
            Err(why) => return Asked::Not(refused_words(why).into()),
        },
        Err(Apart::NoDaemon) if !reach.there => return Asked::NoDaemon,
        Err(why) => return Asked::Not(apart_words(&why)),
    }
    let mut sampler = match open().and_then(Sampler::discover) {
        Ok(sampler) => sampler,
        Err(e) => {
            say(format!("the daemon has set every fan to Mac, which cannot be seen: {}", describe(&e)));
            return Asked::Done(1);
        }
    };
    let until = Instant::now() + back;
    let read = loop {
        let read = sampler.sample(Instant::now());
        let held = read.unlocked || !read.fans.iter().all(|fan| by_system(fan.mode));
        if !held || Instant::now() >= until {
            break read;
        }
        std::thread::sleep(REACH_AGAIN);
    };
    if read.fans.is_empty() {
        say("the daemon has set every fan to Mac, which cannot be seen: no fan reads");
        return Asked::Done(1);
    }
    let mut all_back = !read.unlocked;
    for fan in &read.fans {
        let line = if by_system(fan.mode) {
            format!("fan {} is the Mac's again, and reads so", fan.index)
        } else {
            all_back = false;
            format!("fan {} does not read as the Mac's", fan.index)
        };
        let _ = writeln!(out, "{line}");
    }
    if !all_back {
        say(
            "the daemon has set every fan to Mac, but not all read so: another fan app, or an anemo run with sudo, may hold them: quit it. If there is none, restarting the Mac resets the fans",
        );
    }
    Asked::Done(u8::from(!all_back))
}

/// Has launchd end the daemon, which hands its fans back first; else how to do it by hand.
fn stop_daemon(launchd: &impl Launchd, runs: impl Fn() -> bool, within: Duration) -> Result<(), String> {
    let told = launchd.stop();
    let until = Instant::now() + within;
    while launchd.has_it().unwrap_or_else(&runs) {
        if Instant::now() >= until {
            let why = told.err().unwrap_or_else(|| "it does not end".into());
            let by_hand = format!("sudo launchctl bootout system/{}", install::LABEL);
            return Err(format!(
                "the daemon could not be stopped: {why} · {by_hand}, then anemo --restore, or restart the Mac"
            ));
        }
        std::thread::sleep(REACH_AGAIN);
    }
    Ok(())
}

/// How `--restore` goes on after the daemon was asked.
enum Restore {
    Done(ExitCode),
    /// As without one that windows control: there is none, or root is needed first.
    AsBefore,
    /// That one is stopped, and may have left fans held.
    Stopped,
}

/// `--restore` where there may be a daemon that windows control.
fn restore_over_socket(places: &Places) -> Restore {
    if old_daemon(places) {
        return Restore::AsBefore;
    }
    let there = places.installed().is_some() || listens(&places.lease_dir);
    let reach = Reach { dir: &places.lease_dir, owner: lease::OWNER, there };
    match restore_by_daemon(&reach, (REACH_WITHIN, BACK_WITHIN), AppleSmc::open, &mut io::stdout()) {
        Asked::Done(code) => return Restore::Done(ExitCode::from(code)),
        Asked::NoDaemon => return Restore::AsBefore,
        Asked::Not(why) => say(why),
    }
    if system::is_root() {
        say("stopping the daemon instead, which hands the fans back first…");
        let within = Duration::from_secs(u64::from(install::EXIT_TIMEOUT) + 10);
        if let Err(how) = stop_daemon(&Launchctl, || aside::runs(&places.lease_dir, lease::OWNER), within) {
            say(how);
            return Restore::Done(ExitCode::FAILURE);
        }
        say(format!(
            "the daemon is stopped. It starts with the Mac, or by {}, and holds the fans as they were set",
            install::INSTALL
        ));
        return Restore::Stopped;
    }
    Restore::AsBefore
}

/// Who else runs that may hold a fan: by the processes that run as root, and by what the daemon
/// says of itself.
fn who_else(told: Option<daemon::Status>, alive: Option<Vec<u32>>) -> Option<Other> {
    let alive = alive?;
    Some(match told {
        Some(told) if !told.has().none() || alive == [told.pid] => Other::Daemon(told.has()),
        _ if alive.is_empty() => Other::Nobody,
        _ => Other::Anemo,
    })
}

/// What came of looking who else runs.
#[derive(Clone, Debug, Default, PartialEq)]
struct Found {
    other: Option<Other>,
    /// The processes it goes by.
    alive: Option<Vec<u32>>,
    /// They were asked for just now.
    asked: bool,
    /// The fans the daemon says it holds at a speed.
    fixed: Vec<u8>,
}

fn look_who_else(known: Option<Vec<u32>>) -> Found {
    look_in(Path::new(lease::DIR), lease::OWNER, known, || system::root_others_named("anemo"))
}

/// Looks who else runs. While the daemon is among the processes `known` and still there, what it
/// says is enough. Another process may have got its pid since: `ask` tells, only now and then.
fn look_in(dir: &Path, owner: u32, known: Option<Vec<u32>>, ask: impl FnOnce() -> Option<Vec<u32>>) -> Found {
    let told = |alive: &[u32]| daemon::Status::read(dir, owner, alive);
    if let Some(told) = known.as_deref().and_then(told).filter(|told| system::is_alive(told.pid)) {
        let fixed = fixed(&told);
        return Found { other: who_else(Some(told), known.clone()), alive: known, asked: false, fixed };
    }
    let alive = ask();
    let told = told(alive.as_deref().unwrap_or_default());
    let fixed = told.as_ref().map(fixed).unwrap_or_default();
    Found { other: who_else(told, alive.clone()), alive, asked: true, fixed }
}

/// The fans the daemon holds at a speed, by its words.
fn fixed(told: &daemon::Status) -> Vec<u8> {
    let held = told.fans.iter().filter(|(_, how)| how.starts_with("held at its speed"));
    held.filter_map(|(fan, _)| fan.parse().ok()).collect()
}

/// What to say as anemo opens when the daemon is of another version: both go on working together.
fn other_version(installed: Option<Option<String>>, this: &str) -> Option<String> {
    let installed = installed?;
    if installed.as_deref() == Some(this) {
        return None;
    }
    let installed = installed.unwrap_or_else(|| "of an unknown version".into());
    Some(format!("the daemon is anemo {installed}, this is {this} · {} has it run this one", install::INSTALL))
}

/// The processes that may hold a fan. Where the daemon that windows control was `stopped` they are not
/// asked for: one that runs as root is a remote control too, and holds none. Whatever else holds a
/// fan has the lease, and that is looked at next.
fn others_in_the_way(stopped: bool, ask: impl FnOnce() -> Vec<u32>) -> Vec<u32> {
    if stopped { Vec::new() } else { ask() }
}

/// `--restore`: hands every fan back to the system, for when anemo was killed holding one, or the
/// daemon that had them did not and was `stopped`.
fn restore(stopped: bool) -> ExitCode {
    // anemo 0.2.0 takes no lease; without root (a view) it cannot take a fan.
    let others = others_in_the_way(stopped, || system::root_others_named("anemo").unwrap_or_default());
    if let Some(why) = in_the_way(aside::runs(Path::new(lease::DIR), lease::OWNER), &others) {
        say(why);
        return ExitCode::from(2);
    }
    let lease = Lease::acquire(Path::new(lease::DIR), lease::OWNER, system::boot_session());
    ExitCode::from(restore_whole(lease, AppleSmc::open, &mut io::stdout()))
}

/// [`restore_with`], which no signal ends halfway, with one fan back and the other not. It takes
/// seconds at most, even when no key comes back.
fn restore_whole<S: SmcIo>(
    lease: Result<Lease, Refused>,
    open: impl FnOnce() -> Result<S, SmcError>,
    out: &mut impl Write,
) -> u8 {
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build();
    // Handing the fans back matters more than the signals.
    let _signals = runtime.as_ref().ok().and_then(|runtime| Signals::take(runtime).ok());
    restore_with(lease, open, out)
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

/// How the UI ended.
struct Ended {
    result: io::Result<()>,
    /// anemo owned a fan: the caller says that it hands them back.
    owned: bool,
    /// Why the control lease could not be taken meanwhile, when it could not.
    no_lease: Option<String>,
    /// What went wrong as the daemon was given the curves to go on with.
    not_handed: Option<String>,
}

/// What comes to the UI besides keys.
struct Inbox {
    messages: mpsc::Receiver<Message>,
    news: mpsc::UnboundedReceiver<News>,
    signals: Signals,
}

/// A window's end of the daemon's socket.
struct Window {
    client: Client,
    /// Is there while a fan is held, or was left so.
    marker: PathBuf,
    installed: fn() -> Option<Option<String>>,
}

impl Window {
    /// Sends what was asked for in `app`, as far as it can go now.
    fn send(&self, app: &mut App) {
        while let Some(request) = app.next_request() {
            if let Err(why) = self.client.send(request) {
                app.not_sent(why);
            }
        }
    }
}

/// Runs the UI. At its end the daemon has its curves: before the lease is let go, since one that
/// started meanwhile waits for that, and reads them then.
async fn run(
    mut app: App,
    mut inbox: Inbox,
    commands: std_mpsc::Sender<Command>,
    files: CurveFiles<'_>,
    mut edits: Edits,
    window: Option<Window>,
) -> Ended {
    let result = match open_terminal() {
        // Never dropped: ratatui's Terminal prints from its drop when it cannot show the cursor,
        // and printing to a dead terminal panics (see install_panic_hook).
        Ok(terminal) => {
            let mut terminal = ManuallyDrop::new(terminal);
            event_loop(&mut terminal, &mut app, &mut inbox, &commands, files, &mut edits, window.as_ref()).await
        }
        Err(e) => Err(e),
    };
    restore_terminal();
    let not_handed = edits.last(&app, files).err();
    Ended { result, owned: app.owns_any(), no_lease: app.no_lease, not_handed }
}

/// The full-screen terminal, set up without ratatui's panic hook (see `install_panic_hook`).
fn open_terminal() -> io::Result<DefaultTerminal> {
    enter_screen()?;
    Terminal::new(CrosstermBackend::new(io::stdout()))
}

fn enter_screen() -> io::Result<()> {
    enable_raw_mode()?;
    execute!(io::stdout(), EnterAlternateScreen, MouseOn)
}

/// Installs the daemon from the open screen, which gives the terminal to sudo for as long and then
/// has it back. What to say when it was not installed.
async fn install_from_screen(signals: &mut Signals) -> io::Result<Option<String>> {
    // Whoever still reads the keys for the screen lets go of them first: they are for sudo.
    let _ = crossterm::event::poll(Duration::from_millis(100));
    restore_terminal();
    say("installing the anemo daemon: sudo asks for your password…");
    // Ctrl-Z would stop sudo and leave anemo waiting for it, with no shell to go on from.
    let no_suspend = elevate::NoSuspend::on("/dev/tty".into());
    let anemo = std::env::current_exe().and_then(std::path::absolute);
    let args = ["daemon", "install"].map(OsString::from);
    let started = anemo.and_then(|anemo| elevate::as_root(&anemo, &args, system::is_root()).spawn());
    let (tell, ended) = tokio::sync::oneshot::channel();
    let ended = match started {
        Ok(mut child) => {
            // Signals are taken in meanwhile.
            std::thread::Builder::new().name("install".into()).spawn(move || drop(tell.send(child.wait())))?;
            ended.await.map_err(io::Error::other).flatten()
        }
        Err(e) => Err(e),
    };
    time::sleep(Duration::from_millis(50)).await;
    signals.forget_keys();
    drop(no_suspend);
    enter_screen()?;
    // Typed meanwhile, for sudo or for nobody: not for the fans.
    let until = Instant::now() + Duration::from_secs(1);
    while Instant::now() < until && crossterm::event::poll(Duration::from_millis(20))? {
        crossterm::event::read()?;
    }
    Ok(match ended {
        Ok(status) if status.success() => None,
        Ok(_) => Some("the daemon was not installed: the terminal says why once anemo ends".into()),
        Err(e) => Some(format!("cannot run sudo: {e}")),
    })
}

/// Looks whether another anemo runs that may hold a fan. It goes by the processes: the lock says
/// so only to whoever tries to take it, which a view must not, and an older anemo has none.
struct Others {
    answer: mpsc::Sender<Found>,
    answers: mpsc::Receiver<Found>,
    asking: bool,
    asked_at: Option<Instant>,
    /// What the fans were then, as far as it is not this anemo's doing.
    fans: Option<(Vec<(u8, bool)>, bool)>,
    /// The processes found last, and when.
    alive: Option<(Vec<u32>, Instant)>,
}

impl Others {
    fn new() -> Others {
        let (answer, answers) = mpsc::channel(1);
        Others { answer, answers, asking: false, asked_at: None, fans: None, alive: None }
    }

    /// Asks who has the fans that are held elsewhere, on a thread of its own: neither the screen nor
    /// the guard waits for it. It asks as soon as what is held changes, else anew every
    /// [`OTHER_ANEMO_EVERY`]. While it is the daemon, `ask` is given the processes known already
    /// every [`DAEMON_EVERY`] in between, and starts none itself.
    fn look(&mut self, app: &mut App, now: Instant, ask: impl FnOnce(Option<Vec<u32>>) -> Found + Send + 'static) {
        if app.knows_who() {
            return;
        }
        let Some(fans) = app.others_doing() else {
            (app.other_anemo, self.fans, self.alive) = (None, None, None);
            return;
        };
        let within = |at: Instant, long: Duration| now.saturating_duration_since(at) < long;
        let changed = self.fans.as_ref() != Some(&fans);
        let every = if app.daemons().is_some() { DAEMON_EVERY } else { OTHER_ANEMO_EVERY };
        if self.asking || !changed && self.asked_at.is_some_and(|at| within(at, every)) {
            return;
        }
        (self.asked_at, self.fans) = (Some(now), Some(fans));
        self.alive.take_if(|(_, at)| changed || !within(*at, OTHER_ANEMO_EVERY));
        let known = self.alive.as_ref().map(|(alive, _)| alive.clone());
        let answer = self.answer.clone();
        self.asking = std::thread::Builder::new()
            .name("others".into())
            .spawn(move || {
                let _ = answer.blocking_send(ask(known));
            })
            .is_ok();
    }

    /// Takes in what came of it.
    fn found(&mut self, app: &mut App, found: Found, now: Instant) {
        self.asking = false;
        if app.knows_who() {
            return;
        }
        (app.other_anemo, app.daemon_fixed) = (found.other, found.fixed);
        if found.asked {
            self.alive = found.alive.map(|alive| (alive, now));
        }
    }
}

async fn event_loop(
    terminal: &mut DefaultTerminal,
    app: &mut App,
    Inbox { messages, news, signals }: &mut Inbox,
    commands: &std_mpsc::Sender<Command>,
    files: CurveFiles<'_>,
    edits: &mut Edits,
    window: Option<&Window>,
) -> io::Result<()> {
    // The device thread outlives this loop; a failed send means it died, which the next message
    // reports.
    let carry_out = |app: &mut App, edits: &mut Edits, request: Option<Request>| match window {
        Some(window) => {
            request.into_iter().for_each(|request| app.ask(request));
            window.send(app);
        }
        None => edits.carry_out(app, files, request, |request| {
            let _ = commands.send(Command::Control(request));
        }),
    };
    let watch = |app: &mut App| {
        if let Some(window) = window {
            app.watch_remote(Instant::now(), || window.marker.exists());
        }
    };
    let began = Instant::now();
    let mut events = EventStream::new();
    let mut saved_at = Instant::now();
    // While a fan drawing turns, the screen is drawn every frame; else only when something comes.
    // The mouse as the terminal was told (it is turned on as the terminal opens).
    let mut mouse_on = true;
    let mut frames = time::interval(spin::FRAME);
    frames.set_missed_tick_behavior(MissedTickBehavior::Skip);
    let mut others = Others::new();
    // Woken only to turn the fans, which most frames of a one-cell drawing do not show.
    let mut only_turns = false;
    let result = loop {
        edits.hand_on(app, files, Instant::now());
        // A simulated Mac runs no other anemo, and the processes of this one say nothing about it.
        let who_else = if cfg!(feature = "demo") { |_| Found::default() } else { look_who_else };
        others.look(app, Instant::now(), who_else);
        app.advance_spin(Instant::now());
        app.watch_unlock(Instant::now());
        watch(app);
        if !std::mem::take(&mut only_turns) || app.spins_anew() {
            let drawn = terminal.draw(|frame| {
                ui::render(frame, app);
                #[cfg(feature = "demo")]
                demo::stamp(frame.buffer_mut(), app.theme.error());
            });
            if let Err(e) = drawn {
                break Err(e);
            }
        }
        tokio::select! {
            message = messages.recv() => match message {
                Some(message) => {
                    // Take what else has arrived, then draw once.
                    let arrived = std::iter::once(message).chain(std::iter::from_fn(|| messages.try_recv().ok()));
                    for request in edits.take_in(app, files, arrived, began.elapsed()) {
                        let _ = commands.send(Command::Control(request));
                    }
                }
                None => break Err(io::Error::other("the device thread stopped")),
            },
            event = events.next() => match event {
                Some(Ok(Event::Key(key))) if key.kind == KeyEventKind::Press => {
                    watch(app);
                    let request = app.on_key(key);
                    carry_out(app, edits, request);
                    if app.mouse != mouse_on {
                        mouse_on = app.mouse;
                        let _ = if mouse_on { execute!(io::stdout(), MouseOn) } else { execute!(io::stdout(), MouseOff) };
                    }
                }
                Some(Ok(Event::Mouse(mouse))) => {
                    watch(app);
                    let request = app.on_mouse(mouse);
                    carry_out(app, edits, request);
                }
                Some(Ok(_)) => {}
                Some(Err(e)) => break Err(e),
                None => break Ok(()),
            },
            Some(news) = news.recv() => {
                if !app.daemons_curves() {
                    // Those drawn so far are the user's own; from the daemon's state on, its are shown.
                    edits.save(app, files);
                }
                app.on_news(news, Instant::now());
                carry_out(app, edits, None);
            }
            Some(found) = others.answers.recv() => others.found(app, found, Instant::now()),
            _ = frames.tick(), if app.spin_drawn() => only_turns = true,
            told = signals.next() => match told {
                Told::End => break Ok(()),
                Told::Resumed => {
                    // Whatever ran meanwhile may have turned the mouse off.
                    if mouse_on {
                        let _ = execute!(io::stdout(), MouseOn);
                    }
                    if let Err(e) = terminal.clear() {
                        break Err(e);
                    }
                }
            },
        }
        if app.quit {
            break Ok(());
        }
        if std::mem::take(&mut app.install)
            && let Some(window) = window
        {
            edits.save(app, files);
            drop(events);
            let not = install_from_screen(signals).await;
            events = EventStream::new();
            match not.and_then(|not| terminal.clear().map(|()| not)) {
                Ok(not) => app.notice = not,
                Err(e) => break Err(e),
            }
            mouse_on = true;
            if !app.mouse {
                mouse_on = false;
                let _ = execute!(io::stdout(), MouseOff);
            }
            app.daemon = (window.installed)().is_some();
            if app.notice.is_none() {
                app.expect_daemon(Instant::now());
            }
        }
        if edits.unsaved(app, saved_at.elapsed()) {
            edits.save(app, files);
            saved_at = Instant::now();
        }
    };
    edits.save(app, files);
    result
}
