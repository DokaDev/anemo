//! The curves file: each fan's curve, and whether anemo follows it as it starts (unless it only reads).
//!
//! `~/.config/anemo/curves.toml`, the same file with sudo or without (sudo drops
//! `XDG_CONFIG_HOME`, so that is not used). Run with sudo,
//! anemo uses the invoking user's file and never touches it as root: it runs itself as that
//! user to read and write it (`--curves-read`, `--curves-write`), so a link planted in that
//! user's folder leads nowhere that user could not already write.
//!
//! ```toml
//! [fans.0]
//! follow = true
//! points = [[45.0, 0.0], [60.0, 0.25], [75.0, 0.6], [90.0, 1.0]]   # [°C, place in the range]
//! ```

#[cfg(test)]
mod tests;

use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::os::unix::process::CommandExt as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anemo_core::curve::{Curve, Point, Preset};
use anemo_core::system;
use serde::{Deserialize, Serialize};

/// A fan's curve and whether anemo follows it as it starts.
#[derive(Clone, Debug, PartialEq)]
pub struct FanCurve {
    pub curve: Curve,
    pub follow: bool,
}

impl Default for FanCurve {
    fn default() -> FanCurve {
        FanCurve { curve: Preset::Balanced.curve(), follow: false }
    }
}

/// Every fan's curve, by fan index; a fan not listed has the default.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Curves {
    pub fans: BTreeMap<u8, FanCurve>,
}

impl Curves {
    pub fn fan(&self, index: u8) -> FanCurve {
        self.fans.get(&index).cloned().unwrap_or_default()
    }

    pub fn fan_mut(&mut self, index: u8) -> &mut FanCurve {
        self.fans.entry(index).or_default()
    }
}

#[derive(Serialize, Deserialize)]
struct File {
    #[serde(default)]
    fans: BTreeMap<String, FileFan>,
}

#[derive(Serialize, Deserialize)]
struct FileFan {
    #[serde(default)]
    follow: bool,
    points: Vec<[f64; 2]>,
}

/// Where the file lives, when there is a home to put it in: `from`, the home of the user anemo
/// asked for root, else the one found.
pub fn path(from: Option<PathBuf>) -> Option<PathBuf> {
    Some(from.filter(|home| home.is_absolute()).or_else(home)?.join(".config").join("anemo").join("curves.toml"))
}

/// The home of the user who ran anemo: under sudo, the invoking user's, not root's.
fn home() -> Option<PathBuf> {
    if system::is_root()
        && let Some(user) = std::env::var_os("SUDO_USER").filter(|v| !v.is_empty())
    {
        let home = Path::new("/Users").join(user);
        if home.is_dir() {
            return Some(home);
        }
    }
    std::env::var_os("HOME").filter(|v| !v.is_empty()).map(PathBuf::from)
}

/// Reads the file, as [`load_saved`] does. A missing one is the defaults.
pub fn load(path: &Path) -> Result<Curves, String> {
    load_saved(path).map(Option::unwrap_or_default)
}

/// Reads the file, `None` when there is none. A file that cannot be read, or a curve that
/// breaks the rules, is an error in words, and the caller goes on with the defaults.
pub fn load_saved(path: &Path) -> Result<Option<Curves>, String> {
    let text = match invoking_user() {
        Some(user) => std::env::current_exe().map_err(|e| e.to_string()).and_then(|anemo| user.read(&anemo, path)),
        None => read_file(path).map_err(|e| e.to_string()),
    };
    match text {
        Ok(Some(text)) => parse(&text).map(Some).map_err(|why| format!("{}: {why}", path.display())),
        Ok(None) => Ok(None),
        Err(e) => Err(format!("cannot read {}: {e}", path.display())),
    }
}

/// Writes the file whole (to a temporary file, then renamed over it). Under sudo the user who
/// ran anemo writes it, not root: root never writes into a folder that user controls.
pub fn save(path: &Path, curves: &Curves) -> io::Result<()> {
    let text = render(curves);
    match invoking_user() {
        Some(user) => user.write(&std::env::current_exe()?, path, &text),
        None => write_file(path, &text),
    }
}

pub fn parse(text: &str) -> Result<Curves, String> {
    let file: File = toml::from_str(text).map_err(|e| e.message().to_owned())?;
    let mut curves = Curves::default();
    for (key, fan) in file.fans {
        let index: u8 = key.parse().map_err(|_| format!("fans.{key} is not a fan number"))?;
        let points = fan.points.iter().map(|[c, f]| Point::new(*c, *f)).collect();
        let curve = Curve::new(points).ok_or_else(|| {
            format!(
                "the curve of fan {index} breaks the rules (2 to 8 points, 20-110 °C rising, places 0-1 never falling)"
            )
        })?;
        curves.fans.insert(index, FanCurve { curve, follow: fan.follow });
    }
    Ok(curves)
}

pub fn render(curves: &Curves) -> String {
    let fans = curves
        .fans
        .iter()
        .map(|(index, fan)| {
            let points = fan.curve.points().iter().map(|p| [p.celsius, p.fraction]).collect();
            (index.to_string(), FileFan { follow: fan.follow, points })
        })
        .collect();
    let body = toml::to_string(&File { fans }).unwrap_or_default();
    format!(
        "# anemo's fan curves: points of [°C, place in the fan's range (0 its minimum, 1 its maximum)].\n\
         # follow = true has anemo follow the curve as it starts.\n\n{body}"
    )
}

/// The file's text, `None` when there is no file. As the user running this process.
pub fn read_file(path: &Path) -> io::Result<Option<String>> {
    match fs::read_to_string(path) {
        Ok(text) => Ok(Some(text)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

/// The temporary file a write goes through: beside the file, named for this process, so two
/// anemo never share one.
pub fn partial_path(path: &Path) -> PathBuf {
    path.with_extension(format!("toml.{}.partial", std::process::id()))
}

/// Writes the text to a temporary file beside `path`, flushes it to disk, then renames it over
/// `path`. As the user running this process.
pub fn write_file(path: &Path, text: &str) -> io::Result<()> {
    let dir = path.parent().ok_or_else(|| io::Error::other("the curves file has no folder"))?;
    fs::create_dir_all(dir)?;
    let partial = partial_path(path);
    // A leftover (or planted) temporary file is replaced, not written through.
    match fs::remove_file(&partial) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
        _ => {}
    }
    {
        use std::io::Write as _;
        use std::os::unix::fs::OpenOptionsExt as _;
        let mut file = fs::OpenOptions::new().write(true).create_new(true).mode(0o644).open(&partial)?;
        file.write_all(text.as_bytes())?;
        file.sync_all()?;
    }
    fs::rename(&partial, path)
}

/// Writes curves another anemo, maybe of another version, rendered: only when this one
/// understands them, else the file stays as it is.
pub fn write_text(path: &Path, text: &str) -> io::Result<()> {
    parse(text).map_err(io::Error::other)?;
    write_file(path, text)
}

/// The user who ran anemo with sudo, when this process is root because of it.
struct Invoker {
    uid: u32,
    gid: u32,
}

fn invoking_user() -> Option<Invoker> {
    if !system::is_root() {
        return None;
    }
    let id = |name: &str| std::env::var(name).ok().and_then(|v| v.parse::<u32>().ok()).filter(|id| *id != 0);
    Some(Invoker { uid: id("SUDO_UID")?, gid: id("SUDO_GID")? })
}

/// The exit status of `--curves-read` when there is no file.
pub const NO_FILE: i32 = 3;

impl Invoker {
    /// anemo itself, run as this user, with its environment cleared. `anemo` is the path it was
    /// started by, a link left as one: when an upgrade takes this version away meanwhile, the link
    /// leads to the new one. A version that does not know the flag ends with an error, and one
    /// that does not understand the curves does not write them ([`write_text`]).
    fn command(&self, anemo: &Path, flag: &str, path: &Path) -> Command {
        let mut command = Command::new(anemo);
        command.arg(flag).arg(path).env_clear().uid(self.uid).gid(self.gid);
        command
    }

    fn read(&self, anemo: &Path, path: &Path) -> Result<Option<String>, String> {
        let out = self.command(anemo, READ_FLAG, path).output().map_err(|e| e.to_string())?;
        match out.status.code() {
            Some(0) => Ok(Some(String::from_utf8_lossy(&out.stdout).into_owned())),
            Some(NO_FILE) => Ok(None),
            _ => Err(String::from_utf8_lossy(&out.stderr).trim().to_owned()),
        }
    }

    fn write(&self, anemo: &Path, path: &Path, text: &str) -> io::Result<()> {
        use std::io::Write as _;
        let mut child = self.command(anemo, WRITE_FLAG, path).stdin(Stdio::piped()).stderr(Stdio::piped()).spawn()?;
        if let Some(mut stdin) = child.stdin.take() {
            stdin.write_all(text.as_bytes())?;
        }
        let out = child.wait_with_output()?;
        if out.status.success() {
            Ok(())
        } else {
            Err(io::Error::other(String::from_utf8_lossy(&out.stderr).trim().to_owned()))
        }
    }
}

/// The hidden flags anemo, run with sudo, uses to read and write the curves file as the user.
pub const READ_FLAG: &str = "--curves-read";
pub const WRITE_FLAG: &str = "--curves-write";
