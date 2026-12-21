//! Root for controlling the fans: anemo started as a user runs itself again through sudo, which
//! asks for the password. anemo never sees it.
//!
//! sudo is run by its full path, with this binary's, the arguments as they were given and no
//! shell. In front of them goes [`FROM_USER`], which anemo knows itself by afterwards (it never
//! asks twice) and which carries the user's home, so the curves file is the same one with root
//! as without. sudo sets `SUDO_UID`, by which anemo touches that file only as the user (`config`).

#[cfg(test)]
mod tests;

use std::ffi::{OsStr, OsString};
use std::io;
use std::os::unix::process::CommandExt as _;
use std::path::{Path, PathBuf};
use std::process::Command;

const SUDO: &str = "/usr/bin/sudo";
/// Internal: anemo run again through sudo, by the user whose home follows (empty when unknown).
pub const FROM_USER: &str = "--from-user";
/// What the screen depends on and sudo may drop: `COLORTERM` for truecolor, `NO_COLOR` for none.
/// `TERM` it always passes on. Named only when set: a sudoers file can forbid naming them.
const SCREEN_ENV: [&str; 2] = ["COLORTERM", "NO_COLOR"];

/// What anemo was started to do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Want {
    /// The screen, controlling the fans.
    Control,
    /// The screen alone (`--view`).
    View,
    /// `--restore`.
    Restore,
}

/// How it goes about it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    /// As root, or with nothing that needs it.
    Go,
    /// Reading only, as asked.
    View,
    /// Reading only: there is no fan to control.
    NoFans,
    /// Run again through sudo.
    Ask,
    /// Root is needed, and there is no terminal to ask for the password in.
    NoTerminal,
    /// sudo ran anemo, yet not as root: asking again would go round for ever.
    StillNotRoot,
}

/// How anemo goes about what it was started for. `asked`: sudo ran it already. `fans`: this Mac
/// has some. `terminal`: stdin is one.
pub fn step(want: Want, root: bool, asked: bool, fans: bool, terminal: bool) -> Step {
    match want {
        Want::View => Step::View,
        _ if root => Step::Go,
        Want::Control if !fans => Step::NoFans,
        _ if asked => Step::StillNotRoot,
        _ if !terminal => Step::NoTerminal,
        _ => Step::Ask,
    }
}

/// The arguments without [`FROM_USER`], and the home that came with it when sudo ran anemo. It
/// counts only in front, where [`through_sudo`] puts it.
pub fn asked(mut args: Vec<OsString>) -> (Option<PathBuf>, Vec<OsString>) {
    if args.len() < 2 || args[0] != FROM_USER {
        return (None, args);
    }
    let rest = args.split_off(2);
    (args.pop().map(PathBuf::from), rest)
}

/// Becomes sudo running `anemo` with `args`. Returns only when that fails; otherwise the exit
/// status is sudo's: anemo's own, or a failure when the password was wrong or not given.
pub fn through_sudo(anemo: &Path, args: &[OsString]) -> io::Error {
    let home = std::env::var_os("HOME").unwrap_or_default();
    Command::new(SUDO).args(sudo_args(anemo, &home, args, |name| std::env::var_os(name).is_some())).exec()
}

/// What sudo is run with. `--` ends its own options: nothing after is taken for one.
fn sudo_args(anemo: &Path, home: &OsStr, args: &[OsString], set: impl Fn(&str) -> bool) -> Vec<OsString> {
    let keep: Vec<&str> = SCREEN_ENV.into_iter().filter(|name| set(name)).collect();
    let mut all = Vec::new();
    if !keep.is_empty() {
        all.push(format!("--preserve-env={}", keep.join(",")).into());
    }
    all.extend(["--".into(), anemo.into(), FROM_USER.into(), home.into()]);
    all.extend_from_slice(args);
    all
}
