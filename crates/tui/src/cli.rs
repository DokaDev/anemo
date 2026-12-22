//! The command line.

#[cfg(test)]
mod tests;

use std::time::Duration;

pub const USAGE: &str = "anemo: fans and temperatures of your Mac, in the terminal

usage: anemo [--view] [--interval SECONDS] [--no-icons]
       anemo --restore
       anemo daemon install|status|apply|uninstall

Controlling the fans needs root: anemo runs itself through sudo, which asks for your
password. sudo anemo does the same. A Mac without fans is not asked.

To hold one fan some Macs must let go of all of them, an M3 Pro while its fans rest.
Then the others follow their own curves, and go back to the Mac with that one.

The daemon has fans follow their curves with no anemo open: anemo daemon --help.

  --view         only read, with no password (not with --restore)
  --interval S   seconds between reads (default 1, from 0.25 to 10)
  --no-icons     no Nerd Font icons, for a font without them
  --restore      hand every fan back to the system and exit, after anemo was killed
                 while it held one
  -h, --help     this text
  -V, --version  the version";

pub const DAEMON_USAGE: &str = "anemo daemon: has fans follow their curves with no anemo open

usage: anemo daemon install
       anemo daemon status
       anemo daemon apply
       anemo daemon uninstall

It follows the curves you have fans follow in anemo, from the start of the Mac on. While anemo is
open it steps aside, and goes on when anemo ends. A fan set to Mac or to a speed there is the
Mac's afterwards; but when the Mac must let go of all fans for one that follows, it goes along
on its own curve. To pause it, set every fan to Mac (A).

  install    install it, or put this version in place of the one installed
  status     whether it is installed and runs, and what it does; needs no password
  apply      have it follow the curves in your file, all of them, as they are now
  uninstall  hand the fans back, and take away all of it; your own file stays as it is";

/// What is asked of, or about, the daemon.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Daemon {
    /// Be it: launchd does this, with its own log.
    Run {
        log: bool,
    },
    Install,
    Uninstall,
    Apply,
    Status,
}

#[derive(Debug, PartialEq)]
pub struct Opts {
    pub interval: Duration,
    /// Only read, whoever runs it.
    pub view: bool,
    /// Nerd Font icons beside names and states.
    pub icons: bool,
}

#[derive(Debug, PartialEq)]
pub enum Parsed {
    Run(Opts),
    /// Hand every fan back and exit.
    Restore,
    /// `anemo daemon …`.
    Daemon(Daemon),
    /// Internal, for anemo run with sudo: print the curves file, as the user who ran it.
    CurvesRead(std::path::PathBuf),
    /// Internal: write the curves file from stdin, as the user who ran it.
    CurvesWrite(std::path::PathBuf),
    /// Print this and exit successfully (help, version).
    Exit(String),
    /// A usage error.
    Fail(String),
}

/// What `--version` adds in a demo build, so that nobody takes it for the real one.
const DEMO: &str = if cfg!(feature = "demo") { " (demo: simulated Mac, no real fans)" } else { "" };

pub fn parse(args: impl IntoIterator<Item = String>) -> Parsed {
    let mut opts = Opts { interval: Duration::from_secs(1), view: false, icons: true };
    let mut restore = false;
    let mut args = args.into_iter().peekable();
    if args.next_if(|arg| arg == "daemon").is_some() {
        let words: Vec<String> = args.collect();
        return match words.iter().map(String::as_str).collect::<Vec<_>>()[..] {
            ["install"] => Parsed::Daemon(Daemon::Install),
            ["uninstall"] => Parsed::Daemon(Daemon::Uninstall),
            ["apply"] => Parsed::Daemon(Daemon::Apply),
            ["status"] => Parsed::Daemon(Daemon::Status),
            ["run"] => Parsed::Daemon(Daemon::Run { log: false }),
            ["run", "--log"] => Parsed::Daemon(Daemon::Run { log: true }),
            [] | ["-h" | "--help"] => Parsed::Exit(DAEMON_USAGE.into()),
            _ => Parsed::Fail("anemo daemon does not know that: anemo daemon --help".into()),
        };
    }
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-h" | "--help" => return Parsed::Exit(USAGE.into()),
            "-V" | "--version" => return Parsed::Exit(format!("anemo {}{}", env!("CARGO_PKG_VERSION"), DEMO)),
            "--restore" => restore = true,
            "--view" => opts.view = true,
            "--no-icons" => opts.icons = false,
            flag @ (crate::config::READ_FLAG | crate::config::WRITE_FLAG) => {
                let Some(path) = args.next() else { return Parsed::Fail(format!("{flag} needs a path")) };
                let path = std::path::PathBuf::from(path);
                return if flag == crate::config::READ_FLAG {
                    Parsed::CurvesRead(path)
                } else {
                    Parsed::CurvesWrite(path)
                };
            }
            "--interval" => match args.next().and_then(|v| v.parse::<f64>().ok()) {
                // The range check also keeps NaN, infinities and negatives out of from_secs_f64.
                Some(s) if (0.25..=10.0).contains(&s) => opts.interval = Duration::from_secs_f64(s),
                _ => return Parsed::Fail("--interval takes seconds from 0.25 to 10".into()),
            },
            other => return Parsed::Fail(format!("unknown argument {other}")),
        }
    }
    match (restore, opts.view) {
        // Handing the fans back writes to them, which a view never does.
        (true, true) => Parsed::Fail("--view only reads, and --restore does not: pick one".into()),
        (true, false) => Parsed::Restore,
        (false, _) => Parsed::Run(opts),
    }
}
