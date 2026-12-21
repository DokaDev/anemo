//! anemo on a simulated Mac (feature `demo`): the same screen, device thread, signals and
//! hand-back as the real one, over [`Sim`] in place of the SMC. It is for recordings and tests and
//! is never shipped. It cannot open the real SMC (a demo build of `anemo-core` has no code that
//! could), it refuses to run as root, and what it keeps (the lease, the curves) is in a folder of
//! its own: `ANEMO_DEMO_DIR`, else a temporary one that goes with it.

mod sim;
#[cfg(test)]
mod tests;

use std::fs;
use std::io::{self, IsTerminal, Write};
use std::os::unix::fs::MetadataExt;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Instant;

use anemo_core::sample::Sampler;
use anemo_core::system::{self, Machine};
use ratatui::buffer::Buffer;

use self::sim::Sim;
use crate::app::ReadOnly;
use crate::cli::{self, Parsed};
use crate::elevate::Screen;
use crate::system_curves::Place;
use crate::{Mac, on_screen, say};

/// Names the folder of the demo, which then stays.
const DIR: &str = "ANEMO_DEMO_DIR";
/// Where the header says which Mac this is.
const CHIP: &str = "simulated, not this Mac";

pub fn main() -> ExitCode {
    if system::is_root() {
        say("the demo needs no root, and does not run with it");
        return ExitCode::from(2);
    }
    let words = std::env::args_os().skip(1).map(|a| a.to_string_lossy().into_owned());
    match cli::parse(words.collect::<Vec<_>>()) {
        Parsed::Run(opts) => run(opts),
        Parsed::Exit(text) => {
            let _ = writeln!(io::stdout(), "{text}");
            ExitCode::SUCCESS
        }
        Parsed::Fail(why) => {
            say(why);
            ExitCode::from(2)
        }
        _ => {
            say("the demo only opens the screen: it takes --view, --interval and --no-icons");
            ExitCode::from(2)
        }
    }
}

fn run(opts: cli::Opts) -> ExitCode {
    if !io::stdout().is_terminal() {
        say("it draws a full-screen view, and its output is not a terminal");
        return ExitCode::from(2);
    }
    let given = std::env::var_os(DIR).map(PathBuf::from);
    let temporary = given.is_none();
    let dir = given.unwrap_or_else(|| std::env::temp_dir().join(format!("anemo-demo-{}", std::process::id())));
    let opened = fs::create_dir_all(&dir).and_then(|()| {
        let owner = fs::metadata(&dir)?.uid();
        let began = Instant::now();
        let smc = Sim::open(&dir, Box::new(move || began.elapsed()))?;
        Ok((owner, smc))
    });
    let (owner, smc) = match opened {
        Ok(opened) => opened,
        Err(e) => {
            say(format!("the demo cannot use {}: {e}", dir.display()));
            return ExitCode::FAILURE;
        }
    };
    let sampler = match Sampler::discover(Arc::new(smc)) {
        Ok(sampler) => sampler,
        Err(e) => {
            say(e);
            return ExitCode::FAILURE;
        }
    };
    let mac = Mac {
        lease_dir: dir.join("lease"),
        lease_owner: owner,
        boot: None,
        place: Place::below(&dir, owner),
        curves: Some(dir.join("curves.toml")),
        machine: || Machine { model: None, chip: Some(CHIP.into()) },
        other_app: || false,
        installed: || None,
    };
    let allowed = if opts.view { Err(ReadOnly::View) } else { Ok(()) };
    let screen = Screen::detect();
    let code = on_screen(sampler, allowed, opts, screen, mac);
    if temporary {
        let _ = fs::remove_dir_all(&dir);
    }
    code
}

/// Writes DEMO over the badge of the header, after everything else: it shows on every page, over
/// the help and at any width.
pub fn stamp(buffer: &mut Buffer) {
    let area = buffer.area;
    for (x, symbol) in (area.left()..area.right()).zip(" DEMO  ".chars()) {
        buffer[(x, area.top())].set_char(symbol);
    }
}
