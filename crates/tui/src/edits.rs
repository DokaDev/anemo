//! The curves between the screen and the files: the user's, which more than one anemo may read
//! and write, and the daemon's, which the anemo that controls the fans hands its curves on in.
//!
//! What is written is what the user did here, put onto what the file holds by then, fan by fan:
//! an anemo that waited has old curves of every other fan. And a file that could not be read is
//! not written: from then on nothing is saved, and the screen says so.

#[cfg(test)]
mod tests;

use std::collections::BTreeSet;
use std::path::Path;
use std::time::Duration;

use anemo_core::control::Request;

use crate::app::App;
use crate::config::{self, Curves, FanCurve};
use crate::system_curves::Place;

/// How long anemo counts as starting while it waits for the lease: the daemon, or another anemo,
/// takes up to about 13 s to hand back the fans of a killed one.
pub const STARTING: Duration = Duration::from_secs(15);

/// Where the curves are saved.
#[derive(Clone, Copy)]
pub struct CurveFiles<'a> {
    /// The user's, when it could be read as anemo started.
    pub own: Option<&'a Path>,
    /// The daemon's, and whether there is a daemon to read it.
    pub daemon: Option<(&'a Place, &'a dyn Fn() -> bool)>,
}

/// What the user did here since the curves were last read or saved.
pub struct Edits {
    /// The curves as they were then.
    base: Curves,
    /// The fans that were set to Mac or to a speed: they follow no curve, whatever a file says.
    off: BTreeSet<u8>,
    /// What the daemon was last told to follow, and not to.
    handed: Option<(Vec<u8>, BTreeSet<u8>)>,
}

impl Edits {
    pub fn new(app: &App) -> Edits {
        Edits { base: app.curves.clone(), off: BTreeSet::new(), handed: None }
    }

    /// The fans whose curve, or whether it is followed, was changed.
    fn changed(&self, app: &App) -> Vec<(u8, FanCurve)> {
        let fans: BTreeSet<u8> = self.base.fans.keys().chain(app.curves.fans.keys()).copied().collect();
        fans.into_iter().map(|fan| (fan, app.curves.fan(fan))).filter(|(i, fan)| self.base.fan(*i) != *fan).collect()
    }

    /// Whether the user's file is not to be written, nor to be gone by.
    fn unusable(app: &App, files: CurveFiles<'_>) -> bool {
        files.own.is_none() || app.curves_problem.is_some()
    }

    /// The user asks for this.
    pub fn asked(&mut self, app: &App, request: &Request) {
        let every = || app.snapshot().map_or(&[][..], |s| &s.fans).iter().map(|f| f.index);
        match request {
            Request::Release { fan } | Request::Hold { fan, .. } | Request::Step { fan, .. } => {
                self.off.insert(*fan);
            }
            Request::ReleaseAll | Request::HoldAll { .. } | Request::StepAll { .. } | Request::FixAll => {
                self.off.extend(every());
            }
            Request::Follow { fan, .. } => {
                self.off.remove(fan);
            }
            Request::FollowAll { curves } => curves.iter().for_each(|(fan, _)| {
                self.off.remove(fan);
            }),
        }
    }

    /// Reads the user's file again. The curves there now, with what was changed here put onto them,
    /// are this anemo's from then on. When it cannot be read nothing is saved any more.
    fn read_again(&mut self, app: &mut App, path: &Path) -> bool {
        match config::load_saved(path) {
            // Nobody's changes to take in: all there is, is here.
            Ok(None) => true,
            Ok(Some(now)) => {
                let changed = self.changed(app);
                self.base = now;
                app.curves = self.base.clone();
                app.curves.fans.extend(changed);
                true
            }
            Err(why) => {
                app.notice = Some(format!("{why} · curves are not saved any more"));
                app.curves_problem = Some(format!("{why} · edits not saved"));
                false
            }
        }
    }

    /// anemo has just got the lease it waited for: the curves are read anew, since the anemo that
    /// had it may have changed them. What has the fans follow them, when that is so soon (`up`)
    /// after it started that it is starting still: another only handed back a killed one's fans,
    /// say. Later on it is the user's to ask, who has looked at another anemo's fans until now.
    pub fn take_over(&mut self, app: &mut App, files: CurveFiles<'_>, up: Duration) -> Vec<Request> {
        if let Some(path) = files.own.filter(|_| !Edits::unusable(app, files)) {
            app.point = 0;
            if !self.read_again(app, path) {
                return Vec::new();
            }
        }
        if up < STARTING { saved_curves(app) } else { Vec::new() }
    }

    /// Saves what was changed, leaving a notice when it cannot.
    pub fn save(&mut self, app: &mut App, files: CurveFiles<'_>) {
        if let Some(path) = files.own.filter(|_| !Edits::unusable(app, files))
            && self.read_again(app, path)
        {
            match config::save(path, &app.curves) {
                Ok(()) => self.base = app.curves.clone(),
                Err(e) => app.notice = Some(format!("cannot save the curves to {}: {e}", path.display())),
            }
        }
        self.write_daemons(app, files);
    }

    /// Writes the daemon's file at once when what is to follow changed since it was last handed
    /// on: were anemo killed, no fan may come back under a curve it was taken off.
    pub fn hand_on(&mut self, app: &mut App, files: CurveFiles<'_>) {
        let follow = app.curves.fans.iter().filter(|(_, fan)| fan.follow).map(|(fan, _)| *fan).collect();
        let now = Some((follow, self.off.clone()));
        if app.control().is_some() && self.handed != now {
            self.handed = now;
            self.write_daemons(app, files);
        }
    }

    fn write_daemons(&mut self, app: &mut App, files: CurveFiles<'_>) {
        if let Err(e) = self.for_daemon(app, files) {
            app.notice = Some(format!("the daemon does not get these curves: {e}"));
        }
    }

    /// Gives the daemon, when there is one, the curves it is to go on with, when anemo controls the
    /// fans: its own. When the user's file is unusable it has none, only what the user did here,
    /// which goes onto those the daemon has; and when those cannot be read either, nowhere.
    pub fn for_daemon(&self, app: &App, files: CurveFiles<'_>) -> Result<(), String> {
        let Some((place, there)) = files.daemon else { return Ok(()) };
        if app.control().is_none() || !there() {
            return Ok(());
        }
        let mut curves = if Edits::unusable(app, files) {
            let changed = self.changed(app);
            if changed.is_empty() && self.off.is_empty() {
                return Ok(());
            }
            let mut theirs = place.read()?.unwrap_or_default();
            theirs.fans.extend(changed);
            theirs
        } else {
            app.curves.clone()
        };
        for fan in &self.off {
            if curves.fan(*fan).follow {
                curves.fan_mut(*fan).follow = false;
            }
        }
        place.write(&curves).map_err(|e| e.to_string())
    }
}

/// What has every fan follow whose curve is saved as followed.
pub fn saved_curves(app: &App) -> Vec<Request> {
    let fans = app.snapshot().map_or(&[][..], |s| &s.fans);
    fans.iter()
        .map(|f| (f.index, app.curves.fan(f.index)))
        .filter(|(_, fan)| fan.follow)
        .map(|(fan, curve)| Request::Follow { fan, curve: curve.curve })
        .collect()
}
