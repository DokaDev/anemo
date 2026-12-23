//! Root for controlling the fans, or for installing the daemon that does: anemo started as a user runs itself again through sudo, which
//! asks for the password. anemo never sees it.
//!
//! sudo is run by its full path, with this binary's, the arguments as they were given and no
//! shell. In front of them goes [`FROM_USER`], which anemo knows itself by afterwards (it never
//! asks twice) and which carries what sudo may drop: the user's home, so the curves file is the
//! same one with root as without, and the colours of the terminal. They go as arguments, not by
//! sudo's `--preserve-env`, which a sudoers file can refuse and anemo with it.
//! sudo sets `SUDO_UID`, by which anemo touches that file only as the user (`config`).

#[cfg(test)]
mod tests;

use std::ffi::{OsStr, OsString};
use std::io;
use std::os::unix::process::CommandExt as _;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::theme::Depth;

const SUDO: &str = "/usr/bin/sudo";
/// Internal: anemo run again through sudo, by the user whose home follows (empty when unknown),
/// then the [`Screen`].
pub const FROM_USER: &str = "--from-user";

/// The colours the user's environment asks for. As an argument it is one of four words, so
/// nothing else of that environment comes along.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Screen {
    /// `COLORTERM` says that the terminal has them all.
    pub truecolor: bool,
    /// `NO_COLOR` is set.
    pub no_color: bool,
}

impl Screen {
    const WORDS: [(&str, Screen); 4] = [
        ("indexed", Screen { truecolor: false, no_color: false }),
        ("truecolor", Screen { truecolor: true, no_color: false }),
        ("indexed-off", Screen { truecolor: false, no_color: true }),
        ("truecolor-off", Screen { truecolor: true, no_color: true }),
    ];

    pub fn detect() -> Screen {
        Screen {
            truecolor: Depth::detect() == Depth::TrueColor,
            no_color: std::env::var_os("NO_COLOR").is_some_and(|v| !v.is_empty()),
        }
    }

    fn word(self) -> &'static str {
        Screen::WORDS.iter().find(|(_, screen)| *screen == self).map_or("indexed", |(word, _)| word)
    }

    /// Any other word is the plainest screen: colours are not worth failing for.
    fn of_word(word: &OsStr) -> Screen {
        Screen::WORDS.iter().find(|(w, _)| word == *w).map(|(_, screen)| *screen).unwrap_or_default()
    }

    pub fn depth(self) -> Depth {
        if self.truecolor { Depth::TrueColor } else { Depth::Indexed }
    }
}

/// What came with anemo when sudo ran it for a user.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Asked {
    pub home: PathBuf,
    pub screen: Screen,
}

/// What anemo was started to do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Want {
    /// The screen, controlling the fans.
    Control,
    /// The screen alone (`--view`).
    View,
    /// What needs root, fans or not: `--restore`, or a change to the daemon.
    Root,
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

/// The arguments without [`FROM_USER`], and what came with it when sudo ran anemo. It
/// counts only in front, where [`through_sudo`] puts it.
pub fn asked(args: Vec<OsString>) -> (Option<Asked>, Vec<OsString>) {
    match args.as_slice() {
        [flag, home, screen, rest @ ..] if flag == FROM_USER => {
            (Some(Asked { home: home.into(), screen: Screen::of_word(screen) }), rest.to_vec())
        }
        _ => (None, args),
    }
}

/// Becomes sudo running `anemo` with `args`. Returns only when that fails; otherwise the exit
/// status is sudo's: anemo's own, or a failure when the password was wrong or not given.
pub fn through_sudo(anemo: &Path, args: &[OsString]) -> io::Error {
    sudo(anemo, args).exec()
}

/// `anemo` with `args` as root, to be waited for: through sudo, unless this is `root` already. sudo
/// run by root would say that root asks, and an install then lets nobody else control the fans.
pub fn as_root(anemo: &Path, args: &[OsString], root: bool) -> Command {
    if !root {
        return sudo(anemo, args);
    }
    let mut command = Command::new(anemo);
    command.args(args);
    command
}

/// The terminal without a key that stops a program (Ctrl-Z), until this is dropped.
pub struct NoSuspend {
    tty: PathBuf,
    /// How it was, in stty's own words.
    before: String,
}

impl NoSuspend {
    /// `None` when stty does not do it: the key is then as always.
    pub fn on(tty: PathBuf) -> Option<NoSuspend> {
        let before = String::from_utf8(stty(&tty, &["-g"])?).ok()?.trim().to_owned();
        stty(&tty, &["susp", "undef"])?;
        Some(NoSuspend { tty, before })
    }
}

impl Drop for NoSuspend {
    fn drop(&mut self) {
        stty(&self.tty, &[&self.before]);
    }
}

fn stty(tty: &Path, words: &[&str]) -> Option<Vec<u8>> {
    let out = Command::new("/bin/stty").arg("-f").arg(tty).args(words).output().ok()?;
    out.status.success().then_some(out.stdout)
}

fn sudo(anemo: &Path, args: &[OsString]) -> Command {
    let home = std::env::var_os("HOME").unwrap_or_default();
    let mut command = Command::new(SUDO);
    command.args(sudo_args(anemo, &home, Screen::detect(), args));
    command
}

/// What sudo is run with. `--` ends its own options: nothing after is taken for one.
fn sudo_args(anemo: &Path, home: &OsStr, screen: Screen, args: &[OsString]) -> Vec<OsString> {
    let mut all: Vec<OsString> = vec!["--".into(), anemo.into(), FROM_USER.into(), home.into(), screen.word().into()];
    all.extend_from_slice(args);
    all
}
