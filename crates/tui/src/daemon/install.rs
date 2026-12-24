//! `anemo daemon install`, `uninstall`, `apply` and `status`.
//!
//! launchd runs a copy of anemo that is root's alone, never the one Homebrew has: that one the user
//! can replace, and with it what root runs. The copy, and the curves the daemon follows, are in
//! `/Library/Application Support/anemo`; launchd's description of it, in `/Library/LaunchDaemons`.
//! The copy is called `anemo` like any other, so whoever looks for one by its name finds it.
//!
//! Beside them is who installed it: the one user who may control the fans besides root. It has a file
//! of its own, which only an install writes, so nothing that is asked of the daemon can change it.
//! macOS gives the number of an account that was deleted to a later one, so the account's own id is
//! in there too, and has to be that of the account with the number now.
//!
//! Each file is put in place whole, and each step is right to do again: an install that was cut
//! short is finished by another, or taken away by `uninstall`. The daemon hands the fans back
//! before it is replaced or taken away, and `uninstall` makes sure of it afterwards, under the lease.

#[cfg(test)]
mod tests;

use std::fs::{self, OpenOptions, Permissions};
use std::io::{self, Write as _};
use std::os::unix::fs::{DirBuilderExt as _, OpenOptionsExt as _, PermissionsExt as _};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread::sleep;
use std::time::{Duration, Instant};

use anemo_core::smc::{SmcError, SmcIo};

use super::aside::{self, Asked};
use super::{CRASHED, Status, logfile, remote};
use crate::app::remote::ago;
use crate::config::{self, Curves};
use crate::format;
use crate::lease::{self, Lease, Refused};
use crate::settings::{MAX_FANS, Setting, Settings, SettingsFile};
use crate::system_curves::{self, Place};

/// launchd's name for the daemon.
pub const LABEL: &str = "io.github.dokadev.anemo";
/// What anemo says to do about a daemon of another version.
pub const INSTALL: &str = "anemo daemon install";
/// How long launchd gives the daemon to end before it kills it: longer than handing back fans that
/// refuse takes when that hangs in the end: about 40 s, and 50 s on a Mac so busy that each wait
/// between two tries takes nearly twice as long.
pub const EXIT_TIMEOUT: u32 = 60;
/// How long macOS may take to say which account has a number.
const ACCOUNT_WITHIN: Duration = Duration::from_secs(5);

/// Where things go.
pub struct Places {
    /// The topmost folder checked on the way to each.
    top: PathBuf,
    owner: u32,
    /// The daemon's copy of anemo.
    pub anemo: PathBuf,
    plist: PathBuf,
    log: PathBuf,
    pub lease_dir: PathBuf,
    pub curves: Place,
    settings: SettingsFile,
    /// How long the daemon may take to end, and to start.
    ends_within: Duration,
    starts_within: Duration,
}

impl Places {
    pub fn system() -> Places {
        Places {
            top: "/".into(),
            owner: lease::OWNER,
            anemo: "/Library/Application Support/anemo/anemo".into(),
            plist: format!("/Library/LaunchDaemons/{LABEL}.plist").into(),
            log: logfile::LOG.into(),
            lease_dir: lease::DIR.into(),
            curves: Place::system(),
            settings: SettingsFile::system(),
            ends_within: Duration::from_secs(u64::from(EXIT_TIMEOUT) + 10),
            starts_within: Duration::from_secs(15),
        }
    }

    fn folder(&self) -> &Path {
        self.anemo.parent().unwrap_or(&self.top)
    }

    /// Where the version of the copy is written down.
    fn version(&self) -> PathBuf {
        self.folder().join("version")
    }

    /// Where the user who installed it is written down.
    fn user_file(&self) -> PathBuf {
        self.folder().join("user")
    }

    /// The user who may control the fans besides root: who installed the daemon. `None` is root
    /// alone, also when the file is not root's alone, holds anything else, or when the number is
    /// not that same account's now, or macOS does not say.
    pub fn user(&self, launchd: &impl Launchd) -> Option<u32> {
        let (user, account) = self.written_user()?;
        (launchd.account(user)? == account).then_some(user)
    }

    /// The user who is written down, and the id of the account that had the number then.
    fn written_user(&self) -> Option<(u32, String)> {
        system_curves::check_folders(&self.top, self.folder(), self.owner).ok()?;
        let text = system_curves::read_trusted(&self.user_file(), self.owner).ok()??;
        let (number, account) = text.split_once(' ')?;
        Some((uid(number)?, account.to_owned()))
    }

    /// Where settings go that the daemon which is replaced did not follow.
    fn old_settings(&self) -> PathBuf {
        self.settings.path().with_extension("toml.old")
    }

    /// What writing the settings, the curves and the user leaves when it is cut short (`config::partial_path`).
    fn partials(&self) -> Vec<PathBuf> {
        let ours = |name: &str| {
            let rest = ["settings.toml.", "curves.toml.", "user.toml."].iter().find_map(|file| name.strip_prefix(file));
            let pid = rest.and_then(|rest| rest.strip_suffix(".partial"));
            pid.is_some_and(|pid| pid.parse::<u32>().is_ok())
        };
        let entries = fs::read_dir(self.folder()).into_iter().flatten().flatten();
        entries.filter(|entry| entry.file_name().to_str().is_some_and(ours)).map(|entry| entry.path()).collect()
    }

    /// The version of the daemon's copy: `None` when there is none, `Some(None)` when it is not
    /// known. It is what `install` wrote down, and counts only in a folder that is root's alone. The
    /// copy is not run to find out: whoever asks may be root, and has not checked it.
    pub fn installed(&self) -> Option<Option<String>> {
        self.anemo.symlink_metadata().ok()?;
        let safe = system_curves::check_folders(&self.top, self.folder(), self.owner);
        let written = safe.and_then(|()| system_curves::read_trusted(&self.version(), self.owner));
        Some(written.ok().flatten().and_then(|text| plain(&text)))
    }
}

/// What is asked of the Mac besides files.
pub trait Launchd {
    /// Whether launchd has the daemon, running or not. `None` when it does not say either.
    fn has_it(&self) -> Option<bool>;
    /// Starts it, now and with each start of the Mac.
    fn start(&self, plist: &Path) -> Result<(), String>;
    /// Tells it to end, and forgets it.
    fn stop(&self) -> Result<(), String>;
    /// The version an anemo says it is.
    fn version(&self, anemo: &Path) -> Option<String>;
    /// The user who runs this through sudo, when one does.
    fn user(&self) -> Option<u32>;
    /// The id of the account that has this number now, which no other ever has.
    fn account(&self, user: u32) -> Option<String>;
}

/// The real one.
pub struct Launchctl;

impl Launchctl {
    fn run(args: &[&str]) -> Result<(), String> {
        let out = Command::new("/bin/launchctl").args(args).output().map_err(|e| format!("launchctl: {e}"))?;
        if out.status.success() {
            return Ok(());
        }
        let why = String::from_utf8_lossy(&out.stderr).trim().replace('\n', " · ");
        Err(format!("launchctl {}: {why} ({})", args[0], out.status))
    }
}

impl Launchd for Launchctl {
    fn has_it(&self) -> Option<bool> {
        let service = format!("system/{LABEL}");
        let out = Command::new("/bin/launchctl").args(["print", &service]).output().ok()?;
        found(out.status.success(), &String::from_utf8_lossy(&out.stderr))
    }

    fn start(&self, plist: &Path) -> Result<(), String> {
        // One that was disabled would not start.
        Launchctl::run(&["enable", &format!("system/{LABEL}")])?;
        Launchctl::run(&["bootstrap", "system", &plist.to_string_lossy()])
    }

    fn stop(&self) -> Result<(), String> {
        Launchctl::run(&["bootout", &format!("system/{LABEL}")])
    }

    fn version(&self, anemo: &Path) -> Option<String> {
        let out = Command::new(anemo).arg("--version").env_clear().output().ok().filter(|o| o.status.success())?;
        plain(std::str::from_utf8(&out.stdout).ok()?.trim().strip_prefix("anemo ")?)
    }

    fn user(&self) -> Option<u32> {
        // sudo sets it itself, whatever the user's environment has.
        uid(&std::env::var("SUDO_UID").ok()?)
    }

    fn account(&self, user: u32) -> Option<String> {
        let mut command = Command::new("/usr/bin/dsmemberutil");
        command.args(["getuuid", "-u", &user.to_string()]).env_clear().stdin(Stdio::null()).stderr(Stdio::null());
        let mut child = command.stdout(Stdio::piped()).spawn().ok()?;
        // A directory on the network may not answer.
        if wait(ACCOUNT_WITHIN, || !matches!(child.try_wait(), Ok(None))).is_none() {
            let _ = child.kill();
        }
        let out = child.wait_with_output().ok().filter(|out| out.status.success())?;
        account_id(std::str::from_utf8(&out.stdout).ok()?)
    }
}

/// What `launchctl print` says of a service: that it has it, that it does not, or, for any other
/// failure, neither. It goes by the words: which exit status means that is written nowhere.
fn found(success: bool, stderr: &str) -> Option<bool> {
    if success { Some(true) } else { stderr.to_lowercase().contains("could not find service").then_some(false) }
}

/// Whether a daemon of this version goes by the curves alone: it knows no settings, and no windows.
fn is_0_4(version: &str) -> bool {
    version.starts_with("0.4.")
}

/// A version, when it looks like one.
fn plain(version: &str) -> Option<String> {
    let version = version.trim();
    let fits = |c: char| c.is_ascii_alphanumeric() || ".-+".contains(c);
    (!version.is_empty() && version.len() < 40 && version.chars().all(fits)).then(|| version.to_owned())
}

/// A user's number, when it is a plain one. Not root's, nor `nobody`'s, nor -1, with which `chown`
/// leaves the owner as it is.
fn uid(text: &str) -> Option<u32> {
    text.parse().ok().filter(|uid: &u32| uid.to_string() == text && ![0, u32::MAX - 1, u32::MAX].contains(uid))
}

/// An account's id, when it is one. For a number without an account macOS makes one up from it.
fn account_id(text: &str) -> Option<String> {
    let id = text.trim();
    let fits = id.len() == 36 && id.chars().all(|c| c.is_ascii_hexdigit() || c == '-');
    (fits && !id.starts_with("FFFFEEEE-DDDD-CCCC-BBBB-AAAA")).then(|| id.to_owned())
}

/// launchd's description of the daemon: started with the Mac, and again when it ends badly.
fn plist(anemo: &Path) -> String {
    let anemo = anemo.to_string_lossy().replace('&', "&amp;").replace('<', "&lt;");
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
	<key>Label</key>
	<string>{LABEL}</string>
	<key>ProgramArguments</key>
	<array>
		<string>{anemo}</string>
		<string>daemon</string>
		<string>run</string>
		<string>--log</string>
	</array>
	<key>RunAtLoad</key>
	<true/>
	<key>KeepAlive</key>
	<dict>
		<key>SuccessfulExit</key>
		<false/>
	</dict>
	<key>ThrottleInterval</key>
	<integer>10</integer>
	<key>ExitTimeOut</key>
	<integer>{EXIT_TIMEOUT}</integer>
	<key>ProcessType</key>
	<string>Interactive</string>
	<key>Umask</key>
	<integer>18</integer>
</dict>
</plist>
"#
    )
}

/// Puts a file in place whole, readable by all and writable by its owner. `check` sees it before.
fn put(path: &Path, bytes: &[u8], mode: u32, check: impl FnOnce(&Path) -> Result<(), String>) -> Result<(), String> {
    let named = |e: io::Error| format!("{}: {e}", path.display());
    let new = new_name(path);
    remove(&new)?;
    let write = || -> io::Result<()> {
        let mut file = OpenOptions::new().write(true).create_new(true).mode(mode).open(&new)?;
        file.write_all(bytes)?;
        // Whatever the umask is.
        file.set_permissions(Permissions::from_mode(mode))?;
        file.sync_all()
    };
    let put = write().map_err(named).and_then(|()| check(&new)).and_then(|()| fs::rename(&new, path).map_err(named));
    if put.is_err() {
        let _ = fs::remove_file(&new);
    }
    put
}

fn new_name(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(".new");
    name.into()
}

/// Removes a file; a missing one is fine.
fn remove(path: &Path) -> Result<(), String> {
    match fs::remove_file(path) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(format!("{}: {e}", path.display())),
        _ => Ok(()),
    }
}

/// Lets everybody read a file that was just written, whatever the umask is.
fn readable(path: &Path) -> Result<(), String> {
    fs::set_permissions(path, Permissions::from_mode(0o644)).map_err(|e| format!("{}: {e}", path.display()))
}

/// Installs the daemon, or puts this anemo in place of the one it runs. `source` is this anemo, of
/// `version`; `own` the curves of the user who asks for it, which the daemon gets when it has none
/// yet. Settings that are there stay as they are, when the daemon followed them: one of 0.4 did not,
/// and one that was removed or is of an unknown version may not have, so they are put aside then. Held
/// anew, a low speed from long ago would be a surprise. Without any they are made from the curves.
/// Whoever installs it is the one who may control the fans from then on. When it goes wrong after the
/// old daemon ended, `back` makes sure that that one left no fan held: nobody else would.
pub fn install(
    places: &Places,
    launchd: &impl Launchd,
    (source, version): (&Path, &str),
    own: &Curves,
    back: impl FnOnce() -> Result<Back, String>,
    say: &mut dyn FnMut(String),
) -> Result<(), String> {
    // All that can be found wrong is, before anything is changed.
    let text = |e: io::Error| e.to_string();
    let launch_daemons = places.plist.parent().unwrap_or(&places.top);
    system_curves::check_folders(&places.top, launch_daemons, places.owner).map_err(text)?;
    match fs::DirBuilder::new().mode(0o755).create(places.folder()) {
        Err(e) if e.kind() != io::ErrorKind::AlreadyExists => {
            return Err(format!("{}: {e}", places.folder().display()));
        }
        _ => {}
    }
    system_curves::check_folders(&places.top, places.folder(), places.owner).map_err(text)?;
    // Whatever the umask is, and was at an install before.
    fs::set_permissions(places.folder(), Permissions::from_mode(0o755)).map_err(text)?;
    let theirs = places.curves.read().map_err(|why| format!("{why}: remove it, and install again"))?;
    // A fan there cannot be is left out: a file of too many could not be written.
    let own = &Curves { fans: own.fans.clone().into_iter().filter(|(fan, _)| *fan < MAX_FANS).collect() };
    let before = places.installed();
    let followed = before.as_ref().and_then(Option::as_ref).is_some_and(|version| !is_0_4(version));
    if followed {
        places.settings.read().map_err(|why| format!("{why}: remove it, and install again"))?;
    }
    let anemo = fs::read(source).map_err(|e| format!("{}: {e}", source.display()))?;
    let (user, user_before) = (launchd.user(), places.written_user().map(|(user, _)| user));
    let account = user.and_then(|user| Some((user, launchd.account(user)?)));

    // The new one is there, and runs, before the old one is stopped.
    let copy = places.anemo.with_extension("copy");
    put(&copy, &anemo, 0o755, |new| match launchd.version(new) {
        Some(found) if found == version => Ok(()),
        found => Err(format!("the copy says it is {}, not {version}", found.as_deref().unwrap_or("nothing"))),
    })?;
    if launchd.has_it() != Some(false) {
        say("stopping the daemon that runs, which hands the fans back first…".into());
        stop(places, launchd)?;
    }
    if aside::runs(&places.lease_dir, places.owner) {
        return Err("another anemo daemon runs, which launchd did not start: end it first".into());
    }
    let mut replace = || -> Result<(Settings, bool), String> {
        // Before the new one can run: it must not go by who installed the old one.
        match &account {
            Some((user, id)) => {
                config::write_file(&places.user_file(), &format!("{user} {id}"))
                    .map_err(|e| format!("{}: {e}", places.user_file().display()))?;
                readable(&places.user_file())?;
            }
            None => remove(&places.user_file())?,
        }
        // Said at once: it is so whatever goes wrong from here on.
        say(who_may(user, account.is_some(), user_before));
        // While the old one is still there, so an install that is cut short here does it again.
        if !followed {
            let old = places.old_settings();
            match fs::rename(places.settings.path(), &old) {
                Ok(()) => say(format!(
                    "the settings from before are not used, as the daemon there was last did not go by them: they are in {}",
                    old.display()
                )),
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => return Err(format!("{}: {e}", places.settings.path().display())),
            }
        }
        // For as long as the two may not fit, the version is not known.
        remove(&places.version())?;
        fs::rename(&copy, &places.anemo).map_err(|e| format!("{}: {e}", places.anemo.display()))?;
        put(&places.version(), version.as_bytes(), 0o644, |_| Ok(()))?;
        if theirs.is_none() {
            places.curves.write(own).map_err(text)?;
            readable(&places.curves.file())?;
        }
        // Read only now: the daemon that ran may have written them until it ended.
        let (settings, had) = match places.settings.read()? {
            Some(settings) => (settings, true),
            None => {
                let new = Settings::default().with_curves(theirs.as_ref().unwrap_or(own), super::unix_now());
                places.settings.write(&new).map_err(text)?;
                (new, theirs.is_some())
            }
        };
        readable(&places.settings.path())?;
        put(&places.plist, plist(&places.anemo).as_bytes(), 0o644, |_| Ok(()))?;
        launchd.start(&places.plist)?;
        wait(places.starts_within, || aside::runs(&places.lease_dir, places.owner)).ok_or_else(|| {
            format!("launchd started the daemon, but it does not answer: see {}", places.log.display())
        })?;
        Ok((settings, had))
    };
    let (settings, had) = replace().map_err(|why| match back() {
        Ok(back) => format!("{why} · {}", back.words()),
        Err(held) => format!("{why} · {held}"),
    })?;

    say(match before.flatten() {
        Some(old) if old != version => format!("installed: anemo {version}, in place of {old}"),
        _ => format!("installed: anemo {version}"),
    });
    let mut custom = Vec::new();
    let mut fixed = Vec::new();
    for (fan, state) in settings.fans() {
        match state.setting {
            Setting::Mac => {}
            Setting::Fixed(rpm) => fixed.push(format!("fan {fan} at {} rpm", rpm.get())),
            Setting::Custom => custom.push(fan.to_string()),
        }
    }
    if custom.is_empty() && fixed.is_empty() {
        say("it follows no curve yet: have a fan follow one in anemo, and it goes on with it".into());
    }
    if !custom.is_empty() {
        let whose = if had { "goes on with the curves it had" } else { "follows your curves" };
        say(format!("it {whose}: fan {}", custom.join(", ")));
    }
    if !fixed.is_empty() {
        say(format!("it goes on holding {}", fixed.join(", ")));
    }
    let whom = match &account {
        Some((user, _)) => format!("for user {user} without a password"),
        None => "with sudo only".into(),
    };
    say(format!(
        "anemo now changes the fans through the daemon, {whom}. They go on as they are set with no window open, a Fixed speed too"
    ));
    say("quit any anemo older than 0.3 that is still open: it does not know of the daemon".into());
    Ok(())
}

/// Who may control the fans now, and who may no longer, in words. `user` installed it, and is `known`
/// when macOS said which account that is.
fn who_may(user: Option<u32>, known: bool, before: Option<u32>) -> String {
    let now = user.filter(|_| known);
    let no_longer = before.filter(|_| now != before).map(|old| format!("; user {old} no longer may"));
    let who = match (now, user) {
        (Some(user), _) => format!("you, user {user}, may control the fans through it without a password"),
        (None, Some(user)) => format!(
            "only root may control the fans through it: macOS does not say which account user {user} is; install again to try anew"
        ),
        (None, None) => {
            "only root may control the fans through it: it was not a user who installed it through sudo".into()
        }
    };
    who + &no_longer.unwrap_or_default()
}

/// The fans that are to be followed, in words.
fn follows(curves: &Curves) -> String {
    let fans: Vec<String> = curves.fans.iter().filter(|(_, f)| f.follow).map(|(i, _)| i.to_string()).collect();
    fans.join(", ")
}

/// Waits until `done`, `within` that time.
fn wait(within: Duration, mut done: impl FnMut() -> bool) -> Option<()> {
    let until = Instant::now() + within;
    loop {
        if done() {
            return Some(());
        }
        if Instant::now() >= until {
            return None;
        }
        sleep(within.min(Duration::from_millis(200)) / 4);
    }
}

/// Has launchd stop the daemon and forget it, and waits for that. When launchd does not say whether
/// it has it, the daemon's socket tells: it answers for as long as the process is there, one that
/// hangs too. Whether it is certain: launchd stopped it, or says that it does not have it.
fn stop(places: &Places, launchd: &impl Launchd) -> Result<bool, String> {
    let told = launchd.stop();
    let gone = || match launchd.has_it() {
        Some(has) => !has,
        None => !aside::runs(&places.lease_dir, places.owner),
    };
    // It may say that it could not, and be at it still.
    match (wait(places.ends_within, gone), told) {
        (Some(()), told) => Ok(told.is_ok() || launchd.has_it() == Some(false)),
        (None, Err(why)) => Err(format!("the daemon could not be stopped: {why}")),
        (None, Ok(())) => Err("the daemon does not end".into()),
    }
}

/// Takes away all that `install` put there, and what the daemon wrote. First the daemon is stopped,
/// and kept from starting with the Mac; then the fans are made sure of; and only once they are back
/// the rest goes, so until then it can be run again as it was. What went wrong comes back, each in
/// words. The user's own curves stay as they are: what they changed in anemo is in there as well.
pub fn uninstall(
    places: &Places,
    launchd: &impl Launchd,
    back: impl FnOnce() -> Result<Back, String>,
    say: &mut dyn FnMut(String),
) -> Result<(), Vec<String>> {
    let mut wrong = Vec::new();
    let mut ended = true;
    if launchd.has_it() != Some(false) {
        say("stopping the daemon, which hands the fans back first…".into());
        match stop(places, launchd) {
            Ok(certain) => ended = certain,
            Err(why) => wrong.push(why),
        }
    }
    // Nothing is removed through a folder that somebody else could have put there. `/var` is a link
    // of the Mac's own: of the lease's folder only itself is looked at.
    let safe = |path: &Path| {
        let folder = path.parent().unwrap_or(&places.top);
        let Ok(meta) = fs::symlink_metadata(folder) else { return true };
        if folder == places.lease_dir {
            lease::check(folder, meta.is_dir(), &meta, places.owner).is_ok()
        } else {
            places.log.starts_with(folder) || system_curves::check_folders(&places.top, folder, places.owner).is_ok()
        }
    };
    let socket = places.lease_dir.join(remote::SOCKET);
    let take_away = |paths: &[PathBuf], wrong: &mut Vec<String>| {
        for path in paths {
            if safe(path) {
                let removed = if *path == socket {
                    // Its user may have set a flag on it that keeps it there.
                    remote::server::remove(path, places.owner).map_err(|e| format!("{}: {e}", path.display()))
                } else {
                    remove(path)
                };
                wrong.extend(removed.err());
            } else {
                wrong.push(format!("{} is left: its folder is not root's alone", path.display()));
            }
        }
    };
    take_away(&[places.plist.clone(), new_name(&places.plist)], &mut wrong);
    if wrong.is_empty() {
        match back() {
            // Whoever has the fans may be the daemon.
            Ok(Back::Busy) if !ended => wrong.push(
                "it is not certain that the daemon ended, and an anemo holds the fans: quit anemo if it is open, else restart the Mac"
                    .into(),
            ),
            Ok(back) => say(back.words().into()),
            Err(why) => wrong.push(why),
        }
    }
    if !wrong.is_empty() {
        wrong.push("the rest is left for another try: anemo daemon uninstall".into());
        return Err(wrong);
    }

    let copy = places.anemo.with_extension("copy");
    let mut rest = vec![places.anemo.clone(), new_name(&copy), copy, places.curves.file()];
    rest.extend([new_name(&places.version()), places.version()]);
    let settings = places.settings.path();
    // The daemon puts settings it cannot read aside.
    rest.extend([settings.with_extension("toml.unreadable"), places.old_settings(), settings, places.user_file()]);
    rest.extend(places.partials());
    rest.extend([places.log.clone(), logfile::before(&places.log)]);
    // Not the lock, which every anemo must find, nor the marker, which says that a fan may be held.
    rest.extend(
        ["status.toml", "starts", "hangs", "at-max", aside::SOCKET, remote::SOCKET]
            .map(|name| places.lease_dir.join(name)),
    );
    take_away(&rest, &mut wrong);
    match fs::remove_dir(places.folder()) {
        Err(e) if e.kind() == io::ErrorKind::DirectoryNotEmpty => {
            say(format!("{} stays: there is something else in it", places.folder().display()));
        }
        Err(e) if e.kind() != io::ErrorKind::NotFound => {
            wrong.push(format!("{}: {e}", places.folder().display()));
        }
        _ => {}
    }
    if wrong.is_empty() { Ok(()) } else { Err(wrong) }
}

/// What became of the fans of a daemon that ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Back {
    /// It had none.
    NoneHeld,
    Returned,
    /// Another anemo has the lease.
    Busy,
}

impl Back {
    fn words(self) -> &'static str {
        match self {
            Back::NoneHeld => "no fan is held by the daemon",
            Back::Returned => "the fans are handed back, and read so",
            Back::Busy => "an anemo controls the fans, and hands them back as it ends",
        }
    }
}

/// Makes sure that no fan is held any more by a daemon that ended.
pub fn hand_back<S: SmcIo>(
    places: &Places,
    boot: Option<String>,
    open: impl FnOnce() -> Result<S, SmcError>,
) -> Result<Back, String> {
    if !places.lease_dir.join(lease::MARKER).exists() {
        return Ok(Back::NoneHeld);
    }
    let still = "a fan may be held still: run anemo --restore, or restart the Mac";
    let smc = open().map_err(|e| format!("{}; {still}", crate::describe(&e)))?;
    match Lease::take(&smc, &places.lease_dir, places.owner, boot, |_| {}) {
        Ok(taken) if taken.stuck.is_empty() => Ok(Back::Returned),
        Ok(taken) => {
            let keys: Vec<String> = taken.stuck.iter().map(|(key, e)| format!("{key} ({e})")).collect();
            Err(format!("{} did not go back; {still}", keys.join(", ")))
        }
        // The marker is its own.
        Err(Refused::Busy) => Ok(Back::Busy),
        Err(Refused::Unusable(e)) => Err(format!("{e}; {still}")),
    }
}

/// Has the daemon follow `own`, the curves of the user who asks for it, from now on.
pub fn apply(places: &Places, own: &Curves, within: Duration, say: &mut dyn FnMut(String)) -> Result<(), String> {
    if places.curves.read()?.is_none() {
        return Err(format!("there is no daemon to give them to: {INSTALL}"));
    }
    // It reads them anew once it goes on.
    let asked = aside::ask(&places.lease_dir, places.owner, within, || {});
    places.curves.write(own).map_err(|e| e.to_string())?;
    let follows = follows(own);
    let what =
        if follows.is_empty() { "follows no curve".into() } else { format!("follows your curves: fan {follows}") };
    match asked {
        Asked::Aside(_) => say(format!("the daemon {what}")),
        Asked::NoDaemon => say(format!("saved: the daemon {what} once it runs, which it does not now")),
        Asked::Not { why, .. } => {
            return Err(format!("saved, but the daemon goes by them only once it starts anew: {why}"));
        }
    }
    Ok(())
}

/// What is known of the daemon, in words, and whether it is installed and runs. Needs no root:
/// everything it goes by can be read by all.
pub fn status(places: &Places, launchd: &impl Launchd, version: &str, told: Option<Status>) -> (Vec<String>, bool) {
    let mut words = Vec::new();
    let runs = told.is_some() || launchd.has_it() == Some(true);
    let installed = places.installed();
    let old = installed.as_ref().and_then(Option::as_ref).is_some_and(|version| is_0_4(version));
    match installed {
        None if runs => words.push("not installed, but one runs".into()),
        None => return (vec![format!("not installed: {INSTALL}")], false),
        Some(installed) => {
            let installed = installed.unwrap_or_else(|| "of an unknown version".into());
            words.push(format!("installed: anemo {installed}"));
            if installed != version {
                words.push(format!("this anemo is {version}, and works with it; to have it run this one: {INSTALL}"));
            }
            if !places.plist.exists() {
                words.push(format!("the install was not finished: {INSTALL}, or anemo daemon uninstall"));
            }
        }
    }
    match &told {
        Some(told) => {
            words.push(format!(
                "runs, pid {}{}",
                told.pid,
                match told.state.as_str() {
                    "running" => "",
                    "aside" => ": standing aside for an anemo with a screen",
                    "idle" => ": it holds no fan",
                    CRASHED =>
                        ": it ended badly too often lately, and leaves the fans to the Mac until it is started anew",
                    _ => ": doing something this anemo does not know",
                }
            ));
            if told.state == CRASHED {
                words.push(format!("why is in {}; to start it anew: {INSTALL}", places.log.display()));
            }
            if told.hot {
                words.push("a sensor is too hot: the fans it holds are at their maximum".into());
            }
        }
        None => words.push(match launchd.has_it() {
            Some(true) => {
                format!("launchd has it, but it does nothing with the fans now: see {}", places.log.display())
            }
            Some(false) => format!("does not run: {INSTALL} starts it"),
            None => "launchd does not say whether it has it, and it says nothing itself".into(),
        }),
    }
    if let Err(why) = system_curves::check_folders(&places.top, places.folder(), places.owner)
        && why.kind() != io::ErrorKind::NotFound
    {
        words.push(format!("not safe: {why}"));
    }
    if old {
        words.extend(told.iter().flat_map(|told| &told.fans).map(|(fan, how)| format!("fan {fan}: {how}")));
        words.push(match places.curves.read() {
            Ok(Some(curves)) if follows(&curves).is_empty() => "its curves: none is followed".into(),
            Ok(Some(curves)) => format!("its curves: followed by fan {}", follows(&curves)),
            Ok(None) => "it has no curves".into(),
            Err(why) => format!("its curves are not used: {why}"),
        });
        return (words, runs);
    }
    let settings = match places.settings.read() {
        Ok(settings) => settings.unwrap_or_default(),
        Err(why) => {
            words.push(format!("its settings are not used, and every fan is left to the Mac: {why}"));
            Settings::default()
        }
    };
    words.extend(fans(&settings, told.as_ref(), &places.log));
    words.push(match places.user(launchd) {
        Some(user) => format!("user {user} may control the fans without a password, and root"),
        None => "only root may control the fans".into(),
    });
    (words, runs)
}

/// How each fan is set, and what the daemon says that it does now, in words.
fn fans(settings: &Settings, told: Option<&Status>, log: &Path) -> Vec<String> {
    let its = |fan: u8| told.and_then(|told| told.fans.get(&fan.to_string())).map(String::as_str);
    let idle = told.is_some_and(|told| told.state == "idle");
    let mut words = Vec::new();
    let mut left = false;
    for fan in 0..MAX_FANS {
        let state = settings.fan(fan);
        if state.setting == Setting::Mac && its(fan).is_none() && settings.fans().all(|(set, _)| set != fan) {
            continue;
        }
        let set = match state.setting {
            Setting::Mac => "Mac".into(),
            Setting::Fixed(rpm) => {
                let since = state.since.map(|then| format!(" for {}", ago(then))).unwrap_or_default();
                format!("Fixed at {} rpm{since}", format::rpm(rpm.get()))
            }
            Setting::Custom => "its own curve".into(),
        };
        let now = match its(fan) {
            // Its speed and since when are said already.
            Some(how) if how.starts_with("held at its speed") => "; held at its speed".into(),
            Some("with the Mac") if state.setting == Setting::Mac => String::new(),
            Some(how) => format!("; now {how}"),
            None if idle && state.setting != Setting::Mac => {
                left = true;
                "; now with the Mac".into()
            }
            None => String::new(),
        };
        words.push(format!("fan {fan}: set to {set}{now}"));
    }
    if words.is_empty() {
        words.push("every fan is set to Mac".into());
    }
    if left {
        words.push(format!("why a fan is with the Mac now is in {}", log.display()));
    }
    words
}
