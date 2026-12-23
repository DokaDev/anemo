//! anemo on a simulated Mac (feature `demo`): the same screen, daemon, device thread, signals and
//! hand-back as the real one, over [`Sim`] in place of the SMC. It is for recordings and tests and
//! is never shipped. It cannot open the real SMC (a demo build of `anemo-core` has no code that
//! could), it refuses to run as root, and what it keeps (the socket, the lease, the settings, the
//! curves) is in a folder of its own.
//!
//! That folder is the Mac. `ANEMO_DEMO_DIR` names it, and it stays: `anemo daemon run` is its
//! daemon, which launchd would start on a real one, and every `anemo` a window on it. Without that
//! name a window has a daemon that makes a temporary one, and both go with the window.
//! `ANEMO_DEMO_SUDO=1` has it hold the fans itself, as `sudo anemo` does without a daemon.

mod sim;
#[cfg(test)]
mod tests;

use std::fs;
use std::io::{self, BufRead, IsTerminal, Write};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitCode, Stdio};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use anemo_core::sample::Sampler;
use anemo_core::smc::SmcError;
use anemo_core::system::{self, Machine};
use ratatui::buffer::Buffer;
use ratatui::layout::Position;
use ratatui::style::Style;

use self::sim::Sim;
use crate::app::ReadOnly;
use crate::cli::{self, Parsed};
use crate::daemon::{self, Setup};
use crate::elevate::Screen;
use crate::settings::SettingsFile;
use crate::system_curves::Place;
use crate::{Mac, on_screen, say};

/// Names the folder of the demo, which then stays.
const DIR: &str = "ANEMO_DEMO_DIR";
/// Set, it holds the fans itself.
const SUDO: &str = "ANEMO_DEMO_SUDO";
/// Set, a daemon ends when its input closes, as that does however whoever started it ends. Without
/// a folder it makes one then, says which, and takes it away in the end: only what it made itself.
const TIED: &str = "ANEMO_DEMO_TIED";
/// Where in that folder the lease and the socket are.
const LEASE: &str = "lease";
/// Where the header says which Mac this is.
const CHIP: &str = "simulated, not this Mac";

pub fn main() -> ExitCode {
    if system::is_root() {
        say("the demo needs no root, and does not run with it");
        return ExitCode::from(2);
    }
    let words = std::env::args_os().skip(1).map(|a| a.to_string_lossy().into_owned());
    match cli::parse(words.collect::<Vec<_>>()) {
        Parsed::Run(opts) => window(opts),
        Parsed::Daemon(cli::Daemon::Run { .. }) => run_daemon(),
        Parsed::Exit(text) => {
            let _ = writeln!(io::stdout(), "{text}");
            ExitCode::SUCCESS
        }
        Parsed::Fail(why) => {
            say(why);
            ExitCode::from(2)
        }
        _ => {
            say(
                "the demo only opens the screen (--view, --interval, --no-icons), and runs its daemon: anemo daemon run",
            );
            ExitCode::from(2)
        }
    }
}

/// The folder that is named, which stays.
fn given() -> Option<PathBuf> {
    std::env::var_os(DIR).filter(|dir| !dir.is_empty()).map(PathBuf::from)
}

/// Makes a folder that was not there before, so that whoever made it may take it away.
fn make_temporary() -> io::Result<PathBuf> {
    let dir = std::env::temp_dir().join(format!("anemo-demo-{}", std::process::id()));
    let named = |e: io::Error| io::Error::new(e.kind(), format!("{}: {e}", dir.display()));
    fs::create_dir(&dir).map_err(named)?;
    Ok(dir)
}

/// The folder of a Mac, made when it is missing, and whose it is.
fn folder(dir: &Path) -> io::Result<u32> {
    // What the daemon keeps is in a folder in this one, and it makes only the last.
    fs::create_dir_all(dir.join("Support"))?;
    Ok(fs::metadata(dir)?.uid())
}

/// The simulated Mac of that folder.
fn open(dir: &Path) -> io::Result<Sim> {
    Sim::open(dir, Box::new(|| SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default()))
}

fn unusable(dir: &Path, e: impl std::fmt::Display) -> ExitCode {
    say(format!("the demo cannot use {}: {e}", dir.display()));
    ExitCode::FAILURE
}

/// The real daemon, with nothing of the real Mac.
fn run_daemon() -> ExitCode {
    let tied = std::env::var_os(TIED).is_some();
    let (dir, made) = match given() {
        Some(dir) => (dir, None),
        None if tied => match make_temporary() {
            Ok(dir) => (dir.clone(), Some(dir)),
            Err(e) => {
                say(e);
                return ExitCode::FAILURE;
            }
        },
        None => {
            say(format!("{DIR} says which simulated Mac the daemon is for: any folder"));
            return ExitCode::from(2);
        }
    };
    let owner = match folder(&dir) {
        Ok(owner) => owner,
        Err(e) => return unusable(&dir, e),
    };
    // Its output is a log, not a screen to put right.
    let _ = std::panic::take_hook();
    if let Some(dir) = &made {
        let _ = writeln!(io::stdout(), "{}", dir.display());
    }
    if tied {
        std::thread::spawn(|| {
            let _ = io::copy(&mut io::stdin(), &mut io::sink());
            // It ends as it does when launchd says so.
            let _ = Command::new("/bin/kill").arg(std::process::id().to_string()).status();
        });
    }
    let mut setup = Setup::system(None);
    setup.lease_dir = dir.join(LEASE);
    setup.owner = owner;
    setup.settings = SettingsFile::below(&dir, owner);
    setup.curves = Place::below(&dir, owner);
    setup.user = Arc::new(move || Some(owner));
    let smc = move || {
        open(&dir).map_err(|e| {
            say(e);
            SmcError::NoService
        })
    };
    let code = match tokio::runtime::Builder::new_current_thread().enable_all().build() {
        Ok(runtime) => ExitCode::from(runtime.block_on(daemon::serve(setup, smc))),
        Err(e) => {
            say(e);
            ExitCode::FAILURE
        }
    };
    // Only now that nothing is written there any more.
    if let Some(dir) = made {
        let _ = fs::remove_dir_all(dir);
    }
    code
}

/// Starts a daemon that goes with this process, and gives the folder it made.
fn start_daemon() -> io::Result<(PathBuf, Child)> {
    let mut command = Command::new(std::env::current_exe()?);
    command.args(["daemon", "run"]).env_remove(DIR).env(TIED, "1");
    let mut daemon = command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn()?;
    let mut dir = String::new();
    if let Some(said) = daemon.stdout.take() {
        io::BufReader::new(said).read_line(&mut dir)?;
    }
    match dir.trim_end() {
        "" => Err(io::Error::other("its daemon did not start")),
        dir => Ok((dir.into(), daemon)),
    }
}

fn window(opts: cli::Opts) -> ExitCode {
    if !io::stdout().is_terminal() {
        say("it draws a full-screen view, and its output is not a terminal");
        return ExitCode::from(2);
    }
    let itself = std::env::var_os(SUDO).is_some();
    let its = match given() {
        Some(dir) => Ok((dir, None, false)),
        None if itself => make_temporary().map(|dir| (dir, None, true)),
        None => start_daemon().map(|(dir, daemon)| (dir, Some(daemon), false)),
    };
    let (dir, daemon, made) = match its {
        Ok(its) => its,
        Err(e) => {
            say(format!("the demo has no Mac: {e}"));
            return ExitCode::FAILURE;
        }
    };
    let (owner, smc) = match folder(&dir).and_then(|owner| Ok((owner, open(&dir)?))) {
        Ok(opened) => opened,
        Err(e) => return unusable(&dir, e),
    };
    let sampler = match Sampler::discover(Arc::new(smc)) {
        Ok(sampler) => sampler,
        Err(e) => {
            say(e);
            return ExitCode::FAILURE;
        }
    };
    let mac = Mac {
        lease_dir: dir.join(LEASE),
        lease_owner: owner,
        boot: None,
        place: Place::below(&dir, owner),
        curves: Some(dir.join("curves.toml")),
        machine: || Machine { model: None, chip: Some(CHIP.into()) },
        other_app: || false,
        installed: || None,
    };
    let allowed = match opts.view {
        true => Err(ReadOnly::View),
        false if itself => Ok(()),
        false => Err(ReadOnly::Connecting),
    };
    let screen = Screen::detect();
    let code = on_screen(sampler, allowed, opts, screen, mac);
    match daemon {
        Some(mut daemon) => {
            // Its input closes, and it takes the folder with it.
            let _ = daemon.wait();
        }
        None if made => _ = fs::remove_dir_all(&dir),
        None => {}
    }
    code
}

/// Writes DEMO after everything else, on every page and at any size: over the badge of the header,
/// and in a pane without one where it hides the least, best nothing. What is in the colour of
/// something `wrong` goes last, and leaves DEMO that colour.
pub fn stamp(buffer: &mut Buffer, wrong: Style) {
    let area = buffer.area;
    let badge = " anemo ";
    let top: String = (area.left()..area.right()).take(badge.len()).map(|x| buffer[(x, area.top())].symbol()).collect();
    if top == badge {
        return write(buffer, Position::new(area.left(), area.top()), " DEMO  ");
    }
    let word = "DEMO";
    let cost = |x: u16, y: u16| {
        let cell = &buffer[(x, y)];
        match cell.symbol().chars().next().unwrap_or(' ') {
            ' ' => 0,
            _ if cell.fg == wrong.fg.unwrap_or_default() => 10_000,
            c if c.is_ascii_alphabetic() && c != 'k' => 4,
            _ => 100,
        }
    };
    let last = area.right().saturating_sub(word.len() as u16).max(area.left());
    let places = area.rows().flat_map(|row| (area.left()..=last).map(move |x| Position::new(x, row.y)));
    let hides = |at: &Position| {
        let end = (at.x + word.len() as u16).min(area.right());
        // Right beside other words it is harder to read.
        let beside = [at.x.checked_sub(1).filter(|x| *x >= area.left()), Some(end).filter(|x| *x < area.right())];
        let touches = beside.into_iter().flatten().filter(|x| cost(*x, at.y) > 0).count() as u32;
        (at.x..end).map(|x| cost(x, at.y)).sum::<u32>() + touches
    };
    if let Some(at) = places.min_by_key(hides) {
        write(buffer, at, word);
    }
}

fn write(buffer: &mut Buffer, at: Position, words: &str) {
    for (x, symbol) in (at.x..buffer.area.right()).zip(words.chars()) {
        buffer[(x, at.y)].set_char(symbol);
    }
}
