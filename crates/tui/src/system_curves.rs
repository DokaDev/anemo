//! The curves the daemon follows: a file of root's own, in the format of the user's (`config`).
//!
//! The daemon runs as root with nobody there, so it never reads what a user could have written:
//! the file, and every folder on the way to it, must belong to root and be writable by nobody
//! else, and none may be a link. That is checked on each read and before each write. Once it
//! holds, only root could change any of them between the check and the use.

#[cfg(test)]
mod tests;

use std::fs::{self, DirBuilder, Metadata, OpenOptions};
use std::io::{self, Read as _};
use std::os::unix::fs::{DirBuilderExt as _, MetadataExt as _, OpenOptionsExt as _};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use crate::config::{self, Curves};

/// `O_NOFOLLOW` and `O_NONBLOCK` on macOS: opening a symbolic link fails, and a pipe does not
/// wait for a writer.
const OPEN_FLAGS: i32 = 0x100 | 0x4;
/// The permission to write, for the group and for others.
const OTHERS_WRITE: u32 = 0o022;
/// Far more than ten fans of eight points take.
const MAX_BYTES: u64 = 64 * 1024;

/// Where the file lives, and who must own it.
#[derive(Clone, Debug)]
pub struct Place {
    /// The topmost folder that is checked.
    top: PathBuf,
    /// The folder of the file, somewhere below `top`. Only it is made when missing.
    dir: PathBuf,
    owner: u32,
}

impl Place {
    /// The real one, root's.
    pub fn system() -> Place {
        Place { top: "/".into(), dir: "/Library/Application Support/anemo".into(), owner: 0 }
    }

    /// One below `top`, for a test or the demo: what is above `top` is not checked.
    #[cfg(any(test, feature = "demo"))]
    pub fn below(top: &Path, owner: u32) -> Place {
        Place { top: top.into(), dir: top.join("Support").join("anemo"), owner }
    }

    pub fn file(&self) -> PathBuf {
        self.dir.join("curves.toml")
    }

    /// When the file was last written, when there is one.
    pub fn modified(&self) -> Option<SystemTime> {
        fs::symlink_metadata(self.file()).ok()?.modified().ok()
    }

    /// The curves, `None` when there is no file. Anything about it that is not as it should be is
    /// an error, in words that quote nothing of what it holds.
    pub fn read(&self) -> Result<Option<Curves>, String> {
        match self.text() {
            Ok(None) => Ok(None),
            Ok(Some(text)) => match config::parse(&text) {
                Ok(curves) => Ok(Some(curves)),
                Err(_) => Err(format!("{} does not hold valid curves", self.file().display())),
            },
            Err(e) => Err(e.to_string()),
        }
    }

    fn text(&self) -> io::Result<Option<String>> {
        match self.check_folders() {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            checked => checked?,
        }
        read_trusted(&self.file(), self.owner)
    }

    /// Writes the curves in place of the file, whole or not at all, making its folder when that
    /// is missing. Only curves that read back as they are here are written.
    pub fn write(&self, curves: &Curves) -> io::Result<()> {
        let text = config::render(curves);
        if text.len() as u64 > MAX_BYTES || config::parse(&text).as_ref() != Ok(curves) {
            return Err(io::Error::other("these curves would not read back"));
        }
        match DirBuilder::new().mode(0o755).create(&self.dir) {
            Err(e) if e.kind() != io::ErrorKind::AlreadyExists => return Err(named(&self.dir, e)),
            _ => {}
        }
        self.check_folders()?;
        config::write_file(&self.file(), &text).map_err(|e| named(&self.file(), e))
    }

    fn check_folders(&self) -> io::Result<()> {
        check_folders(&self.top, &self.dir, self.owner)
    }
}

/// Checks `dir` and every folder above it, down from `top`.
pub fn check_folders(top: &Path, dir: &Path, owner: u32) -> io::Result<()> {
    let mut folders: Vec<&Path> = dir.ancestors().take_while(|dir| dir.starts_with(top)).collect();
    folders.reverse();
    for dir in folders {
        let meta = fs::symlink_metadata(dir).map_err(|e| named(dir, e))?;
        check(dir, meta.is_dir(), &meta, owner)?;
    }
    Ok(())
}

/// The text of a file that is `owner`'s alone, `None` when there is none. Its folder is not looked
/// at.
pub fn read_trusted(path: &Path, owner: u32) -> io::Result<Option<String>> {
    let file = match OpenOptions::new().read(true).custom_flags(OPEN_FLAGS).open(path) {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(named(path, e)),
    };
    let meta = file.metadata().map_err(|e| named(path, e))?;
    check(path, meta.is_file(), &meta, owner)?;
    let mut bytes = Vec::new();
    // One byte more than fits tells a file that grew since from one that is full.
    file.take(MAX_BYTES + 1).read_to_end(&mut bytes).map_err(|e| named(path, e))?;
    if bytes.len() as u64 > MAX_BYTES {
        return Err(io::Error::other(format!("{} is too large for curves", path.display())));
    }
    String::from_utf8(bytes).map(Some).map_err(|_| io::Error::other(format!("{} is not text", path.display())))
}

fn check(path: &Path, right_kind: bool, meta: &Metadata, owner: u32) -> io::Result<()> {
    let wrong = if !right_kind {
        "is a link or something else than it should be"
    } else if meta.uid() != owner {
        "does not belong to root"
    } else if meta.mode() & OTHERS_WRITE != 0 {
        "can be written by others than root"
    } else {
        return Ok(());
    };
    Err(io::Error::other(format!("{} {wrong}", path.display())))
}

/// The same error, saying of what.
fn named(path: &Path, e: io::Error) -> io::Error {
    io::Error::new(e.kind(), format!("{}: {e}", path.display()))
}
