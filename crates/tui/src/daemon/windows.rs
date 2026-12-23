//! What the daemon has to do with windows (`remote`): that it alone listens for them, who may
//! control the fans, and how things stand, as they are told.
//!
//! The socket is open from the start on and in whatever state the daemon is, so that a window can say
//! why no fan is held. It must not take the place of a living daemon's, so the daemon first takes a
//! lock of its own, `daemon.lock`, which it has until its process is gone. That file is never removed:
//! whoever opens it must lock the same one. Who does not get it is a second daemon, and ends.
//!
//! Who may control the fans is looked at again and again: an account can be deleted, and its number
//! given to another person. The windows of a user who no longer may are closed.
//!
//! No fan depends on any of this. What cannot be opened is tried again later.

#[cfg(test)]
mod tests;

use std::collections::BTreeMap;
use std::fs::{File, OpenOptions, TryLockError};
use std::io;
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use anemo_core::control::{ControlError, ControlStatus, FanControl};
use tokio::sync::mpsc;
use tokio::time::Instant;

use super::remote::server::{Asks, Server, Who};
use super::remote::wire::{Ask, Fan, Now, Overruled, State};
use super::{Log, at, keep::Keep, unix_now};
use crate::lease;
use crate::settings::Setting;

/// How long the first answer to who may control the fans is waited for before the socket opens.
const USER_WITHIN: Duration = Duration::from_secs(10);
const LOCK: &str = "daemon.lock";
/// `O_NOFOLLOW` on macOS: opening a symbolic link fails.
const O_NOFOLLOW: i32 = 0x100;
/// How many times the lock is looked at before it is taken for a living daemon's: a process that is
/// being started can have it a moment longer.
const LOOKS: u32 = 4;
/// How long before what could not be opened is tried again: at first, and at most.
const AGAIN_FIRST: Duration = Duration::from_secs(5);
const AGAIN_LONGEST: Duration = Duration::from_secs(5 * 60);

/// How often who may control the fans is looked at.
pub const USER_EVERY: Duration = Duration::from_secs(60);
/// When a user who might is not confirmed, it is looked at again this soon, and so many times in a row
/// until that user no longer may: macOS can fail to say for a moment.
const USER_AGAIN: Duration = Duration::from_secs(5);
const USER_DOUBTS: u32 = 3;

/// Says which user may control the fans besides root. It can take seconds.
pub type User = Arc<dyn Fn() -> Option<u32> + Send + Sync>;

/// Takes the daemon's lock. `None` when another daemon has it.
pub fn lock(dir: &Path, owner: u32) -> io::Result<Option<File>> {
    lease::folder(dir, owner)?;
    let path = dir.join(LOCK);
    let mut options = OpenOptions::new();
    options.read(true).write(true).create(true).truncate(false).mode(0o600).custom_flags(O_NOFOLLOW);
    let file = options.open(&path)?;
    let meta = file.metadata()?;
    lease::check(&path, meta.is_file(), &meta, owner)?;
    for look in 1.. {
        match file.try_lock() {
            Ok(()) => return Ok(Some(file)),
            Err(TryLockError::WouldBlock) if look < LOOKS => thread::sleep(lease::LOOK_EVERY),
            Err(TryLockError::WouldBlock) => break,
            Err(TryLockError::Error(e)) => return Err(e),
        }
    }
    Ok(None)
}

/// The user who may control the fans, going by what was found again and again.
#[derive(Default)]
struct Known {
    user: Option<u32>,
    asked: bool,
    doubts: u32,
}

impl Known {
    /// Whether that changes who may, or is the first answer; and whether there is no reason to look
    /// again soon.
    fn found(&mut self, found: Option<u32>) -> (bool, bool) {
        self.doubts = if found.is_none() && self.user.is_some() { self.doubts + 1 } else { 0 };
        let user = if (1..USER_DOUBTS).contains(&self.doubts) { self.user } else { found };
        let news = !self.asked || user != self.user;
        (self.user, self.asked) = (user, true);
        // Early after a start of the Mac accounts may not be known yet.
        (news, found.is_some())
    }
}

pub struct Windows {
    dir: PathBuf,
    owner: u32,
    lock: Option<File>,
    open: Option<(Server, Asks)>,
    /// Who may, at first and whenever that changes.
    users: mpsc::Receiver<Option<u32>>,
    user: Option<u32>,
    /// When to try to open it (again).
    open_at: Option<Instant>,
    pause: Duration,
    seen: Seen,
}

/// How the fans were last seen, and what goes before how they are set.
#[derive(Default)]
struct Seen {
    fans: BTreeMap<u8, (Now, Option<u8>)>,
    /// When a fan that is not held is asked for again, as the scheduler has it and since 1970.
    again: BTreeMap<u8, (std::time::Instant, u64)>,
    overruled: Option<Overruled>,
    until: Option<u64>,
}

impl Windows {
    /// With the daemon's lock, when it could be taken. The socket opens once it is known who may
    /// control the fans, or that this is not known yet, or neither in time.
    pub fn new(dir: &Path, owner: u32, lock: Option<File>, user: User, every: Duration) -> Windows {
        let (tell, users) = mpsc::channel(1);
        let asking = move || {
            let mut who = Known::default();
            loop {
                let (news, sure) = who.found(user());
                if news && tell.blocking_send(who.user).is_err() {
                    return;
                }
                thread::sleep(if sure { every } else { every.min(USER_AGAIN) });
                if tell.is_closed() {
                    return;
                }
            }
        };
        let asked = thread::Builder::new().name("user".into()).spawn(asking).is_ok();
        Windows {
            dir: dir.into(),
            owner,
            lock,
            open: None,
            users,
            user: None,
            open_at: Some(Instant::now() + if asked { USER_WITHIN } else { Duration::ZERO }),
            pause: AGAIN_FIRST,
            seen: Seen::default(),
        }
    }

    /// The next request, not before `from`; meanwhile the socket is opened when it can be. When this
    /// is dropped before, nothing is lost.
    pub async fn next(&mut self, from: Instant, keep: &Keep, log: &mut Log<'_>) -> Ask {
        loop {
            let asks = self.open.as_mut().map(|(_, asks)| asks);
            let request = async {
                tokio::time::sleep_until(from).await;
                match asks {
                    Some(asks) => asks.next().await,
                    None => std::future::pending().await,
                }
            };
            tokio::select! {
                Some(ask) = request => return ask,
                Some(user) = self.users.recv() => {
                    let added = let_in(self.user, user);
                    if let (Some(user), Some((server, _))) = (added, &self.open)
                        && server.allow(user).is_ok()
                    {
                        self.user = Some(user);
                    } else if user != self.user || self.open.is_none() {
                        self.user = user;
                        // Every window is cut off. Those that may connect again.
                        self.open = None;
                        self.open(keep, log);
                    }
                }
                () = at(self.open_at) => self.open(keep, log),
            }
        }
    }

    fn open(&mut self, keep: &Keep, log: &mut Log<'_>) {
        match self.try_open() {
            Ok(open) => {
                self.open = Some(open);
                (self.open_at, self.pause) = (None, AGAIN_FIRST);
                self.show(keep);
            }
            Err(e) => {
                log.say(format!("windows cannot reach it, which is tried again: {e}"));
                self.open_at = Some(Instant::now() + self.pause);
                self.pause = (self.pause * 2).min(AGAIN_LONGEST);
            }
        }
    }

    fn try_open(&mut self) -> io::Result<(Server, Asks)> {
        if self.lock.is_none() {
            self.lock = lock(&self.dir, self.owner)?;
        }
        if self.lock.is_none() {
            return Err(io::Error::other("another daemon runs"));
        }
        Server::start(&self.dir, Who { owner: self.owner, user: self.user })
    }

    /// No fan is held, for this reason when they are to be, and for so long when that is known.
    pub fn rest(&mut self, why: Option<Overruled>, left: Option<Duration>, keep: &Keep) {
        let until = left.map(|left| unix_now() + left.as_secs());
        self.seen = Seen { overruled: why, until, ..Seen::default() };
        self.show(keep);
    }

    /// How the fans are seen now. `elsewhere`: which read manual, in a reading that came with it.
    /// `again`: when a fan is asked for again.
    pub fn saw(
        &mut self,
        status: &ControlStatus,
        elsewhere: Option<&dyn Fn(u8) -> bool>,
        again: &dyn Fn(u8) -> Option<std::time::Instant>,
        why: Option<Overruled>,
        keep: &Keep,
    ) {
        let old = std::mem::take(&mut self.seen);
        for &(index, state) in &status.fans {
            // Without a reading, what was so is so still: one just handed back may have read so then.
            let was = || old.fans.get(&index).is_some_and(|(now, _)| *now == Now::Elsewhere);
            let manual = elsewhere.map_or_else(was, |elsewhere| elsewhere(index));
            self.seen.fans.insert(index, (now(state, manual, status.unlocked), status.with(index)));
            if let Some(then) = again(index) {
                // Worked out once: it would differ by a second now and then.
                let known = old.again.get(&index).filter(|(known, _)| *known == then).map(|(_, at)| *at);
                let left = then.saturating_duration_since(std::time::Instant::now());
                self.seen.again.insert(index, (then, known.unwrap_or_else(|| unix_now() + left.as_secs())));
            }
        }
        self.seen.overruled = why;
        self.show(keep);
    }

    /// Tells the windows how things stand, unless they were told just that.
    pub fn show(&self, keep: &Keep) {
        if let Some((server, _)) = &self.open {
            server.publish(&self.state(keep));
        }
    }

    fn state(&self, keep: &Keep) -> State {
        let settings = keep.settings();
        let indexes: Vec<u8> = match keep.count {
            Some(count) => (0..count).collect(),
            // Until the SMC said, those that were ever set.
            None => settings.fans().map(|(index, _)| index).collect(),
        };
        let fan = |index| {
            let its = settings.fan(index);
            let (now, along) = self.seen.fans.get(&index).copied().unwrap_or((Now::Mac, None));
            // Along with another, one that waits is held all the same.
            let waits = keep.waits(index) && matches!(now, Now::Mac | Now::AtMinimum);
            let now = if waits { Now::TakenTooOften } else { now };
            let again = self.seen.again.get(&index).map(|(_, at)| *at).filter(|_| its.setting != Setting::Mac);
            let again = if waits { Some(keep.waiting_until()) } else { again };
            Fan { index, setting: Some(its.setting), curve: its.curve, since: its.since, now, along, again }
        };
        State {
            revision: settings.revision(),
            fans: indexes.into_iter().map(fan).collect(),
            overruled: self.seen.overruled.or(keep.unknown().then_some(Overruled::BadSettings)),
            until: self.seen.until,
        }
    }
}

/// The user to let in at the open socket, when only root could so far. After any other user the
/// windows are all closed: they may be that one's.
fn let_in(so_far: Option<u32>, found: Option<u32>) -> Option<u32> {
    found.filter(|_| so_far.is_none())
}

fn now(state: FanControl, manual: bool, runs_none: bool) -> Now {
    match state {
        state if manual && !state.owned() => Now::Elsewhere,
        FanControl::System | FanControl::Failed(ControlError::Busy) if runs_none => Now::AtMinimum,
        FanControl::System | FanControl::Failed(ControlError::Busy) => Now::Mac,
        FanControl::Taking { .. } => Now::Taking,
        FanControl::Held { .. } | FanControl::Following { .. } => Now::Held,
        FanControl::NotBack => Now::NotBack,
        FanControl::Failed(ControlError::Timeout) => Now::NotLetGo,
        FanControl::Failed(ControlError::TakenBack) => Now::TakenBack,
        FanControl::Failed(ControlError::Blind) => Now::NoTemperature,
        FanControl::Failed(ControlError::NotPermitted | ControlError::Refused(_)) => Now::Refused,
    }
}
