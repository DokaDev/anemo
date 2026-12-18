//! anemo: fans and temperatures of your Apple Silicon Mac, in the terminal.
//!
//! The SMC is read on a thread of its own (IOKit calls block), once per interval; each
//! snapshot goes to the UI over a channel. The UI draws when a snapshot or a key arrives.

mod app;
mod format;
mod theme;
mod ui;

use std::io;
use std::process::ExitCode;
use std::time::{Duration, Instant};

use anemo_core::sample::{Sampler, Snapshot};
use anemo_core::smc::{AppleSmc, SmcIo};
use anemo_core::system::Machine;
use crossterm::event::{Event, EventStream, KeyEventKind};
use futures_util::StreamExt;
use ratatui::DefaultTerminal;
use tokio::sync::mpsc;

use crate::app::App;
use crate::theme::{Depth, Theme};

const USAGE: &str = "anemo: fans and temperatures of your Mac, in the terminal

usage: anemo [--interval SECONDS]

  --interval S   seconds between reads (default 1, from 0.25 to 10)
  -h, --help     this text
  -V, --version  the version";

struct Opts {
    interval: Duration,
}

enum Parsed {
    Run(Opts),
    Exit(String),
    Fail(String),
}

fn parse(args: impl Iterator<Item = String>) -> Parsed {
    let mut opts = Opts { interval: Duration::from_secs(1) };
    let mut args = args;
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-h" | "--help" => return Parsed::Exit(USAGE.into()),
            "-V" | "--version" => return Parsed::Exit(format!("anemo {}", env!("CARGO_PKG_VERSION"))),
            "--interval" => {
                let secs = args.next().and_then(|v| v.parse::<f64>().ok());
                match secs {
                    Some(s) if (0.25..=10.0).contains(&s) => opts.interval = Duration::from_secs_f64(s),
                    _ => return Parsed::Fail("--interval takes seconds from 0.25 to 10".into()),
                }
            }
            other => return Parsed::Fail(format!("unknown argument {other}")),
        }
    }
    Parsed::Run(opts)
}

fn main() -> ExitCode {
    let opts = match parse(std::env::args().skip(1)) {
        Parsed::Run(opts) => opts,
        Parsed::Exit(text) => {
            println!("{text}");
            return ExitCode::SUCCESS;
        }
        Parsed::Fail(why) => {
            eprintln!("anemo: {why}\n\n{USAGE}");
            return ExitCode::from(2);
        }
    };
    let mut sampler = match AppleSmc::open().and_then(Sampler::discover) {
        Ok(sampler) => sampler,
        Err(e) => {
            eprintln!("anemo: cannot read the SMC: {e}");
            return ExitCode::FAILURE;
        }
    };
    let mut app = App::new(Machine::detect(), opts.interval, Theme::new(Depth::detect()));
    app.on_snapshot(sampler.sample(Instant::now()));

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

/// Reads every interval, on its own thread, until the UI goes away.
fn sample_loop<S: SmcIo>(mut sampler: Sampler<S>, interval: Duration, tx: mpsc::Sender<Snapshot>) {
    let mut next = Instant::now() + interval;
    loop {
        std::thread::sleep(next.saturating_duration_since(Instant::now()));
        next += interval;
        if tx.blocking_send(sampler.sample(Instant::now())).is_err() {
            return;
        }
    }
}

async fn run(mut app: App, mut rx: mpsc::Receiver<Snapshot>) -> io::Result<()> {
    // init() also restores the terminal on a panic.
    let mut terminal = ratatui::init();
    let result = event_loop(&mut terminal, &mut app, &mut rx).await;
    ratatui::restore();
    result
}

async fn event_loop(
    terminal: &mut DefaultTerminal,
    app: &mut App,
    rx: &mut mpsc::Receiver<Snapshot>,
) -> io::Result<()> {
    let mut events = EventStream::new();
    loop {
        terminal.draw(|frame| ui::render(frame, app))?;
        tokio::select! {
            snapshot = rx.recv() => match snapshot {
                Some(snapshot) => app.on_snapshot(snapshot),
                None => return Err(io::Error::other("the sampler stopped")),
            },
            event = events.next() => match event {
                Some(Ok(Event::Key(key))) if key.kind == KeyEventKind::Press => app.on_key(key),
                Some(Ok(_)) => {}
                Some(Err(e)) => return Err(e),
                None => return Ok(()),
            },
        }
        if app.quit {
            return Ok(());
        }
    }
}
