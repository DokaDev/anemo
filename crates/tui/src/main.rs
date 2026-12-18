//! anemo: fans and temperatures of your Apple Silicon Mac, in the terminal.
//!
//! The SMC is read on a thread of its own (IOKit calls block), once per interval; each
//! snapshot goes to the UI over a channel with the number of samples missed before it. The UI
//! draws when snapshots, a key or a resize arrive.

#[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
compile_error!("anemo runs on Apple Silicon Macs only");

mod app;
mod cli;
mod format;
mod theme;
mod ui;

use std::io::{self, IsTerminal};
use std::process::ExitCode;
use std::time::{Duration, Instant, SystemTime};

use anemo_core::sample::{Sampler, Snapshot};
use anemo_core::smc::{AppleSmc, SmcError, SmcIo};
use anemo_core::system::Machine;
use crossterm::event::{Event, EventStream, KeyEventKind};
use futures_util::StreamExt;
use ratatui::DefaultTerminal;
use tokio::signal::unix::{SignalKind, signal};
use tokio::sync::mpsc::{self, error::TrySendError};

use crate::app::App;
use crate::cli::Parsed;
use crate::theme::{Depth, Theme};

/// SIGCONT on macOS: the process was stopped and goes on, so the screen needs drawing again.
const SIGCONT: i32 = 19;

/// What the sampler sends: a snapshot, and how many samples it missed before this one.
struct Tick {
    snapshot: Snapshot,
    missed: usize,
}

fn main() -> ExitCode {
    let opts = match cli::parse(std::env::args().skip(1)) {
        Parsed::Run(opts) => opts,
        Parsed::Exit(text) => {
            println!("{text}");
            return ExitCode::SUCCESS;
        }
        Parsed::Fail(why) => {
            eprintln!("anemo: {why}\n\n{}", cli::USAGE);
            return ExitCode::from(2);
        }
    };
    if !io::stdout().is_terminal() {
        eprintln!("anemo: it draws a full-screen view, and its output is not a terminal");
        return ExitCode::from(2);
    }
    let mut sampler = match AppleSmc::open().and_then(Sampler::discover) {
        Ok(sampler) => sampler,
        Err(e) => {
            eprintln!("anemo: {}", describe(&e));
            return ExitCode::FAILURE;
        }
    };
    let mut app = App::new(Machine::detect(), opts.interval, Theme::new(Depth::detect()));
    app.on_snapshot(sampler.sample(Instant::now()), 0);

    let (tx, rx) = mpsc::channel(8);
    let interval = opts.interval;
    let spawned = std::thread::Builder::new().name("sampler".into()).spawn(move || sample_loop(sampler, interval, tx));
    if let Err(e) = spawned {
        eprintln!("anemo: cannot start the sampler: {e}");
        return ExitCode::FAILURE;
    }
    let runtime = match tokio::runtime::Builder::new_current_thread().enable_all().build() {
        Ok(rt) => rt,
        Err(e) => {
            eprintln!("anemo: {e}");
            return ExitCode::FAILURE;
        }
    };
    match runtime.block_on(run(app, rx)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("anemo: {e}");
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

/// Reads every interval on its own thread until the UI goes away. A tick it could not keep
/// (the UI was busy, the process was stopped, the Mac slept) is skipped, never caught up with
/// a burst, and counted as missed so the charts keep real time. `Instant` stops while the Mac
/// sleeps, so the wall clock tells how many intervals really passed.
fn sample_loop<S: SmcIo>(mut sampler: Sampler<S>, interval: Duration, tx: mpsc::Sender<Tick>) {
    let mut next = Instant::now() + interval;
    let mut last_wall = SystemTime::now();
    let mut dropped = 0;
    loop {
        std::thread::sleep(next.saturating_duration_since(Instant::now()));
        let now = Instant::now();
        next = if next + interval <= now { now + interval } else { next + interval };
        let wall = SystemTime::now();
        // A clock set back counts as one interval.
        let passed = wall.duration_since(last_wall).unwrap_or(interval);
        last_wall = wall;
        let intervals = (passed.as_secs_f64() / interval.as_secs_f64()).round() as usize;
        let tick = Tick { snapshot: sampler.sample(now), missed: intervals.saturating_sub(1) + dropped };
        match tx.try_send(tick) {
            Ok(()) => dropped = 0,
            // The UI is behind: this sample is lost, and so are the ones it carried.
            Err(TrySendError::Full(tick)) => dropped = tick.missed + 1,
            Err(TrySendError::Closed(_)) => return,
        }
    }
}

async fn run(mut app: App, mut rx: mpsc::Receiver<Tick>) -> io::Result<()> {
    // try_init also restores the terminal on a panic; on its own failure, raw mode may already
    // be on.
    let mut terminal = ratatui::try_init().inspect_err(|_| ratatui::restore())?;
    let result = event_loop(&mut terminal, &mut app, &mut rx).await;
    ratatui::restore();
    result
}

async fn event_loop(terminal: &mut DefaultTerminal, app: &mut App, rx: &mut mpsc::Receiver<Tick>) -> io::Result<()> {
    let mut events = EventStream::new();
    // Asked to stop from outside: leave through the same door as `q`, which restores the terminal.
    let mut terminate = signal(SignalKind::terminate())?;
    let mut hangup = signal(SignalKind::hangup())?;
    let mut interrupt = signal(SignalKind::interrupt())?;
    let mut resumed = signal(SignalKind::from_raw(SIGCONT))?;
    loop {
        terminal.draw(|frame| ui::render(frame, app))?;
        tokio::select! {
            tick = rx.recv() => match tick {
                Some(tick) => {
                    app.on_snapshot(tick.snapshot, tick.missed);
                    // Take what else has arrived, then draw once.
                    while let Ok(tick) = rx.try_recv() {
                        app.on_snapshot(tick.snapshot, tick.missed);
                    }
                }
                None => return Err(io::Error::other("the sampler stopped")),
            },
            event = events.next() => match event {
                Some(Ok(Event::Key(key))) if key.kind == KeyEventKind::Press => app.on_key(key),
                Some(Ok(_)) => {}
                Some(Err(e)) => return Err(e),
                None => return Ok(()),
            },
            _ = terminate.recv() => return Ok(()),
            _ = hangup.recv() => return Ok(()),
            _ = interrupt.recv() => return Ok(()),
            _ = resumed.recv() => terminal.clear()?,
        }
        if app.quit {
            return Ok(());
        }
    }
}
