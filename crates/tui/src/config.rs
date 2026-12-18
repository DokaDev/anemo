//! The curves file: each fan's curve, and whether anemo follows it as it starts (with root).
//!
//! `$XDG_CONFIG_HOME/anemo/curves.toml`, else `~/.config/anemo/curves.toml`. Run with sudo,
//! anemo uses the invoking user's file and leaves it theirs.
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
use std::path::{Path, PathBuf};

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

/// Where the file lives, when there is a home to put it in.
pub fn path() -> Option<PathBuf> {
    let dir = match std::env::var_os("XDG_CONFIG_HOME").filter(|v| !v.is_empty()) {
        Some(dir) => PathBuf::from(dir),
        None => home()?.join(".config"),
    };
    Some(dir.join("anemo").join("curves.toml"))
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

/// Reads the file. A missing file is the defaults; a file that cannot be read, or a curve that
/// breaks the rules, is an error in words, and the caller goes on with the defaults.
pub fn load(path: &Path) -> Result<Curves, String> {
    let text = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Curves::default()),
        Err(e) => return Err(format!("cannot read {}: {e}", path.display())),
    };
    parse(&text).map_err(|why| format!("{}: {why}", path.display()))
}

fn parse(text: &str) -> Result<Curves, String> {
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

fn render(curves: &Curves) -> String {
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
         # follow = true has anemo (run with sudo) follow the curve as it starts.\n\n{body}"
    )
}

/// Writes the file whole (to a temporary file, then renamed over it). Under sudo the file and
/// its folder are given back to the invoking user.
pub fn save(path: &Path, curves: &Curves) -> io::Result<()> {
    let dir = path.parent().ok_or_else(|| io::Error::other("the curves file has no folder"))?;
    let created = !dir.exists();
    fs::create_dir_all(dir)?;
    let partial = path.with_extension("toml.partial");
    fs::write(&partial, render(curves))?;
    give_back(&partial);
    fs::rename(&partial, path)?;
    if created {
        give_back(dir);
    }
    Ok(())
}

/// Under sudo, makes a path the invoking user's again (as best it can).
fn give_back(path: &Path) {
    if !system::is_root() {
        return;
    }
    let id = |name: &str| std::env::var(name).ok().and_then(|v| v.parse::<u32>().ok());
    if let (Some(uid), Some(gid)) = (id("SUDO_UID"), id("SUDO_GID")) {
        let _ = std::os::unix::fs::chown(path, Some(uid), Some(gid));
    }
}
