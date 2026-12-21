//! The installed daemon's log: a file it writes itself, and keeps from growing without end. Were it
//! launchd's, a rotated one would go on being written under its new name.

#[cfg(test)]
mod tests;

use std::fs::{self, File, OpenOptions};
use std::io::{self, Write as _};
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::{Path, PathBuf};

/// Where it is. The one before it is beside it, with `.0` after its name.
pub const LOG: &str = "/var/log/anemo.log";
/// How long it gets before it becomes the one before.
const MAX_BYTES: u64 = 512 * 1024;
/// `O_NOFOLLOW` on macOS: opening a symbolic link fails.
const O_NOFOLLOW: i32 = 0x100;

pub struct LogFile {
    path: PathBuf,
    file: File,
    bytes: u64,
    max: u64,
}

/// The name of the log before `path`.
pub fn before(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(".0");
    name.into()
}

impl LogFile {
    pub fn open(path: &Path) -> io::Result<LogFile> {
        LogFile::up_to(path, MAX_BYTES)
    }

    fn up_to(path: &Path, max: u64) -> io::Result<LogFile> {
        let file = OpenOptions::new().append(true).create(true).mode(0o644).custom_flags(O_NOFOLLOW).open(path)?;
        let bytes = file.metadata()?.len();
        Ok(LogFile { path: path.into(), file, bytes, max })
    }

    /// Writes a line. One that cannot be written is lost: there is nowhere to say so.
    pub fn line(&mut self, line: &str) {
        if self.bytes > 0
            && self.bytes + line.len() as u64 >= self.max
            && fs::rename(&self.path, before(&self.path)).is_ok()
            && let Ok(anew) = LogFile::up_to(&self.path, self.max)
        {
            *self = anew;
        }
        if writeln!(self.file, "{line}").is_ok() {
            self.bytes += line.len() as u64 + 1;
        }
    }
}
