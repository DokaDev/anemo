//! The command line.

#[cfg(test)]
mod tests;

use std::time::Duration;

pub const USAGE: &str = "anemo: fans and temperatures of your Mac, in the terminal

usage: anemo [--view] [--interval SECONDS] [--no-icons]
       anemo --restore

Controlling the fans needs root: anemo runs itself through sudo, which asks for your
password. sudo anemo does the same. A Mac without fans is not asked.

  --view         only read, with no password (not with --restore)
  --interval S   seconds between reads (default 1, from 0.25 to 10)
  --no-icons     no Nerd Font icons, for a font without them
  --restore      hand every fan back to the system and exit, after anemo was killed
                 while it held one
  -h, --help     this text
  -V, --version  the version";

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
    /// Follow root's curves without a screen, for launchd. Not in the usage: nothing installs it yet.
    Daemon,
    /// Internal, for anemo run with sudo: print the curves file, as the user who ran it.
    CurvesRead(std::path::PathBuf),
    /// Internal: write the curves file from stdin, as the user who ran it.
    CurvesWrite(std::path::PathBuf),
    /// Print this and exit successfully (help, version).
    Exit(String),
    /// A usage error.
    Fail(String),
}

pub fn parse(args: impl IntoIterator<Item = String>) -> Parsed {
    let mut opts = Opts { interval: Duration::from_secs(1), view: false, icons: true };
    let mut restore = false;
    let mut args = args.into_iter().peekable();
    if args.next_if(|arg| arg == "daemon").is_some() {
        return match (args.next().as_deref(), args.next()) {
            (Some("run"), None) => Parsed::Daemon,
            _ => Parsed::Fail("it is anemo daemon run, and nothing after it".into()),
        };
    }
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-h" | "--help" => return Parsed::Exit(USAGE.into()),
            "-V" | "--version" => return Parsed::Exit(format!("anemo {}", env!("CARGO_PKG_VERSION"))),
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
