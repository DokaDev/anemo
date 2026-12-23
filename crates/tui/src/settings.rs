//! How each fan is to run: the one state that the daemon keeps, writes to its file and follows,
//! and that every window shows.
//!
//! A fan has a [`Setting`], and a curve that is kept while it is not followed. All of it is
//! ordinary stored state, a Fixed speed too: it outlives closed windows, sleep and restarts, until
//! somebody sets something else.
//!
//! The file is root's own, beside the curves of 0.4 (`system_curves`), and is trusted on the same
//! terms: it and every folder on the way to it belong to root, and nobody else can write them.
//!
//! ```toml
//! revision = 12
//!
//! [fans.0]
//! mode = "fixed"        # or "mac", "custom"
//! rpm = 1350            # with "fixed" only
//! since = 1767225600    # when it was set to that, in seconds since 1970
//! points = [[65.0, 0.0], [102.0, 1.0]]   # [°C, place in the range]
//! ```
//!
//! What this version does not know in it is ignored, but for a mode: to guess at how a fan is to
//! run would be wrong, so the file is then an error, and the caller leaves every fan to the Mac.

#[cfg(test)]
mod tests;

use std::collections::{BTreeMap, BTreeSet};
use std::fs::DirBuilder;
use std::io;
use std::os::unix::fs::DirBuilderExt as _;
#[cfg(any(test, feature = "demo"))]
use std::path::Path;
use std::path::PathBuf;

use anemo_core::curve::{Curve, Point, Preset};
use serde::{Deserialize, Serialize};

use crate::config::{self, Curves};
use crate::system_curves;

/// The most fans there can be: a fan's index is below it. The core reads no more either.
pub const MAX_FANS: u8 = 10;
/// Faster than any fan turns.
const MAX_RPM: u16 = 20_000;

/// A speed in whole rpm, from 0 to 20,000. Whether a fan can turn at it is not said: whoever holds
/// the fan keeps it within that fan's own range.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Rpm(u16);

impl Rpm {
    /// `rpm`, rounded. `None` when it is no number, negative or faster than any fan turns.
    pub fn new(rpm: f64) -> Option<Rpm> {
        (0.0..=f64::from(MAX_RPM)).contains(&rpm).then(|| Rpm(rpm.round() as u16))
    }

    pub fn get(self) -> f64 {
        f64::from(self.0)
    }
}

/// How a fan is to run.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Setting {
    /// The Mac runs it, as without anemo.
    #[default]
    Mac,
    /// Held at this speed.
    Fixed(Rpm),
    /// Following its own curve ([`FanState::curve`]).
    Custom,
}

/// Why something is not a [`Setting`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NoSetting {
    /// It names a mode this version does not know.
    UnknownMode,
    /// The mode is known, but the speed is missing, out of bounds, or has no place there.
    BadSpeed,
}

impl Setting {
    /// The mode's name and the speed that goes with it, as files and messages have them.
    pub fn to_parts(self) -> (&'static str, Option<u32>) {
        match self {
            Setting::Mac => ("mac", None),
            Setting::Fixed(Rpm(rpm)) => ("fixed", Some(rpm.into())),
            Setting::Custom => ("custom", None),
        }
    }

    pub fn from_parts(mode: &str, rpm: Option<u32>) -> Result<Setting, NoSetting> {
        match (mode, rpm) {
            ("mac", None) => Ok(Setting::Mac),
            ("fixed", Some(rpm)) => Rpm::new(rpm.into()).map(Setting::Fixed).ok_or(NoSetting::BadSpeed),
            ("custom", None) => Ok(Setting::Custom),
            ("mac" | "fixed" | "custom", _) => Err(NoSetting::BadSpeed),
            _ => Err(NoSetting::UnknownMode),
        }
    }
}

/// A curve's points as files and messages have them.
pub fn to_pairs(curve: &Curve) -> Vec<[f64; 2]> {
    curve.points().iter().map(|p| [p.celsius, p.fraction]).collect()
}

/// `None` when the points break the rules of a curve ([`Curve::new`]).
pub fn from_pairs(points: &[[f64; 2]]) -> Option<Curve> {
    Curve::new(points.iter().map(|[celsius, fraction]| Point::new(*celsius, *fraction)).collect())
}

/// What is kept of one fan.
#[derive(Clone, Debug, PartialEq)]
pub struct FanState {
    pub setting: Setting,
    /// Its curve, kept whatever the setting is.
    pub curve: Curve,
    /// When it was given this setting, another speed being another setting, in seconds since 1970.
    /// `None` for a fan that was never set. By the clock of then: it may lie in the future.
    pub since: Option<u64>,
}

impl Default for FanState {
    fn default() -> FanState {
        FanState { setting: Setting::Mac, curve: Preset::Balanced.curve(), since: None }
    }
}

/// How every fan is to run. Changed only by the functions here, each of which gives the changed
/// state as a new one, so it can be written before it is followed. They hold to this:
/// - every fan's index is below [`MAX_FANS`];
/// - the revision goes up by one with each change, and what changes nothing leaves it as it is.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Settings {
    revision: u64,
    /// A fan not listed has the default.
    fans: BTreeMap<u8, FanState>,
}

impl Settings {
    /// The number of this state. It is kept in the file, so it goes on after a restart; what was
    /// not written before a crash may have its numbers given again.
    pub fn revision(&self) -> u64 {
        self.revision
    }

    pub fn fan(&self, index: u8) -> FanState {
        self.fans.get(&index).cloned().unwrap_or_default()
    }

    /// The fans that were ever set, by index. The daemon's Mac may have fewer.
    pub fn fans(&self) -> impl Iterator<Item = (u8, &FanState)> {
        self.fans.iter().map(|(index, fan)| (*index, fan))
    }

    /// With fan `index` set to `setting`, and to `curve` when there is one, else its own kept.
    /// `now` is in seconds since 1970. `None` when there can be no such fan.
    pub fn with_fan(&self, index: u8, setting: Setting, curve: Option<Curve>, now: u64) -> Option<Settings> {
        (index < MAX_FANS).then(|| self.changed([(index, setting, curve)], now))
    }

    /// With every fan left to the Mac, and its curve kept.
    pub fn with_all_mac(&self, now: u64) -> Settings {
        self.changed(self.fans.keys().map(|index| (*index, Setting::Mac, None)), now)
    }

    /// With the curves of a file of 0.4, or of the user's. A fan whose curve is followed there is
    /// Custom with that curve. Of any other only the kept curve is replaced, when the file has one
    /// for it: Fixed stays Fixed, and Custom, which the file does not have it follow, goes to the
    /// Mac. A fan there cannot be is left out.
    ///
    /// On the default it is how a Mac moves over from 0.4.
    pub fn with_curves(&self, curves: &Curves, now: u64) -> Settings {
        let all: BTreeSet<u8> = self.fans.keys().chain(curves.fans.keys()).copied().collect();
        let fans = all.into_iter().filter(|index| *index < MAX_FANS).map(|index| {
            let new = curves.fans.get(&index);
            let setting = match self.fan(index).setting {
                _ if new.is_some_and(|fan| fan.follow) => Setting::Custom,
                Setting::Custom => Setting::Mac,
                other => other,
            };
            (index, setting, new.map(|fan| fan.curve.clone()))
        });
        self.changed(fans, now)
    }

    fn changed(&self, fans: impl IntoIterator<Item = (u8, Setting, Option<Curve>)>, now: u64) -> Settings {
        let mut next = self.clone();
        for (index, setting, curve) in fans {
            let old = self.fan(index);
            let since = if setting == old.setting { old.since } else { Some(now) };
            let new = FanState { setting, curve: curve.unwrap_or_else(|| old.curve.clone()), since };
            if new != old {
                next.fans.insert(index, new);
            }
        }
        if next != *self {
            next.revision = self.revision.saturating_add(1);
        }
        next
    }
}

#[derive(Serialize, Deserialize)]
struct File {
    revision: u64,
    #[serde(default)]
    fans: BTreeMap<String, FileFan>,
}

#[derive(Serialize, Deserialize)]
struct FileFan {
    mode: String,
    rpm: Option<u32>,
    since: Option<u64>,
    points: Vec<[f64; 2]>,
}

/// The settings in a file's text. What is wrong with it is said in words that quote nothing of it.
fn parse(text: &str) -> Result<Settings, &'static str> {
    const INVALID: &str = "does not hold valid settings";
    let file: File = toml::from_str(text).map_err(|_| INVALID)?;
    let mut fans = BTreeMap::new();
    for (key, fan) in file.fans {
        // Only as it is written: "0" and "00" would be the same fan twice.
        let index = key.parse::<u8>().ok().filter(|index| *index < MAX_FANS && index.to_string() == key);
        let setting = Setting::from_parts(&fan.mode, fan.rpm).map_err(|why| match why {
            NoSetting::UnknownMode => "has a mode that this version does not know",
            NoSetting::BadSpeed => INVALID,
        })?;
        let curve = from_pairs(&fan.points).ok_or(INVALID)?;
        fans.insert(index.ok_or(INVALID)?, FanState { setting, curve, since: fan.since });
    }
    Ok(Settings { revision: file.revision, fans })
}

fn render(settings: &Settings) -> io::Result<String> {
    let fans = settings.fans().map(|(index, fan)| {
        let (mode, rpm) = fan.setting.to_parts();
        (index.to_string(), FileFan { mode: mode.into(), rpm, since: fan.since, points: to_pairs(&fan.curve) })
    });
    let file = File { revision: settings.revision, fans: fans.collect() };
    let body = toml::to_string(&file).map_err(io::Error::other)?;
    Ok(format!("# How anemo's daemon runs the fans. It writes this file itself: use anemo to change it.\n\n{body}"))
}

/// Where the settings are kept, and who must own them.
#[derive(Clone, Debug)]
pub struct SettingsFile {
    /// The topmost folder that is checked.
    top: PathBuf,
    /// The folder of the file, somewhere below `top`. Only it is made when missing.
    dir: PathBuf,
    owner: u32,
}

impl SettingsFile {
    /// The real one, root's, in the folder of [`system_curves::Place::system`].
    pub fn system() -> SettingsFile {
        SettingsFile { top: "/".into(), dir: "/Library/Application Support/anemo".into(), owner: 0 }
    }

    /// One below `top`, for a test or the demo, in the folder of [`system_curves::Place::below`].
    #[cfg(any(test, feature = "demo"))]
    pub fn below(top: &Path, owner: u32) -> SettingsFile {
        SettingsFile { top: top.into(), dir: top.join("Support").join("anemo"), owner }
    }

    pub fn path(&self) -> PathBuf {
        self.dir.join("settings.toml")
    }

    /// The settings, `None` when there is no file. Anything about it that is not as it should be
    /// is an error, in words that quote nothing of what it holds.
    pub fn read(&self) -> Result<Option<Settings>, String> {
        match self.check_folders() {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            checked => checked.map_err(|e| e.to_string())?,
        }
        let text = system_curves::read_trusted(&self.path(), self.owner).map_err(|e| e.to_string())?;
        text.map(|text| parse(&text).map_err(|why| format!("{} {why}", self.path().display()))).transpose()
    }

    /// Writes the settings in place of the file, whole or not at all, making its folder when that
    /// is missing. Only settings that read back as they are here are written.
    pub fn write(&self, settings: &Settings) -> io::Result<()> {
        let text = render(settings)?;
        if parse(&text).as_ref() != Ok(settings) {
            return Err(io::Error::other("these settings would not read back"));
        }
        let named = |path: PathBuf, e: io::Error| io::Error::new(e.kind(), format!("{}: {e}", path.display()));
        match DirBuilder::new().mode(0o755).create(&self.dir) {
            Err(e) if e.kind() != io::ErrorKind::AlreadyExists => return Err(named(self.dir.clone(), e)),
            _ => {}
        }
        self.check_folders()?;
        config::write_file(&self.path(), &text).map_err(|e| named(self.path(), e))
    }

    fn check_folders(&self) -> io::Result<()> {
        system_curves::check_folders(&self.top, &self.dir, self.owner)
    }
}
