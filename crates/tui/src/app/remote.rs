//! The app as a remote control: the daemon alone has the fans, and says how they stand; what the
//! keys and the mouse ask for goes to it.
//!
//! What it said last is what the screen shows, whoever asked for it. What was asked for here and has
//! no answer yet ([`Remote::wished`]) counts only where the next step begins, and for the handle of a
//! bar: a drag is felt at once. One request at a time is on its way, and of what waits behind it
//! only the newest of each fan, so a drag never runs behind the pointer. Without a connection
//! nothing waits: it is dropped, and said so.
//!
//! An edited curve goes along with the curve it was made from. When another window's is there
//! instead, that one stays, and the edit is dropped and said so.

#[cfg(test)]
mod tests;

use std::collections::BTreeMap;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anemo_core::control::{ControlError, ControlStatus, FanControl, GUARD_CELSIUS, Guard, Request as Asked};
use anemo_core::curve::Curve;
use anemo_core::fan::FanReading;

use super::{App, Daemons, Other, Page, ReadOnly, TOO_OFTEN, UNSAID};
use crate::daemon::install::INSTALL;
use crate::daemon::remote::client::{Apart, News, NotSent};
use crate::daemon::remote::wire::{self, Answer, Edit, Hello, Now, Overruled, PROTOCOL, Refusal, Request, State};
use crate::format;
use crate::mode::{Mode, Shown};
use crate::settings::{Rpm, Setting};
use crate::slider::Slides;

/// How long no daemon must have answered before there is none: one that is just being started, or
/// has many windows at once, does not answer for a moment either.
pub const NONE_AFTER: Duration = Duration::from_secs(4);
/// The same where one is installed: launchd takes up to 10 s to start it anew.
pub const DOWN_AFTER: Duration = Duration::from_secs(12);
/// How long before a fan the daemon left held is said to need `--restore`: until then a new daemon
/// hands it back.
pub const LEFT_AFTER: Duration = Duration::from_secs(30);
const LOOK_EVERY: Duration = Duration::from_secs(1);

/// What is said as the install is offered.
pub const OFFER: &str =
    "y installs the anemo daemon, which controls the fans (sudo asks your password) · other keys: no";

/// The same over a daemon of an older version.
pub const OFFER_ANEW: &str =
    "y replaces the older anemo daemon with this version (sudo asks your password) · other keys: no";
/// What is said when the daemon's curves take the place of those just drawn.
const DREW: &str = "these are the daemon's curves · what you drew is in your own file: anemo daemon apply brings it in";
/// The same when it did not get there.
const DREW_UNSAVED: &str = "these are the daemon's curves · what you drew could not be saved, and is gone";

/// How the window stands with the daemon.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum Link {
    /// It has yet to hear.
    #[default]
    Looking,
    /// Connected to this one.
    To(Hello),
    Apart(Apart),
}

/// A curve edited here.
#[derive(Clone, Debug, PartialEq)]
struct Edited {
    curve: Curve,
    /// The daemon's that it was made from.
    from: Curve,
}

/// What is asked for a fan.
#[derive(Clone, Debug, Default, PartialEq)]
struct Want {
    /// `None`: as it is set.
    setting: Option<Setting>,
    edited: Option<Edited>,
}

#[derive(Clone, Debug, PartialEq)]
enum Sent {
    AllMac,
    Set { fan: u8, want: Want, seen: u64 },
}

/// What a window knows of the daemon.
#[derive(Debug, Default)]
pub struct Remote {
    pub link: Link,
    /// Connected to this one, which has yet to say how things stand.
    coming: Option<Hello>,
    /// What the daemon said last. It no longer holds while there is no connection.
    last: Option<State>,
    /// Asked for here, and not sent yet: every fan to the Mac, and after that these.
    all_mac: bool,
    wants: BTreeMap<u8, Want>,
    /// Sent, and without an answer yet.
    sent: Option<Sent>,
    /// Since when no daemon answers, and whether that is long enough for there to be none.
    none_since: Option<Instant>,
    none: bool,
    /// When it was last looked whether a daemon that is gone left a fan held, and whether it did.
    looked: Option<Instant>,
    left_held: bool,
    /// The speeds set before were told of.
    greeted: bool,
    /// The daemon is another user's, as far as was heard last.
    barred: bool,
    /// A curve was drawn while no daemon was there, and whether it is in the user's own file by now.
    drew: Option<bool>,
}

impl Remote {
    /// How things stand, while the daemon is there to say.
    pub fn state(&self) -> Option<&State> {
        self.last.as_ref().filter(|_| matches!(self.link, Link::To(_)))
    }

    /// The same, when the daemon has the fans: while it stands aside for another anemo it knows
    /// nothing of them.
    fn runs(&self) -> Option<&State> {
        self.state().filter(|state| state.overruled != Some(Overruled::Aside))
    }

    /// No daemon answers, and not for long: one that was killed is being started anew, say. It has
    /// yet to say that it is one, so nothing is to be made of an anemo that runs.
    pub fn none_for_a_moment(&self) -> bool {
        self.none_since.is_some() && !self.none
    }

    /// The daemon's version, when it is another than this one's.
    pub fn other_version(&self) -> Option<&str> {
        match &self.link {
            Link::To(hello) if hello.version != env!("CARGO_PKG_VERSION") => Some(&hello.version),
            _ => None,
        }
    }

    /// What the daemon says of a fan.
    pub fn fan(&self, index: u8) -> Option<&wire::Fan> {
        self.runs()?.fans.iter().find(|fan| fan.index == index)
    }

    /// What was asked for a fan here and is not answered yet.
    fn wished(&self, index: u8) -> Option<Setting> {
        let waits = self.wants.get(&index).and_then(|want| want.setting);
        waits.or(self.all_mac.then_some(Setting::Mac)).or(match &self.sent {
            Some(Sent::AllMac) => Some(Setting::Mac),
            Some(Sent::Set { fan, want, .. }) if *fan == index => want.setting,
            _ => None,
        })
    }

    /// The edit on its way for a fan.
    fn sent_edit(&self, index: u8) -> Option<&Edited> {
        match &self.sent {
            Some(Sent::Set { fan, want, .. }) if *fan == index => want.edited.as_ref(),
            _ => None,
        }
    }

    /// The curve to show for a fan: as edited here, else the daemon's.
    fn curve(&self, fan: &wire::Fan) -> Curve {
        let waits = self.wants.get(&fan.index).and_then(|want| want.edited.as_ref());
        waits.or(self.sent_edit(fan.index)).map_or_else(|| fan.curve.clone(), |edited| edited.curve.clone())
    }

    fn wishes(&self) -> bool {
        self.all_mac || !self.wants.is_empty() || self.sent.is_some()
    }

    /// Drops all that was asked for and is not answered. Whether there was anything.
    fn drop_wishes(&mut self) -> bool {
        let any = self.wishes();
        (self.all_mac, self.sent) = (false, None);
        self.wants.clear();
        any
    }

    fn want(&mut self, index: u8, setting: Setting) {
        self.wants.entry(index).or_default().setting = Some(setting);
    }

    /// Takes a curve for this fan, when it is another than the one it would have anyway.
    fn edit(&mut self, index: u8, curve: Curve) {
        let Some(daemons) = self.fan(index).map(|fan| fan.curve.clone()) else { return };
        let before = self.wants.get(&index).and_then(|want| want.edited.as_ref()).map(|edited| edited.from.clone());
        let from = before.or(self.sent_edit(index).map(|edited| edited.curve.clone())).unwrap_or(daemons);
        let edited = (curve != from).then_some(Edited { curve, from });
        let want = self.wants.entry(index).or_default();
        want.edited = edited;
        if *want == Want::default() {
            self.wants.remove(&index);
        }
    }

    /// The edits whose curve is another window's by now are dropped. Their fans.
    fn overtaken(&mut self) -> Vec<u8> {
        let mut fans = Vec::new();
        for fan in self.last.iter().flat_map(|state| &state.fans) {
            let sent = match &self.sent {
                Some(Sent::Set { fan: index, want, .. }) if *index == fan.index => want.edited.as_ref(),
                _ => None,
            };
            let ours = |edited: &Edited| fan.curve == edited.from || fan.curve == edited.curve;
            let Some(want) = self.wants.get(&fan.index) else { continue };
            if want.edited.as_ref().is_some_and(|edited| !ours(edited)) && !sent.is_some_and(ours) {
                fans.push(fan.index);
            }
        }
        for fan in &fans {
            // Only the edit: how the fan is to run was asked for all the same, where it is not so yet.
            let coming = match &self.sent {
                Some(Sent::AllMac) => Some(Setting::Mac),
                Some(Sent::Set { fan: index, want, .. }) if index == fan => want.setting,
                _ => None,
            };
            let set = coming.or(self.fan(*fan).and_then(|its| its.setting));
            let want = self.wants.entry(*fan).or_default();
            want.edited = None;
            want.setting.take_if(|setting| Some(*setting) == set);
        }
        self.wants.retain(|_, want| *want != Want::default());
        fans
    }

    /// The next request to send, when none is on its way.
    pub fn next(&mut self) -> Option<Request> {
        if self.sent.is_some() || self.state().is_none() {
            return None;
        }
        if std::mem::take(&mut self.all_mac) {
            self.sent = Some(Sent::AllMac);
            return Some(Request::AllMac);
        }
        // A fan that is handed back goes first, and without its curve, which could have it refused.
        let back = self.wants.iter_mut().find(|(_, want)| want.setting == Some(Setting::Mac));
        if let Some((&fan, want)) = back {
            let seen = self.last.as_ref()?.revision;
            want.setting = None;
            self.wants.retain(|_, want| *want != Want::default());
            let want = Want { setting: Some(Setting::Mac), edited: None };
            self.sent = Some(Sent::Set { fan, want, seen });
            return Some(Request::Set { fan, setting: Setting::Mac, edit: None });
        }
        while let Some((fan, want)) = self.wants.pop_first() {
            let state = self.last.as_ref()?;
            let set = state.fans.iter().find(|its| its.index == fan).and_then(|its| its.setting);
            // A mode this version does not know cannot be said again with a new curve.
            let Some(setting) = want.setting.or(set) else { continue };
            let seen = state.revision;
            let edit = want.edited.as_ref().map(|edited| Edit { curve: edited.curve.clone(), seen });
            self.sent = Some(Sent::Set { fan, want, seen });
            return Some(Request::Set { fan, setting, edit });
        }
        None
    }

    /// Takes in the answer to what was sent: what to say of it, and the fan whose curve another window
    /// changed meanwhile.
    fn answered(&mut self, answer: Answer) -> (Option<Refusal>, Option<u8>) {
        let Some(Sent::Set { fan, want: Want { setting, edited: Some(edited) }, seen }) = self.sent.take() else {
            return (done(answer).unwrap_or_else(Some), None);
        };
        let its = self.last.iter().flat_map(|state| &state.fans).find(|its| its.index == fan);
        let (curve, set) = (its.map(|its| &its.curve), its.and_then(|its| its.setting));
        let newer = self.wants.entry(fan).or_default();
        let (said, mut lost) = match done(answer) {
            Ok(said) => (said, false),
            Err(why) => {
                // What was drawn on from this one has the daemon's to go by again.
                if curve == Some(&edited.from) {
                    newer.edited.iter_mut().for_each(|newest| newest.from = edited.from.clone());
                }
                if why == Refusal::Changed {
                    // Something else was changed, not this curve: it is asked again from there.
                    let again =
                        curve == Some(&edited.from) && self.last.as_ref().is_some_and(|state| state.revision != seen);
                    // How the fan is to run is asked again whatever became of its curve, but where it is
                    // so already.
                    newer.setting = newer.setting.or(setting.filter(|setting| again || Some(*setting) != set));
                    if again && newer.edited.is_none() {
                        newer.edited = Some(edited);
                    }
                    (None, !again)
                } else {
                    (Some(why), false)
                }
            }
        };
        // Whatever the answer: with nothing on its way, an edit that was not made from the curve the
        // daemon has now would write over another window's.
        lost |= newer.edited.take_if(|newest| curve != Some(&newest.from)).is_some();
        self.wants.retain(|_, want| *want != Want::default());
        (said, lost.then_some(fan))
    }
}

impl App {
    /// The daemon, if any, has the fans, and this window is a remote control for it, or, with `--view`,
    /// only shows what it says.
    pub fn follow_daemon(&mut self) {
        self.remote = Some(Remote::default());
        self.settle();
    }

    /// The curves are the daemon's: what is done to them here does not go to the user's file.
    pub fn daemons_curves(&self) -> bool {
        self.remote.as_ref().is_some_and(|remote| remote.last.is_some())
    }

    /// A curve is drawn here, which the user's own file has once that is `saved`. Not where the curves
    /// are the daemon's.
    pub fn drawn(&mut self, saved: bool) {
        let own = !self.daemons_curves();
        if let Some(remote) = self.remote.as_mut().filter(|remote| own && (!saved || remote.drew.is_some())) {
            remote.drew = Some(saved);
        }
    }

    /// Whether who has the fans is known from the daemon itself.
    pub fn knows_who(&self) -> bool {
        self.remote
            .as_ref()
            .and_then(Remote::runs)
            .is_some_and(|state| state.fans.iter().all(|fan| fan.now != Now::Elsewhere))
    }

    /// Takes in what the client tells.
    pub fn on_news(&mut self, news: News, now: Instant) {
        let Some(remote) = &mut self.remote else { return };
        match news {
            News::Connected(hello) => {
                // Until it says how things stand, nothing is known: the state from before is another's.
                remote.coming = Some(hello);
                return;
            }
            News::State(state) => self.on_state(state),
            News::Answer(answer) => {
                let fan = match remote.sent {
                    Some(Sent::Set { fan, .. }) => Some(fan),
                    _ => None,
                };
                let (said, overtaken) = remote.answered(answer);
                let waiting = fan.and_then(|fan| remote.fan(fan)).filter(|fan| waits(fan));
                let said = said.map(|why| match waiting {
                    // With the time.
                    Some(fan) if why == Refusal::NotYet => waits_words(fan),
                    _ => refused_words(why).to_owned(),
                });
                self.notice = overtaken.map(overtaken_words).or(said).or(self.notice.take());
            }
            News::Apart(why) => {
                let nobody = matches!(why, Apart::NoDaemon | Apart::Lost);
                remote.none_since = if nobody { remote.none_since.or(Some(now)) } else { None };
                remote.none &= nobody;
                // Its daemon may only be starting anew: this user is not asked to install another.
                remote.barred |= why == Apart::NotAllowed;
                let said = match &why {
                    Apart::Unusable(why) => Some(format!("the daemon cannot be used: {why}")),
                    _ => None,
                };
                (remote.link, remote.coming) = (Link::Apart(why), None);
                self.notice = if remote.drop_wishes() {
                    Some("the daemon is gone: what was asked last may be done or not, and is not asked again".into())
                } else {
                    said.or(self.notice.take())
                };
                self.drag = None;
            }
        }
        self.settle();
    }

    fn on_state(&mut self, state: State) {
        let edited = self.selected_fan_index().filter(|_| self.page == Page::Curve);
        let Some(remote) = &mut self.remote else { return };
        if let Some(hello) = remote.coming.take() {
            remote.link = Link::To(hello);
            (remote.none_since, remote.none, remote.left_held) = (None, false, false);
            remote.barred = false;
        }
        let was = remote.last.replace(state);
        if remote.runs().is_none() {
            // Another anemo has the fans now: what waits would come when nobody expects it.
            if remote.all_mac || !remote.wants.is_empty() {
                self.notice = Some("another anemo has the fans now: what was asked last is not done".into());
            }
            remote.all_mac = false;
            remote.wants.clear();
        }
        // They are the daemon's from now on, whatever was wrong with the user's.
        self.curves_problem = None;
        let other = |fan: &wire::Fan| self.curves.fan(fan.index).curve != fan.curve;
        let differs = remote.last.iter().flat_map(|state| &state.fans).any(other);
        let drew = remote.drew.take().filter(|_| differs);
        let overtaken = remote.overtaken();
        let Some(state) = remote.state().cloned() else { return };
        if let Some(fan) = overtaken.first() {
            self.notice = Some(overtaken_words(*fan));
        } else if let Some(fan) = edited
            && let Some(was) = &was
            && !remote.wishes()
            && let Some((before, after)) = find(was, fan).zip(find(&state, fan))
            && before.curve != after.curve
            && self.curves.fan(fan).curve != after.curve
        {
            self.notice = Some(format!("another window changed the curve of fan {fan}"));
        }
        let was_waiting = |index| was.as_ref().and_then(|was| find(was, index)).is_some_and(waits);
        let overruled = was.as_ref().and_then(|was| was.overruled);
        let first = !std::mem::replace(&mut remote.greeted, true);
        if state.overruled != overruled
            && let Some(why) = state.overruled.and_then(overruled_words)
        {
            self.notice = Some(why.into());
        } else if let Some(saved) = drew {
            self.notice = Some(if saved { DREW } else { DREW_UNSAVED }.into());
        } else if let Some(fan) = state.fans.iter().find(|fan| waits(fan) && !was_waiting(fan.index)) {
            self.notice = Some(waits_words(fan));
        } else if first {
            let version = remote.other_version().map(|its| {
                let this = env!("CARGO_PKG_VERSION");
                format!("the daemon is anemo {its}, this is {this} · {INSTALL} has it run this one")
            });
            self.notice = greeting(&state).or(version).or(self.notice.take());
        }
    }

    fn selected_fan_index(&self) -> Option<u8> {
        self.snapshot.as_ref()?.fans.get(self.selected).map(|fan| fan.index)
    }

    /// Sees how long no daemon has answered, and then, by `marked`, whether one left a fan held.
    pub fn watch_remote(&mut self, now: Instant, marked: impl FnOnce() -> bool) {
        let Some(remote) = &mut self.remote else { return };
        let Some(since) = remote.none_since else { return };
        let gone = now.saturating_duration_since(since);
        let was = (remote.none, remote.left_held);
        remote.none = gone >= if self.daemon { DOWN_AFTER } else { NONE_AFTER };
        if gone >= LEFT_AFTER && remote.looked.is_none_or(|at| now.saturating_duration_since(at) >= LOOK_EVERY) {
            (remote.looked, remote.left_held) = (Some(now), marked());
        }
        if (remote.none, remote.left_held) != was {
            self.settle();
        }
    }

    /// Has the screen show what the daemon says, and nothing else of what was asked for.
    pub(super) fn settle(&mut self) {
        let Some(remote) = &self.remote else { return };
        for fan in remote.last.iter().flat_map(|state| &state.fans) {
            let shown = self.curves.fan_mut(fan.index);
            (shown.curve, shown.follow) = (remote.curve(fan), fan.setting == Some(Setting::Custom));
        }
        let runs = remote.runs();
        if self.read_only() == Some(ReadOnly::View) {
            if let Some(state) = runs {
                self.other_anemo = Some(Other::Daemon(daemons(state)));
            }
            return;
        }
        let control = match runs {
            Some(state) => Ok(self.status_of(state)),
            None => Err(self.why_apart(remote)),
        };
        match control {
            // Told apart from what was so before, unless it was not known.
            Ok(status) if self.control.is_ok() => self.on_control(status),
            control => {
                let old = self.read_only().map(|why| self.read_only_words(why));
                if self.offer && control.is_ok() || self.notice.is_some() && self.notice == old {
                    (self.offer, self.notice) = (false, None);
                }
                self.control = control;
            }
        }
        // It was for a reason that is gone.
        if self.offer && self.read_only().is_none_or(|why| self.offers(why).is_none()) {
            self.offer = false;
            self.notice.take_if(|said| *said == OFFER || *said == OFFER_ANEW);
        }
    }

    fn why_apart(&self, remote: &Remote) -> ReadOnly {
        match &remote.link {
            // It is connected, and has not said how things stand.
            Link::To(_) if remote.state().is_some() => ReadOnly::OtherAnemo,
            Link::Apart(Apart::NotAllowed) => ReadOnly::NotAllowed,
            Link::Apart(Apart::OtherProtocol(its)) if its.protocol > PROTOCOL => ReadOnly::NewerDaemon,
            Link::Apart(Apart::OtherProtocol(_)) => ReadOnly::OtherProtocol,
            Link::Apart(Apart::TooMany) => ReadOnly::TooMany,
            Link::Apart(Apart::Unusable(_)) => ReadOnly::Unusable,
            Link::Apart(_) if remote.left_held => ReadOnly::LeftHeld,
            Link::Apart(_) if remote.none && self.daemon => ReadOnly::DaemonDown,
            Link::Apart(_) if remote.none => ReadOnly::NoDaemon,
            _ => ReadOnly::Connecting,
        }
    }

    /// The daemon's state as the controller of an anemo that holds the fans itself would say it.
    fn status_of(&self, state: &State) -> ControlStatus {
        let hot = matches!(state.overruled, Some(Overruled::Hot | Overruled::HotAgain));
        let reads = |index| self.snapshot.as_ref().and_then(|s| s.fans.iter().find(|f| f.index == index));
        let fan = |fan: &wire::Fan| {
            let its = reads(fan.index);
            let fixed = match fan.setting {
                Some(Setting::Fixed(rpm)) => Some(rpm.get()),
                _ => None,
            };
            let max = its.and_then(|its| its.max).filter(|_| hot);
            let set = fixed.map(|rpm| its.map_or(rpm, |its| within(its, rpm)));
            let target = max.or(set).or(its.and_then(|its| its.target)).unwrap_or_default();
            let control = match fan.now {
                Now::Taking => FanControl::Taking { target },
                Now::Held if fixed.is_some() => FanControl::Held { target },
                Now::Held => FanControl::Following { target },
                Now::NotBack => FanControl::NotBack,
                Now::NotLetGo => FanControl::Failed(ControlError::Timeout),
                Now::TakenBack => FanControl::Failed(ControlError::TakenBack),
                Now::NoTemperature => FanControl::Failed(ControlError::Blind),
                // Which answer it gave, the daemon's log has.
                Now::Refused => FanControl::Failed(UNSAID),
                Now::TakenTooOften => FanControl::Failed(TOO_OFTEN),
                Now::Mac | Now::AtMinimum | Now::Elsewhere | Now::Unknown => FanControl::System,
            };
            (fan.index, control)
        };
        let hottest = || self.snapshot.as_ref().and_then(|s| s.hottest()).unwrap_or_default();
        ControlStatus {
            fans: state.fans.iter().map(fan).collect(),
            guard: hot.then(|| Guard::Hot(hottest().max(GUARD_CELSIUS))),
            along: state.fans.iter().filter_map(|fan| Some((fan.index, fan.along?))).collect(),
            unlocked: state.fans.iter().any(|fan| fan.now == Now::AtMinimum),
            fixed: state.fans.iter().filter_map(|fan| Some((fan.index, set_speed(fan)?))).collect(),
            kept_at_max: state.overruled == Some(Overruled::HotAgain),
            ..ControlStatus::default()
        }
    }

    /// How a fan runs, by what the daemon says.
    pub(super) fn shown_by_daemon(&self, fan: &FanReading) -> Option<Shown> {
        let its = self.remote.as_ref()?.fan(fan.index)?;
        let mode = match its.setting {
            Some(Setting::Fixed(_)) => Mode::Fixed,
            Some(Setting::Mac) if its.along.is_none() => Mode::Mac,
            _ => Mode::Curve,
        };
        let target = || match mode {
            Mode::Fixed => self.fan_control(fan.index).and_then(FanControl::target).or_else(|| set_speed(its)),
            _ => fan.target,
        };
        Some(match its.now {
            Now::Held if mode == Mode::Mac => Shown::Going(mode),
            Now::Held => Shown::In(mode, target()),
            Now::Taking => Shown::Going(mode),
            Now::NotBack => Shown::NotBack,
            Now::Elsewhere => Shown::Elsewhere,
            Now::AtMinimum => Shown::Parked,
            _ => Shown::In(Mode::Mac, None),
        })
    }

    /// The mode asked for here, of a fan or of all of them, that has no answer yet.
    pub(super) fn wished_mode(&self, slides: Slides) -> Option<Mode> {
        let remote = self.remote.as_ref()?;
        let mode = |index| {
            remote.wished(index).map(|setting| match setting {
                Setting::Mac => Mode::Mac,
                Setting::Fixed(_) => Mode::Fixed,
                Setting::Custom => Mode::Curve,
            })
        };
        match slides {
            Slides::Fan { index, .. } => mode(index),
            Slides::All => {
                let mut modes = self.snapshot.as_ref()?.fans.iter().map(|fan| mode(fan.index));
                let first = modes.next()??;
                modes.all(|other| other == Some(first)).then_some(first)
            }
        }
    }

    /// Where the handle of a bar goes until the daemon answers.
    pub(super) fn wished_speed(&self, slides: Slides) -> Option<f64> {
        let remote = self.remote.as_ref()?;
        let speed = |fan: &FanReading| match remote.wished(fan.index)? {
            Setting::Fixed(rpm) => Some(within(fan, rpm.get())),
            _ => None,
        };
        let fans = &self.snapshot.as_ref()?.fans;
        match slides {
            Slides::Fan { index, .. } => speed(fans.iter().find(|fan| fan.index == index)?),
            Slides::All => {
                let first = speed(fans.first()?)?;
                // Of the ones asked for together, the first may have its answer already.
                let same = |fan: &FanReading| {
                    speed(fan).or_else(|| self.set_or_wished(fan)).is_some_and(|rpm| (rpm - first).abs() < 1.0)
                };
                fans.iter().all(same).then_some(first)
            }
        }
    }

    /// The speed a fan is set to, or asked to be.
    fn set_or_wished(&self, fan: &FanReading) -> Option<f64> {
        let remote = self.remote.as_ref()?;
        match remote.wished(fan.index) {
            Some(Setting::Fixed(rpm)) => Some(within(fan, rpm.get())),
            Some(_) => None,
            None => remote.fan(fan.index).and_then(set_speed).map(|rpm| within(fan, rpm)),
        }
    }

    /// The speed a step for a fan starts from: what it is set to, else where its curve has it, else
    /// what it turns at, in whole hundreds.
    fn step_from(&self, fan: &FanReading) -> Option<f64> {
        let its = self.remote.as_ref()?.fan(fan.index)?;
        let follows = its.now == Now::Held && self.remote.as_ref()?.wished(fan.index) != Some(Setting::Mac);
        self.set_or_wished(fan).or(fan.target.filter(|_| follows)).or(fan.actual.map(hundreds))
    }

    /// Takes down what is asked for here, to be sent. The screen goes on showing how things are.
    pub fn ask(&mut self, asked: Asked) {
        let fans: Vec<FanReading> = self.snapshot.as_ref().map(|s| s.fans.clone()).unwrap_or_default();
        let one = |index: u8| fans.iter().find(|fan| fan.index == index);
        // The daemon answers for one it does not have.
        let mut speeds: Vec<(u8, f64)> = Vec::new();
        let mut follow = Vec::new();
        let mut edit = Vec::new();
        let mut mac = None;
        let all_at = |rpm: f64| {
            let (low, high) = self.shared_range().unwrap_or((0.0, f64::MAX));
            fans.iter().map(|fan| (fan.index, rpm.clamp(low, high))).collect::<Vec<_>>()
        };
        match asked {
            Asked::Hold { fan, rpm } => speeds.push((fan, one(fan).map_or(rpm, |its| within(its, rpm)))),
            Asked::Step { fan, by } => {
                speeds.extend(one(fan).and_then(|its| Some((fan, within(its, self.step_from(its)? + by)))));
            }
            Asked::FixAll => {
                speeds.extend(fans.iter().filter_map(|its| Some((its.index, within(its, self.step_from(its)?)))));
            }
            Asked::HoldAll { rpm } => speeds = all_at(rpm),
            Asked::StepAll { by } => {
                let set: Option<Vec<f64>> = fans.iter().map(|fan| self.set_or_wished(fan)).collect();
                let turn: Vec<f64> = fans.iter().filter_map(|fan| self.set_or_wished(fan).or(fan.actual)).collect();
                let from = match set.as_deref() {
                    Some([first, rest @ ..]) if rest.iter().all(|rpm| (rpm - first).abs() < 1.0) => Some(*first),
                    _ if turn.is_empty() => None,
                    _ => Some(hundreds(turn.iter().sum::<f64>() / turn.len() as f64)),
                };
                speeds = from.map(|from| all_at(from + by)).unwrap_or_default();
            }
            Asked::Follow { fan, curve } => follow.push((fan, curve)),
            Asked::FollowAll { curves } => follow = curves,
            Asked::Curve { fan, curve } => edit.push((fan, curve)),
            Asked::Release { fan } => mac = Some(vec![fan]),
            Asked::ReleaseAll => mac = Some(Vec::new()),
        }
        let Some(remote) = &mut self.remote else { return };
        for (fan, rpm) in speeds {
            if let Some(rpm) = Rpm::new(rpm) {
                remote.want(fan, Setting::Fixed(rpm));
            }
        }
        for (fan, curve) in follow {
            remote.edit(fan, curve);
            remote.want(fan, Setting::Custom);
        }
        for (fan, curve) in edit {
            remote.edit(fan, curve);
        }
        match mac.as_deref() {
            Some([]) => {
                // The curves edited before go all the same.
                remote.wants.retain(|_, want| want.edited.is_some());
                remote.wants.values_mut().for_each(|want| want.setting = None);
                remote.all_mac = true;
            }
            Some(fans) => fans.iter().for_each(|fan| remote.want(*fan, Setting::Mac)),
            None => {}
        }
        self.settle();
    }

    /// The next request for the daemon. A view has none, whatever was asked.
    pub fn next_request(&mut self) -> Option<Request> {
        if self.read_only().is_some() {
            return None;
        }
        self.remote.as_mut()?.next()
    }

    /// What was to be sent could not be: it is dropped, with all that waits.
    pub fn not_sent(&mut self, why: NotSent) {
        let Some(remote) = &mut self.remote else { return };
        remote.drop_wishes();
        self.notice = Some(match why {
            NotSent::Apart => "not connected to the daemon: that was not done".into(),
            NotSent::Waiting | NotSent::TooLong => "the daemon did not take that: it was not done".into(),
        });
        self.settle();
    }

    /// A key or the mouse asks for what this anemo may not do: why, or the offer to change that.
    pub(super) fn refuse(&mut self, why: ReadOnly) {
        let offer = self.offers(why);
        self.offer = offer.is_some();
        self.notice = Some(offer.map_or_else(|| self.read_only_words(why), str::to_owned));
    }

    /// Whether a key for a fan brings the offer to install the daemon, as things stand.
    pub fn would_offer(&self) -> bool {
        self.read_only().is_some_and(|why| self.offers(why).is_some())
    }

    /// The offer to install the daemon, where that helps against this reason.
    fn offers(&self, why: ReadOnly) -> Option<&'static str> {
        let barred = self.remote.as_ref().is_none_or(|remote| remote.barred);
        match why {
            _ if barred || !self.can_install => None,
            ReadOnly::NoDaemon | ReadOnly::DaemonDown => Some(OFFER),
            ReadOnly::OtherProtocol => Some(OFFER_ANEW),
            _ => None,
        }
    }

    /// A daemon was just installed, and may take a moment to answer.
    pub fn expect_daemon(&mut self, now: Instant) {
        if let Some(remote) = self.remote.as_mut().filter(|remote| remote.none_since.is_some()) {
            (remote.none_since, remote.none) = (Some(now), false);
        }
        self.settle();
    }

    /// Why the curve of this fan cannot be edited here now, though the fans can be set.
    pub(super) fn no_edit(&self, index: u8) -> Option<String> {
        let remote = self.remote.as_ref()?;
        match remote.fan(index).map(|fan| fan.setting) {
            Some(Some(_)) => None,
            Some(None) => Some(format!("this version does not know how fan {index} is set: its curve stays as it is")),
            None => Some(format!("the daemon has not read fan {index} yet: its curve stays as it is")),
        }
    }
}

fn find(state: &State, index: u8) -> Option<&wire::Fan> {
    state.fans.iter().find(|fan| fan.index == index)
}

fn set_speed(fan: &wire::Fan) -> Option<f64> {
    match fan.setting? {
        Setting::Fixed(rpm) => Some(rpm.get()),
        _ => None,
    }
}

fn within(fan: &FanReading, rpm: f64) -> f64 {
    fan.min.zip(fan.max).filter(|(min, max)| min <= max).map_or(rpm, |(min, max)| rpm.clamp(min, max))
}

fn hundreds(rpm: f64) -> f64 {
    (rpm / 100.0).round() * 100.0
}

/// What the daemon has, for a window that only looks.
fn daemons(state: &State) -> Daemons {
    let those = |has: fn(Now) -> bool| state.fans.iter().filter(|fan| has(fan.now)).map(|fan| fan.index).collect();
    Daemons {
        follows: those(|now| matches!(now, Now::Held | Now::Taking)),
        stuck: those(|now| now == Now::NotBack),
        hot: matches!(state.overruled, Some(Overruled::Hot | Overruled::HotAgain)),
    }
}

/// The speeds that were set before this window opened: they are easily forgotten.
fn greeting(state: &State) -> Option<String> {
    let fixed = |fan: &wire::Fan| {
        let since = fan.since.map(|since| format!(" for {}", ago(since))).unwrap_or_default();
        Some(format!("fan {} is set to {} rpm{since}", fan.index, format::rpm(set_speed(fan)?)))
    };
    let fans: Vec<String> = state.fans.iter().filter_map(fixed).collect();
    (!fans.is_empty()).then(|| format!("{}, with or without a window", fans.join(", ")))
}

/// How long ago that was, in seconds since 1970, in its largest unit: `3 days`.
pub fn ago(since: u64) -> String {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs();
    let gone = now.saturating_sub(since);
    let (many, unit) = match gone {
        0..60 => return "less than a minute".into(),
        60..3600 => (gone / 60, "minute"),
        3600..86_400 => (gone / 3600, "hour"),
        _ => (gone / 86_400, "day"),
    };
    format!("{many} {unit}{}", if many == 1 { "" } else { "s" })
}

fn overtaken_words(fan: u8) -> String {
    format!("another window changed the curve of fan {fan} meanwhile: yours is not taken, this is theirs")
}

/// Whether the daemon did what it was asked, with what there is to say of it all the same.
pub fn done(answer: Answer) -> Result<Option<Refusal>, Refusal> {
    match answer {
        Ok(_) => Ok(None),
        Err(why @ (Refusal::HandedBackNotSaved | Refusal::OthersUnread | Refusal::NotYet)) => Ok(Some(why)),
        Err(why) => Err(why),
    }
}

/// It is to be held, and fans were taken too often for that now.
fn waits(fan: &wire::Fan) -> bool {
    fan.now == Now::TakenTooOften
}

fn waits_words(fan: &wire::Fan) -> String {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs();
    let when = fan.again.map(|again| format!(", about {} min", again.saturating_sub(now).div_ceil(60).max(1)));
    format!("fan {} is set, and waits{}: fans were taken too often", fan.index, when.unwrap_or_default())
}

/// What the daemon says besides that it did what it was asked, or why it did not, in words.
pub fn refused_words(why: Refusal) -> &'static str {
    match why {
        Refusal::NotAllowed => "only the user who installed the daemon, and root, may control the fans",
        Refusal::OtherProtocol => "the daemon is of a version that does not understand this one",
        Refusal::TooMany => "the daemon has too many windows already",
        Refusal::NotUnderstood | Refusal::UnknownMode => "the daemon did not understand that: nothing was changed",
        Refusal::NoSuchFan => "the daemon knows no such fan: nothing was changed",
        Refusal::Changed => "another window changed it meanwhile: nothing was changed",
        Refusal::NotSaved => "the daemon could not save that: the fans are left as they were",
        Refusal::HandedBackNotSaved => "handed back, not saved: a daemon that starts anew would hold it as before",
        Refusal::OthersUnread => "it is set · how the other fans were set could not be read: they are the Mac's now",
        Refusal::NotYet => "it is set, and waits: fans were taken too often in a short time",
        Refusal::Busy => "the daemon is busy: nothing was changed",
        Refusal::Unknown => "the daemon did not do that, for a reason this version does not know",
    }
}

/// What keeps the daemon from running the fans as they are set. Heat, and another anemo, are said
/// elsewhere.
pub fn overruled_words(why: Overruled) -> Option<&'static str> {
    Some(match why {
        Overruled::Hot | Overruled::Aside => return None,
        Overruled::HotAgain => "too hot again and again: the fans stay at their maximum until it was cool a while",
        Overruled::NoTemperature => "no CPU temperature reads: the fans are with the Mac until one does",
        Overruled::TakenTooOften => "fans were taken too often: those to be held wait a while",
        Overruled::Crashed => "the daemon ended badly too often: the fans are with the Mac until it is installed anew",
        Overruled::BadSettings => "the daemon's settings cannot be read: the fans are with the Mac",
        Overruled::NoSmc => "the daemon cannot reach the SMC: the fans are with the Mac",
        Overruled::FanUnread => "a fan does not read: the fans are with the Mac",
        Overruled::Hung => "the daemon hung a while ago: the fans are with the Mac until it goes on",
        Overruled::Trouble | Overruled::Unknown => "the daemon does not hold the fans now: its log says why",
    })
}
