//! The curves between the screen and the files: the user's own, which more than one anemo may
//! read and write, and the daemon's (`system_curves`), which every user of this Mac shares.
//!
//! Where there is a daemon's file, it says which fans are followed, and by which curve: anemo
//! opens showing that, and goes on with what the daemon did. So opening it changes nothing. Only
//! what the user does here is written, to both files, onto what they hold by then: fan by fan,
//! and of a fan only its curve or whether it is followed, whichever was changed. A file that
//! could not be read is not written.

#[cfg(test)]
mod tests;

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::time::{Duration, Instant};

use anemo_core::control::Request;

use crate::app::App;
use crate::config::{self, Curves};
use crate::system_curves::Place;

/// How long anemo counts as starting while it waits for the lease: the daemon, or another anemo,
/// takes up to about 13 s to hand back the fans of a killed one.
pub const STARTING: Duration = Duration::from_secs(15);
/// How long before what the daemon's file did not take is written again.
const AGAIN: Duration = Duration::from_secs(3);

/// Where the curves are saved.
#[derive(Clone, Copy)]
pub struct CurveFiles<'a> {
    /// The user's own, when there is a home for it.
    pub own: Option<&'a Path>,
    /// The daemon's. It is written only when it is there: made with the daemon, it stays while that
    /// starts anew.
    pub daemon: &'a Place,
}

/// What was changed of a fan.
#[derive(Clone, Copy, Debug, Default)]
struct Change {
    curve: bool,
    follow: bool,
}

/// The fans that were changed, and what of them.
type Changes = BTreeMap<u8, Change>;

/// Puts the changes, as `from` has them, onto `onto`.
fn put(changes: &Changes, from: &Curves, onto: &mut Curves) {
    for (&index, change) in changes {
        let fan = from.fan(index);
        if change.curve {
            onto.fan_mut(index).curve = fan.curve;
        }
        if change.follow {
            onto.fan_mut(index).follow = fan.follow;
        }
    }
}

/// The curves to show: the daemon's, and for fans it says nothing of the user's own, which are not
/// followed then. Without a daemon's file, the user's own.
fn shown(own: &Curves, daemons: Option<Curves>) -> Curves {
    let Some(mut curves) = daemons else { return own.clone() };
    for (&index, fan) in &own.fans {
        curves.fans.entry(index).or_insert_with(|| config::FanCurve { follow: false, ..fan.clone() });
    }
    curves
}

/// What the user did here, and has to get to the files yet.
pub struct Edits {
    /// The user's own file, as last read or written.
    own: Curves,
    /// The curves as last looked at: what differs since is the user's doing.
    seen: Curves,
    to_own: Changes,
    to_daemon: Changes,
    /// Something was added to `to_daemon` since it was last tried.
    news: bool,
    tried: Option<Instant>,
}

impl Edits {
    /// Reads both files, for `app` to show.
    pub fn open(app: &mut App, files: CurveFiles<'_>) -> Edits {
        let daemons = daemons(app, files);
        let own = match files.own.map(config::load) {
            None => Curves::default(),
            Some(Ok(curves)) => curves,
            Some(Err(why)) => {
                // Not saved over this session: the user's file stays as it is, to be fixed.
                let instead = if daemons.is_some() { "the daemon's curves" } else { "default curves" };
                app.curves_problem = Some(format!("{why} · {instead}, edits not saved here"));
                Curves::default()
            }
        };
        app.curves = shown(&own, daemons);
        Edits {
            own,
            seen: app.curves.clone(),
            to_own: Changes::new(),
            to_daemon: Changes::new(),
            news: false,
            tried: None,
        }
    }

    /// Takes down what changed on the screen since it was last looked at.
    fn look(&mut self, app: &App) {
        let fans: BTreeSet<u8> = self.seen.fans.keys().chain(app.curves.fans.keys()).copied().collect();
        for index in fans {
            let (before, now) = (self.seen.fan(index), app.curves.fan(index));
            let (curve, follow) = (before.curve != now.curve, before.follow != now.follow);
            if curve || follow {
                for changes in [&mut self.to_own, &mut self.to_daemon] {
                    let change = changes.entry(index).or_default();
                    change.curve |= curve;
                    change.follow |= follow;
                }
                self.news = true;
            }
        }
        if self.news {
            self.seen = app.curves.clone();
        }
    }

    /// The user asks for this. A fan set to Mac or to a speed follows no curve, whatever a file says
    /// that the screen does not show.
    fn asked(&mut self, app: &App, request: &Request) {
        let every = || app.snapshot().map_or(&[][..], |s| &s.fans).iter().map(|f| f.index).collect();
        let fans: Vec<u8> = match request {
            Request::Release { fan }
            | Request::Hold { fan, .. }
            | Request::Step { fan, .. }
            | Request::Follow { fan, .. } => vec![*fan],
            Request::ReleaseAll | Request::HoldAll { .. } | Request::StepAll { .. } | Request::FixAll => every(),
            Request::FollowAll { curves } => curves.iter().map(|(fan, _)| *fan).collect(),
        };
        for fan in fans {
            self.to_daemon.entry(fan).or_default().follow = true;
            self.news = true;
        }
    }

    /// Has a request carried out, by `send`, once what it means for the daemon is in its file: were
    /// anemo killed in between, no fan may come back under a curve it was taken off.
    pub fn carry_out(
        &mut self,
        app: &mut App,
        files: CurveFiles<'_>,
        request: Option<Request>,
        send: impl FnOnce(Request),
    ) {
        if let Some(request) = &request {
            self.asked(app, request);
        }
        self.hand_on(app, files, Instant::now());
        request.map(send);
    }

    /// anemo has just got the lease it waited for: the files are read anew, since the anemo that
    /// had it may have changed them. What has the fans follow them, when that is so soon (`up`)
    /// after it started that it is starting still: another only handed back a killed one's fans,
    /// say. Later on it is the user's to ask, who has looked at another anemo's fans until now.
    pub fn take_over(&mut self, app: &mut App, files: CurveFiles<'_>, up: Duration) -> Vec<Request> {
        self.look(app);
        let daemons = daemons(app, files);
        if !self.read_own(app, files) && daemons.is_none() {
            return Vec::new();
        }
        let mut curves = shown(&self.own, daemons);
        for changes in [&self.to_own, &self.to_daemon] {
            put(changes, &app.curves, &mut curves);
        }
        app.curves = curves;
        app.point = 0;
        self.seen = app.curves.clone();
        if up < STARTING { saved_curves(app) } else { Vec::new() }
    }

    /// Reads the user's own file again. Whether it can be gone by; when not, nothing is saved to it
    /// from then on.
    fn read_own(&mut self, app: &mut App, files: CurveFiles<'_>) -> bool {
        let Some(path) = files.own.filter(|_| app.curves_problem.is_none()) else { return false };
        match config::load_saved(path) {
            Ok(Some(curves)) => self.own = curves,
            // Nobody's changes to take in: what it held last is kept.
            Ok(None) => {}
            Err(why) => {
                app.notice = Some(format!("{why} · curves are not saved any more"));
                app.curves_problem = Some(format!("{why} · edits not saved here"));
                return false;
            }
        }
        true
    }

    /// Saves what was changed to the user's own file, leaving a notice when it cannot.
    pub fn save(&mut self, app: &mut App, files: CurveFiles<'_>) {
        self.look(app);
        if self.to_own.is_empty() || !self.read_own(app, files) {
            return;
        }
        let Some(path) = files.own else { return };
        put(&self.to_own, &app.curves, &mut self.own);
        match config::save(path, &self.own) {
            Ok(()) => self.to_own.clear(),
            Err(e) => app.notice = Some(format!("cannot save the curves to {}: {e}", path.display())),
        }
    }

    /// Writes what was changed to the daemon's file, at once when there is anything new, else again
    /// after a while when that failed.
    pub fn hand_on(&mut self, app: &mut App, files: CurveFiles<'_>, now: Instant) {
        self.look(app);
        let wait = !self.news && self.tried.is_some_and(|then| now.saturating_duration_since(then) < AGAIN);
        if wait {
            return;
        }
        let news = self.news;
        if let Err(e) = self.tell_daemon(app, files)
            && news
        {
            app.notice = Some(format!("the daemon does not know of this yet: {e}"));
        }
        if app.control().is_some() {
            self.news = false;
            self.tried = Some(now);
        }
    }

    /// The same, for the last time, as anemo ends: why it could not, when it could not.
    pub fn last(&mut self, app: &App, files: CurveFiles<'_>) -> Result<(), String> {
        self.look(app);
        self.tell_daemon(app, files)
    }

    /// Only an anemo that controls the fans says what is followed.
    fn tell_daemon(&mut self, app: &App, files: CurveFiles<'_>) -> Result<(), String> {
        if self.to_daemon.is_empty() || app.control().is_none() {
            return Ok(());
        }
        if let Some(theirs) = files.daemon.read()? {
            let mut curves = theirs.clone();
            put(&self.to_daemon, &app.curves, &mut curves);
            if curves != theirs {
                files.daemon.write(&curves).map_err(|e| e.to_string())?;
            }
        }
        self.to_daemon.clear();
        Ok(())
    }
}

/// The daemon's curves, when there is a file of them that can be used. The daemon does not use
/// another either.
fn daemons(app: &mut App, files: CurveFiles<'_>) -> Option<Curves> {
    files.daemon.read().unwrap_or_else(|why| {
        app.notice = Some(format!("the daemon follows no curve: {why}"));
        None
    })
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
