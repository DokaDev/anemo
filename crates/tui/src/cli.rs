//! The command line.

#[cfg(test)]
mod tests;

use std::time::Duration;

pub const USAGE: &str = "anemo: fans and temperatures of your Mac, in the terminal

usage: anemo [--interval SECONDS]

  --interval S   seconds between reads (default 1, from 0.25 to 10)
  -h, --help     this text
  -V, --version  the version";

#[derive(Debug, PartialEq)]
pub struct Opts {
    pub interval: Duration,
}

#[derive(Debug, PartialEq)]
pub enum Parsed {
    Run(Opts),
    /// Print this and exit successfully (help, version).
    Exit(String),
    /// A usage error.
    Fail(String),
}

pub fn parse(args: impl IntoIterator<Item = String>) -> Parsed {
    let mut opts = Opts { interval: Duration::from_secs(1) };
    let mut args = args.into_iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-h" | "--help" => return Parsed::Exit(USAGE.into()),
            "-V" | "--version" => return Parsed::Exit(format!("anemo {}", env!("CARGO_PKG_VERSION"))),
            "--interval" => match args.next().and_then(|v| v.parse::<f64>().ok()) {
                // The range check also keeps NaN, infinities and negatives out of from_secs_f64.
                Some(s) if (0.25..=10.0).contains(&s) => opts.interval = Duration::from_secs_f64(s),
                _ => return Parsed::Fail("--interval takes seconds from 0.25 to 10".into()),
            },
            other => return Parsed::Fail(format!("unknown argument {other}")),
        }
    }
    Parsed::Run(opts)
}
