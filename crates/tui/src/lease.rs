//! The control lease: one anemo at a time writes the SMC, and what a killed one left behind is
//! handed back by the next.
//!
//! Two files in [`DIR`], which only root can write:
//! - `control.lock`, locked by the anemo that controls the fans for as long as it runs. The
//!   kernel lets go of it however that process ends. It is never removed: whoever opens it
//!   must lock the same file. In it is when an unlock of the fans was last written back, which the
//!   next anemo goes by (`control::RECLAIM_WITHIN`).
//! - `owned`, the marker: written before the first SMC write, removed only once every fan is
//!   confirmed back, and written again before the next is taken. Found by whoever next takes the lock, it means that an anemo was killed
//!   while it may have held a fan, and every fan is handed back before anything else. Without
//!   it a fan that reads manual is another app's, and is left alone.
//!
//! The order is lock, marker, SMC, hand back, marker gone, lock gone, so a kill between any two
//! leaves either fans the system drives or the marker. The marker names the boot it was written
//! in: a restart resets the SMC (and empties `/var/run`), so one from an earlier boot says
//! nothing about the fans now.

#[cfg(test)]
mod tests;

use std::fs::{self, DirBuilder, File, OpenOptions, TryLockError};
use std::io::{self, Write as _};
use std::os::unix::fs::{DirBuilderExt as _, FileExt as _, MetadataExt as _, OpenOptionsExt as _};
use std::path::{Path, PathBuf};
use std::thread::sleep;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anemo_core::control::{self, Controller, EXIT_WATCH, hand_back_everything};
use anemo_core::sample::Snapshot;
use anemo_core::smc::{Key, SmcError, SmcIo};

/// Where the lease lives.
pub const DIR: &str = "/var/run/anemo";
/// The marker's name in there.
pub const MARKER: &str = "owned";
/// Who must own it: root.
pub const OWNER: u32 = 0;

/// `O_NOFOLLOW` on macOS: opening a symbolic link fails.
const O_NOFOLLOW: i32 = 0x100;
/// The permission to write, for the group and for others.
const OTHERS_WRITE: u32 = 0o022;

/// How many times, and how often, the lock is looked at before it is taken for a live anemo's.
const LOOKS: u32 = 4;
pub const LOOK_EVERY: Duration = Duration::from_millis(50);

/// Why there is no lease.
#[derive(Debug)]
pub enum Refused {
    /// Another anemo has it.
    Busy,
    /// Its folder or files cannot be used, or are not safe to.
    Unusable(io::Error),
}

/// The lease, just taken.
#[derive(Debug)]
pub struct Taken {
    pub lease: Lease,
    /// What a killed anemo left held that did not go back. The marker stays while there is any.
    pub stuck: Vec<(Key, SmcError)>,
}

impl Taken {
    /// The controller to go with the lease, made from a reading taken since. What is stuck is its
    /// to keep handing back. `None`, and the lease let go, when nothing is stuck and no CPU or GPU
    /// temperature reads to guard a held fan with.
    pub fn control<S: SmcIo>(self, smc: &S, snapshot: &Snapshot, now: Instant) -> Option<(Controller, Lease)> {
        let control = if self.stuck.is_empty() {
            Controller::new(smc, snapshot, now)?
        } else {
            let keys: Vec<Key> = self.stuck.iter().map(|(key, _)| *key).collect();
            Controller::recovering(smc, snapshot, now, &keys)
        };
        let relocked = self.lease.relocked().and_then(|ago| now.checked_sub(ago));
        Some((control.relocked_at(relocked), self.lease))
    }
}

/// The right to write the SMC, until it is dropped. Dropping it leaves the marker as it is.
#[derive(Debug)]
pub struct Lease {
    marker: PathBuf,
    /// This boot, when it is known.
    boot: Option<String>,
    marked: bool,
    /// Locked while this lives. It says when an unlock was last written back, in ms since 1970.
    lock: File,
}

impl Lease {
    /// Takes the lease and hands back what a killed anemo left held, as far as it
    /// goes; `found` is called with it before that, which can take seconds. `owner` is the user the
    /// folder must belong to.
    pub fn take<S: SmcIo>(
        smc: &S,
        dir: &Path,
        owner: u32,
        boot: Option<String>,
        found: impl FnOnce(&Lease),
    ) -> Result<Taken, Refused> {
        let mut lease = Lease::acquire(dir, owner, boot)?;
        if lease.left_behind() {
            found(&lease);
            let unlocked = control::unlocked(smc);
            let stuck: Vec<(Key, SmcError)> =
                recover(smc).into_iter().filter_map(|(key, result)| Some((key, result.err()?))).collect();
            if !stuck.is_empty() {
                // Marked anew, for this boot. If that fails the one found stays, and serves.
                let _ = lease.mark();
                return Ok(Taken { lease, stuck });
            }
            if unlocked {
                lease.note_relocked(Duration::ZERO);
            }
        }
        lease.clear().map_err(Refused::Unusable)?;
        Ok(Taken { lease, stuck: Vec::new() })
    }

    /// Takes the lock without waiting for an anemo that has it, and touches neither the marker nor
    /// the SMC. The lock of one that just ended, or was killed, can be held a moment longer: by a
    /// process that was being started then, until that runs its own program. So it is looked at more
    /// than once.
    pub fn acquire(dir: &Path, owner: u32, boot: Option<String>) -> Result<Lease, Refused> {
        let lock = open_lock(dir, owner).map_err(Refused::Unusable)?;
        let mut looks = 1;
        loop {
            match lock.try_lock() {
                Ok(()) => return Ok(Lease { marker: dir.join(MARKER), boot, marked: false, lock }),
                Err(TryLockError::WouldBlock) if looks < LOOKS => sleep(LOOK_EVERY),
                Err(TryLockError::WouldBlock) => return Err(Refused::Busy),
                Err(TryLockError::Error(e)) => return Err(Refused::Unusable(e)),
            }
            looks += 1;
        }
    }

    /// Whether a killed anemo may have left a fan held in this boot. When in doubt, it may.
    fn left_behind(&self) -> bool {
        match fs::read_to_string(&self.marker) {
            Ok(written) => match &self.boot {
                Some(boot) => written.is_empty() || written == *boot,
                None => true,
            },
            Err(e) => e.kind() != io::ErrorKind::NotFound,
        }
    }

    /// Writes the marker, unless this lease already did. It must succeed before the SMC is
    /// written. The marker appears whole: a kill leaves it there or not.
    pub fn mark(&mut self) -> io::Result<()> {
        if self.marked {
            return Ok(());
        }
        let partial = self.marker.with_extension("partial");
        remove(&partial)?;
        let mut file = OpenOptions::new().write(true).create_new(true).mode(0o600).open(&partial)?;
        file.write_all(self.boot.as_deref().unwrap_or_default().as_bytes())?;
        fs::rename(&partial, &self.marker)?;
        self.marked = true;
        Ok(())
    }

    /// Notes that an unlock was written back this long ago, for whoever has the lease next: the
    /// system takes seconds to have its fans again.
    pub fn note_relocked(&self, ago: Duration) {
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default();
        let text = format!("{}\n", now.saturating_sub(ago).as_millis());
        // Without it a fan may be taken that the system takes back once more: nothing worse.
        let _ = self.lock.set_len(0).and_then(|()| self.lock.write_all_at(text.as_bytes(), 0));
    }

    /// How long ago the last one was, when that is known.
    fn relocked(&self) -> Option<Duration> {
        let mut text = [0; 32];
        let len = self.lock.read_at(&mut text, 0).ok()?;
        let then = Duration::from_millis(str::from_utf8(&text[..len]).ok()?.trim().parse().ok()?);
        SystemTime::now().duration_since(UNIX_EPOCH).ok()?.checked_sub(then)
    }

    /// Only the lock, held for as long as the file is open.
    pub fn into_lock(self) -> File {
        self.lock
    }

    /// The lock, held for as long as this file is open too.
    pub fn lock(&self) -> io::Result<File> {
        self.lock.try_clone()
    }

    /// Whether this lease wrote the marker and has not removed it.
    pub fn marked(&self) -> bool {
        self.marked
    }

    /// Removes the marker: every fan is confirmed back.
    pub fn clear(&mut self) -> io::Result<()> {
        remove(&self.marker)?;
        self.marked = false;
        Ok(())
    }
}

/// Hands every fan back, then once more [`EXIT_WATCH`] later: the last write of an anemo killed
/// just now can land after a read already showed the fan automatic. How each key reads at the end.
pub fn recover<S: SmcIo>(smc: &S) -> Vec<(Key, Result<u8, SmcError>)> {
    hand_back_everything(smc);
    sleep(EXIT_WATCH);
    hand_back_everything(smc)
}

/// Makes the lease's folder when it is missing. `/var/run` can be written by more than root, so
/// one that was already there is used only when it is a real one, `owner`'s, that nobody else can
/// write.
pub fn folder(dir: &Path, owner: u32) -> io::Result<()> {
    match DirBuilder::new().mode(0o755).create(dir) {
        Err(e) if e.kind() != io::ErrorKind::AlreadyExists => return Err(e),
        _ => {}
    }
    let meta = fs::symlink_metadata(dir)?;
    check(dir, meta.is_dir(), &meta, owner)
}

/// Opens the lock file, making it and its folder when they are missing.
fn open_lock(dir: &Path, owner: u32) -> io::Result<File> {
    folder(dir, owner)?;
    let path = dir.join("control.lock");
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(O_NOFOLLOW)
        .open(&path)?;
    let meta = file.metadata()?;
    check(&path, meta.is_file(), &meta, owner)?;
    Ok(file)
}

/// Whether what is at `path` is of the right kind, `owner`'s, and writable by nobody else.
pub fn check(path: &Path, right_kind: bool, meta: &fs::Metadata, owner: u32) -> io::Result<()> {
    let wrong = if !right_kind {
        "is not what anemo made"
    } else if meta.uid() != owner {
        "belongs to another user"
    } else if meta.mode() & OTHERS_WRITE != 0 {
        "can be written by other users"
    } else {
        return Ok(());
    };
    Err(io::Error::other(format!("{} {wrong}", path.display())))
}

/// Removes a file; a missing one is fine.
fn remove(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}
