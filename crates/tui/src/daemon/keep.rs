//! How each fan is to run, as the daemon keeps it: read once as it starts, changed by requests, and
//! written to root's file (`settings`).
//!
//! A change of how a fan is run is written before the fans move, so that a daemon that is killed goes
//! on as it was told. But handing fans back to the Mac never waits for the disk: that is written
//! after, and again later when it fails. A speed that is dragged is followed at once, and written
//! once it rests, or now and then while it does not.
//!
//! What was set before is not lost when it does not read once: until it does it is tried again, every
//! minute and before each request, and followed from then on. What reads and is no settings stays so.
//!
//! Requests come from a user's process, so what they can cause is bounded: so many writes to the disk
//! a second, and so many fans taken in ten minutes. After that no request has another fan taken for a
//! while: it is set, and waits. One that is held stays so, but if it is handed back it waits as well,
//! so no fan goes back and forth, whoever asks for it.

#[cfg(test)]
mod tests;

use std::collections::BTreeSet;
use std::time::Duration;
use std::{fs, io};

use tokio::time::Instant;

use super::remote::wire::{Refusal, Request};
use super::{Log, remote, unix_now};
use crate::settings::{FanState, MAX_FANS, Setting, Settings, SettingsFile};
use crate::system_curves::{self, Place};

/// How long a dragged speed must rest before it is written.
const REST: Duration = Duration::from_secs(1);
/// How long after it began to change it is written all the same.
const AT_MOST: Duration = Duration::from_secs(5);
/// How long before that is tried again when it failed.
const REWRITE: Duration = Duration::from_secs(60);
/// How long before settings that do not read are tried again.
const REREAD: Duration = Duration::from_secs(60);
/// How far apart what is written at once is.
const APART: Duration = Duration::from_millis(200);
/// More fans taken anew than this, within [`TAKES_WITHIN`], and no request has another taken for as
/// long.
pub const MAX_TAKES: usize = 6;
pub const TAKES_WITHIN: Duration = Duration::from_secs(10 * 60);

pub struct Keep {
    file: SettingsFile,
    /// Who must own its folder.
    owner: u32,
    settings: Settings,
    /// The settings in the file are not known: every fan is the Mac's, and they are put aside before
    /// others are written.
    unknown: Option<Unknown>,
    /// The fans that were set to the Mac since, whatever the file says once it reads.
    to_mac: BTreeSet<u8>,
    /// They read since, which nobody has looked at yet.
    news: bool,
    /// Others were written in place of those that did not read, which nobody was told yet.
    replaced: bool,
    /// How many fans the Mac has, once that is known.
    pub count: Option<u8>,
    /// When to write what changed since it was written.
    unsaved: Option<Instant>,
    /// Since when a speed changes that was not written since.
    changing: Option<Instant>,
    /// The fans that are the Mac's again, which is part of it.
    owed: BTreeSet<u8>,
    /// When the next request may be taken.
    next: Instant,
    takes: Takes,
    /// The fans that wait because of that, and until when, in seconds since 1970.
    waiting: BTreeSet<u8>,
    waiting_until: u64,
    /// The last request had a fan wait, or not tried for, which nobody was told yet.
    late: bool,
}

/// What a request did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Change {
    Nothing,
    /// Only speeds of fans that are held at one.
    Speeds,
    /// Fans were set to the Mac, and none otherwise. It is still to be written, once they are told.
    HandedBack,
    /// A fan is no more the Mac's, which counts as a take.
    Taken,
    More,
}

impl Keep {
    /// The settings in the file; when there is none those made from the curves of 0.4, which stay.
    /// When either cannot be used every fan is the Mac's.
    pub fn load(file: &SettingsFile, curves: &Place, owner: u32, log: &mut Log<'_>) -> Keep {
        let mut keep = Keep {
            file: file.clone(),
            owner,
            settings: Settings::default(),
            unknown: None,
            to_mac: BTreeSet::new(),
            news: false,
            replaced: false,
            count: None,
            unsaved: None,
            changing: None,
            owed: BTreeSet::new(),
            next: Instant::now(),
            takes: Takes::default(),
            waiting: BTreeSet::new(),
            waiting_until: 0,
            late: false,
        };
        match read(file, owner) {
            Ok(Some(settings)) => keep.settings = settings,
            Ok(None) => keep.move_over(curves, log),
            Err((why, unknown)) => {
                keep.unknown = Some(unknown);
                log.say(format!("the settings are not used, and the fans stay with the Mac: {why}"));
            }
        }
        keep
    }

    fn move_over(&mut self, curves: &Place, log: &mut Log<'_>) {
        let (old, new) = (curves.file(), self.file.path());
        let curves = match curves.read() {
            Ok(Some(curves)) => curves,
            Ok(None) => return log.say(format!("there is no {}: the fans stay with the Mac", new.display())),
            Err(why) => {
                return log.say(format!("the curves are not used, and the fans stay with the Mac: {why}"));
            }
        };
        self.settings = self.settings.with_curves(&curves, unix_now());
        // They are followed all the same: the next start finds the same curves.
        match self.file.write(&self.settings) {
            Ok(()) => log.say(format!("the curves in {} are now in {}", old.display(), new.display())),
            Err(e) => log.say(format!("the curves in {} could not be moved over: {e}", old.display())),
        }
    }

    pub fn settings(&self) -> &Settings {
        &self.settings
    }

    /// Whether the settings could not be read, and none were set since.
    pub fn unknown(&self) -> bool {
        self.unknown.is_some()
    }

    /// When settings that did not read are to be tried again.
    pub fn reread_at(&self) -> Option<Instant> {
        self.unknown.and_then(|unknown| match unknown {
            Unknown::Unread { again } => Some(again),
            Unknown::Broken => None,
        })
    }

    /// Tries settings that did not read again. They are followed from then on as from a start, but
    /// for the fans set to the Mac since. As that takes fans unasked, it counts as a take.
    pub fn reread(&mut self, log: &mut Log<'_>) {
        let now = Instant::now();
        match read(&self.file, self.owner) {
            Ok(Some(settings)) => {
                let time = unix_now();
                let to_mac = std::mem::take(&mut self.to_mac);
                let merged = to_mac.iter().fold(settings.clone(), |settings, fan| {
                    settings.with_fan(*fan, Setting::Mac, None, time).unwrap_or(settings)
                });
                self.unsaved = (merged != settings).then_some(now);
                if merged == settings {
                    self.owed.clear();
                }
                (self.settings, self.unknown, self.news) = (merged, None, true);
                log.say("the settings read again, and are used");
                let to_hold = self.settings.fans().filter(|(_, fan)| fan.setting != Setting::Mac);
                let to_hold: Vec<u8> = to_hold.map(|(index, _)| index).collect();
                if !to_hold.is_empty() {
                    self.take(&to_hold, now, log);
                }
            }
            // It is gone. Whoever took it away starts the daemon anew, if it is to be so.
            Ok(None) => self.unknown = Some(Unknown::Unread { again: now + REREAD }),
            Err((_, unknown)) => self.unknown = Some(unknown),
        }
    }

    /// Whether settings that did not read have done so since this was last asked.
    pub fn read_since(&mut self) -> bool {
        std::mem::take(&mut self.news)
    }

    /// Whether settings that did not read were replaced since this was last asked.
    pub fn replaced(&mut self) -> bool {
        std::mem::take(&mut self.replaced)
    }

    /// Whether a fan is to be held.
    pub fn wants_any(&self) -> bool {
        self.settings.fans().any(|(_, fan)| fan.setting != Setting::Mac)
    }

    /// Does what is asked for, but for the fans: those are to follow the settings after this. An
    /// error, and nothing changed, when it is refused or could not be written. What only hands fans
    /// back is not written here, but by [`handed_back`](Self::handed_back) after.
    ///
    /// Each time a fan is no more to be the Mac's counts as a take, whatever the daemon is at: it is
    /// taken now or soon.
    pub fn change(&mut self, request: &Request, log: &mut Log<'_>) -> Result<Change, Refusal> {
        let change = self.carry_out(request, log)?;
        let settings = &self.settings;
        self.waiting.retain(|fan| settings.fan(*fan).setting != Setting::Mac);
        self.late = match request {
            Request::Set { fan, .. } => self.waits(*fan),
            Request::Import(curves) => curves.fans.keys().any(|fan| self.waits(*fan)),
            Request::AllMac => false,
        };
        Ok(change)
    }

    fn carry_out(&mut self, request: &Request, log: &mut Log<'_>) -> Result<Change, Refusal> {
        if self.reread_at().is_some() {
            self.reread(log);
        }
        let new = remote::apply(&self.settings, request, self.count.unwrap_or(MAX_FANS), unix_now())?;
        let now = Instant::now();
        if self.reread_at().is_some() {
            // Not a reason to give up what the file says of the others: it is put in once it reads.
            let to_mac: BTreeSet<u8> = match request {
                Request::AllMac => (0..MAX_FANS).collect(),
                Request::Set { fan, setting: Setting::Mac, edit: None } => [*fan].into(),
                _ => BTreeSet::new(),
            };
            if !to_mac.is_empty() {
                self.owed.extend(&to_mac);
                self.to_mac.extend(to_mac);
                self.next = now + APART;
                return Ok(Change::HandedBack);
            }
        }
        if new.revision() == self.settings.revision() {
            // Asked for again, it is tried to be written again.
            let owed = match request {
                Request::Set { fan, .. } => self.owed.contains(fan),
                Request::AllMac | Request::Import(_) => !self.owed.is_empty(),
            };
            return Ok(if owed { self.hand_back(new, now) } else { Change::Nothing });
        }
        let to_mac = |(index, fan): (u8, &FanState)| {
            fan.setting == Setting::Mac && self.settings.fan(index).setting != Setting::Mac
        };
        let only_mac = |(index, fan): (u8, &FanState)| fan.setting == Setting::Mac || self.settings.fan(index) == *fan;
        if new.fans().any(to_mac) && new.fans().all(only_mac) {
            return Ok(self.hand_back(new, now));
        }
        let speeds = new.fans().all(|(index, fan)| {
            let old = self.settings.fan(index);
            let both_fixed = matches!((old.setting, fan.setting), (Setting::Fixed(_), Setting::Fixed(_)));
            fan.curve == old.curve && (both_fixed || fan.setting == old.setting)
        });
        if speeds {
            self.settings = new;
            self.unsaved = Some((now + REST).min(*self.changing.get_or_insert(now) + AT_MOST));
            return Ok(Change::Speeds);
        }
        self.next = now + APART;
        if let Err(why) = self.write(&new, log) {
            log.say(format!("the settings stay as they were: {why}"));
            return Err(Refusal::NotSaved);
        }
        let taken = |(index, fan): (u8, &FanState)| {
            fan.setting != Setting::Mac && self.settings.fan(index).setting == Setting::Mac
        };
        let taken: Vec<u8> = new.fans().filter(|its| taken(*its)).map(|(index, _)| index).collect();
        if !taken.is_empty() {
            self.take(&taken, now, log);
        }
        self.settings = new;
        self.saved();
        Ok(if taken.is_empty() { Change::More } else { Change::Taken })
    }

    fn hand_back(&mut self, new: Settings, now: Instant) -> Change {
        let back = new
            .fans()
            .filter(|(index, fan)| fan.setting == Setting::Mac && self.settings.fan(*index).setting != Setting::Mac);
        self.owed.extend(back.map(|(index, _)| index));
        self.settings = new;
        (self.unsaved, self.next) = (Some(now), now + APART);
        Change::HandedBack
    }

    /// Writes that fans were handed back, once they were told. Whether it is written.
    pub fn handed_back(&mut self, log: &mut Log<'_>) -> bool {
        self.save(log);
        self.owed.is_empty()
    }

    fn saved(&mut self) {
        (self.unsaved, self.changing) = (None, None);
        self.owed.clear();
        self.to_mac.clear();
    }

    /// Counts that these fans are taken because of a request, or has them wait when that is too often.
    fn take(&mut self, fans: &[u8], now: Instant, log: &mut Log<'_>) {
        if !self.may_take(now, log) {
            self.waiting.extend(fans);
        }
    }

    /// Whether a request may have a fan taken now, which counts then.
    fn may_take(&mut self, now: Instant, log: &mut Log<'_>) -> bool {
        if self.left_to_wait().is_some() {
            return false;
        }
        self.takes.count(now);
        let too_many = self.takes.left(now);
        if let Some(left) = too_many {
            self.waiting_until = unix_now() + left.as_secs();
            log.say(format!("fans were taken too often: no request has another taken for {} s", left.as_secs()));
        }
        too_many.is_none()
    }

    /// Whether a request that did this is to have the fans tried for now, rather than after the wait
    /// for the next try. That counts as a take. Each step of a drag would, so those do not.
    pub fn try_now(&mut self, request: &Request, change: Change, log: &mut Log<'_>) -> bool {
        let to_hold = match request {
            Request::Set { setting, .. } => *setting != Setting::Mac,
            Request::Import(_) => self.wants_any(),
            Request::AllMac => false,
        };
        if !to_hold || change == Change::Speeds {
            return false;
        }
        let may = if change == Change::Taken { !self.late } else { self.may_take(Instant::now(), log) };
        self.late |= !may;
        may
    }

    fn write(&mut self, settings: &Settings, log: &mut Log<'_>) -> Result<(), String> {
        if self.unknown.is_none() {
            return self.file.write(settings).map_err(|e| e.to_string());
        }
        let path = self.file.path();
        let aside = path.with_extension("toml.unreadable");
        let dir = path.parent().unwrap_or(&path);
        system_curves::check_folders(dir, dir, self.owner).map_err(|e| e.to_string())?;
        // Under both names until the new one takes its place: a daemon that starts and finds none
        // would go by the curves of 0.4 again. One of these missing is fine.
        for done in [fs::remove_file(&aside), fs::hard_link(&path, &aside)] {
            match done {
                Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(format!("{}: {e}", aside.display())),
                _ => {}
            }
        }
        self.file.write(settings).map_err(|e| e.to_string())?;
        (self.unknown, self.replaced) = (None, true);
        log.say(format!("what could not be read is now {}", aside.display()));
        Ok(())
    }

    /// Writes what is not written yet.
    pub fn save(&mut self, log: &mut Log<'_>) {
        if self.unsaved.take().is_none() {
            return;
        }
        if let Err(why) = self.write(&self.settings.clone(), log) {
            log.say(format!("the fans run as they are set, but that could not be written, and is tried again: {why}"));
            (self.unsaved, self.changing) = (Some(Instant::now() + REWRITE), None);
            return;
        }
        self.saved();
    }

    /// When [`save`](Self::save) is due, when it is.
    pub fn save_at(&self) -> Option<Instant> {
        self.unsaved
    }

    /// When the next request may be taken.
    pub fn next_at(&self) -> Instant {
        self.next
    }

    /// For how long no request has another fan taken, because that was so too often.
    pub fn left_to_wait(&mut self) -> Option<Duration> {
        let left = self.takes.left(Instant::now());
        if left.is_none() {
            self.waiting.clear();
        }
        left
    }

    /// Whether a fan is to be held, and waits because of that.
    pub fn waits(&self, fan: u8) -> bool {
        self.waiting.contains(&fan) && self.takes.until.is_some_and(|until| until > Instant::now())
    }

    /// Until when those do, in seconds since 1970.
    pub fn waiting_until(&self) -> u64 {
        self.waiting_until
    }

    /// Whether a fan is to be held and does not wait.
    pub fn wants_now(&self) -> bool {
        self.settings.fans().any(|(index, fan)| fan.setting != Setting::Mac && !self.waits(index))
    }

    /// Whether the last request had a fan wait, since this was last asked.
    pub fn late(&mut self) -> bool {
        std::mem::take(&mut self.late)
    }
}

/// Why the settings in the file are not known.
#[derive(Clone, Copy)]
enum Unknown {
    /// They did not read, or are not root's alone at the moment, which may pass.
    Unread { again: Instant },
    /// They read, and are no settings.
    Broken,
}

/// The settings in the file, `None` when there is none, or why they are not known.
fn read(file: &SettingsFile, owner: u32) -> Result<Option<Settings>, (String, Unknown)> {
    let why = match file.read() {
        Ok(settings) => return Ok(settings),
        Err(why) => why,
    };
    let path = file.path();
    let dir = path.parent().unwrap_or(&path);
    let reads = system_curves::check_folders(dir, dir, owner).is_ok()
        && system_curves::read_trusted(&path, owner).is_ok_and(|text| text.is_some());
    if !reads {
        return Err((why, unread()));
    }
    // It may read only since.
    file.read().map_err(|why| (why, Unknown::Broken))
}

fn unread() -> Unknown {
    Unknown::Unread { again: Instant::now() + REREAD }
}

/// How often fans were taken anew.
#[derive(Default)]
struct Takes {
    times: Vec<Instant>,
    until: Option<Instant>,
}

impl Takes {
    fn count(&mut self, now: Instant) {
        self.times.retain(|then| now.saturating_duration_since(*then) < TAKES_WITHIN);
        self.times.push(now);
        if self.times.len() > MAX_TAKES {
            self.times.clear();
            self.until = Some(now + TAKES_WITHIN);
        }
    }

    fn left(&mut self, now: Instant) -> Option<Duration> {
        self.until = self.until.filter(|until| *until > now);
        self.until.map(|until| until - now)
    }
}
