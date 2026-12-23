//! The command line.

#[cfg(test)]
mod tests;

use std::time::Duration;

pub const USAGE: &str = "anemo: fans and temperatures of your Mac, in the terminal

usage: anemo [--view] [--interval SECONDS] [--no-icons]
       anemo --restore
       anemo daemon install|status|apply|uninstall

The anemo daemon holds the fans, as set in any window of anemo, with or without one open.
Installing it asks for your password; after that only you control the fans, without it.
anemo offers the install when a key would set a fan.

Without the daemon, sudo anemo holds the fans itself for as long as it is open. Over a
daemon from before 0.5 anemo does so too, and asks for your password.

To hold one fan some Macs must let go of all of them, an M3 Pro while its fans rest.
Then the others follow their own curves, and go back to the Mac with that one.

More about the daemon: anemo daemon --help.

  --view         only look: nothing is asked of the daemon (not with --restore)
  --interval S   seconds between reads (default 1, from 0.25 to 10)
  --no-icons     no Nerd Font icons, for a font without them
  --restore      hand every fan back to the system and exit: the daemon does it, and
                 without one, or when it does not, root
  -h, --help     this text
  -V, --version  the version";

pub const DAEMON_USAGE: &str = "anemo daemon: holds the fans as they are set, with no anemo open

usage: anemo daemon install
       anemo daemon status
       anemo daemon apply
       anemo daemon uninstall

Each fan is the Mac's, held at a speed, or on its curve, as you set it in anemo, which is a remote
control for it: that stays so with every window closed, after sleep and after a restart, until it
is set to something else. When the Mac must let go of all fans for one that is held, the others go
along on their own curves. To pause it, set every fan to Mac (A). For an
anemo from before 0.5, which holds the fans itself, it steps aside until that ends.

  install    install it, or put this version in place of the one installed
             asks for your password, and lets you alone control the fans without it
  status     whether it is installed and runs, what it does, and how each fan is set
  apply      have it follow the curves in your file, all of them, as they are now; like status,
             without a password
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
