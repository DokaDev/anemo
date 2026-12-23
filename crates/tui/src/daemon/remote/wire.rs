//! What a window of anemo and the daemon say to each other: a line of JSON for each message.
//!
//! Each side begins with a [`Hello`]. When the protocols are the same, the daemon goes on with the
//! whole [`State`], again whenever it changes, and the window may send [`Request`]s. Every line of
//! the window's after its hello gets one [`Answer`], in their order; other messages may come
//! between.
//!
//! A window says what is to be, not which key was pressed, so a request that arrives twice does no
//! more than one. The last one wins, but for a curve: an edit says which state it began from
//! ([`Edit`]), and is refused when that is no longer the state.
//!
//! The daemon is root and the window is not. So nothing here takes more than a line of a fixed
//! length, a value out of bounds is refused and never bent into place, no line can cause a panic,
//! and what is wrong with one is said by a [`Refusal`], which quotes nothing. No message has a path
//! or a command in it.
//!
//! Fields that a side does not know are ignored. A window takes a mode, a word or a whole message
//! it does not know for just that, so a newer daemon can say more within the same protocol. The
//! daemon refuses what it does not know.

#[cfg(test)]
mod tests;

use std::collections::BTreeSet;
use std::sync::mpsc as std_mpsc;

use anemo_core::curve::Curve;
use serde::{Deserialize, Serialize};

use crate::config::{Curves, FanCurve};
use crate::settings::{MAX_FANS, NoSetting, Setting, from_pairs, to_pairs};

/// Goes up when a window and a daemon could misunderstand each other.
pub const PROTOCOL: u32 = 1;
/// The longest line a window may send, in bytes, without its end. The curves of [`MAX_FANS`] fans
/// fit, whatever their numbers.
pub const MAX_FROM_WINDOW: usize = 4 * 1024;
/// The longest line the daemon sends: the state of [`MAX_FANS`] fans fits.
pub const MAX_FROM_DAEMON: usize = 8 * 1024;
/// The longest version, in bytes.
const MAX_VERSION: usize = 32;

/// The first line of each side. It keeps this form in every protocol, so two that differ can still
/// tell.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Hello {
    pub protocol: u32,
    /// For people to read. One that was received is short, and only of letters, digits and `.+-`.
    pub version: String,
}

impl Hello {
    /// This anemo's.
    pub fn own() -> Hello {
        Hello { protocol: PROTOCOL, version: env!("CARGO_PKG_VERSION").into() }
    }

    fn checked(self) -> Option<Hello> {
        let plain = |b: u8| b.is_ascii_alphanumeric() || b".+-".contains(&b);
        let fine = (1..=MAX_VERSION).contains(&self.version.len()) && self.version.bytes().all(plain);
        fine.then_some(self)
    }
}

/// What a window asks for.
#[derive(Clone, Debug, PartialEq)]
pub enum Request {
    /// Have a fan run like this from now on. Without an edit it keeps its curve.
    Set { fan: u8, setting: Setting, edit: Option<Edit> },
    /// Leave every fan to the Mac. The curves are kept.
    AllMac,
    /// Take these curves, and follow those that are to be (`Settings::with_curves`).
    Import(Curves),
}

/// A new curve, and the revision of the state it was made from. While someone edits a curve, a
/// newer state in which that fan's curve is still the old one may be taken for the one it began
/// from: then only a change of that curve stands in the way.
#[derive(Clone, Debug, PartialEq)]
pub struct Edit {
    pub curve: Curve,
    pub seen: u64,
}

/// The revision with the request in it, which is the one from before when it changed nothing; or
/// why nothing was changed.
pub type Answer = Result<u64, Refusal>;

/// Why a request changed nothing, or why the daemon does not serve this window at all.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Refusal {
    /// Only the user who installed the daemon, and root, may control the fans.
    NotAllowed,
    /// The protocols differ.
    OtherProtocol,
    /// Too many windows are connected.
    TooMany,
    /// The line is too long, is no message, or has a value out of bounds.
    NotUnderstood,
    /// The request names a mode the daemon does not know.
    UnknownMode,
    /// The Mac has no such fan.
    NoSuchFan,
    /// The curve was edited from a state that is no longer the daemon's.
    Changed,
    /// The settings could not be written, so the fans were left as they were.
    NotSaved,
    /// The fans are handed back as asked, but that could not be written yet: a daemon that starts
    /// anew before it is would run them as they were set before.
    HandedBackNotSaved,
    /// It is done, but how the other fans were set before could not be read: they are the Mac's, and
    /// the old settings are put aside.
    OthersUnread,
    /// The fan is set so, but was not taken now: that was done too often in a short time. Its state
    /// says about when it is ([`Fan::again`]).
    NotYet,
    /// The daemon could not take the request in time.
    Busy,
    /// One that this version does not know. Only received.
    #[serde(other)]
    Unknown,
}

/// How things stand: what was set, and what is done about it.
#[derive(Clone, Debug, PartialEq)]
pub struct State {
    /// `Settings::revision`. What is done can change without it.
    pub revision: u64,
    /// The daemon's fans, each once.
    pub fans: Vec<Fan>,
    /// What keeps the daemon from running the fans as they are set, when something does.
    pub overruled: Option<Overruled>,
    /// About when that ends, or the daemon tries again, in seconds since 1970, when it is known.
    pub until: Option<u64>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Fan {
    pub index: u8,
    /// `None` for a mode that this version does not know. Only received.
    pub setting: Option<Setting>,
    pub curve: Curve,
    /// `FanState::since`.
    pub since: Option<u64>,
    pub now: Now,
    /// The fan it goes along with: nobody set this one, but the Mac runs none while that is held.
    pub along: Option<u8>,
    /// About when the daemon tries for it again, in seconds since 1970: it is to be held and is not,
    /// for the reason in `now`.
    pub again: Option<u64>,
}

/// What becomes of a fan at the moment. The speeds are not here: a window reads them itself.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Now {
    /// The Mac runs it.
    Mac,
    /// Nobody holds it, and it stays at its minimum: the Mac runs none while another is held.
    AtMinimum,
    /// The daemon is taking it, which can take seconds.
    Taking,
    /// The daemon holds it.
    Held,
    /// It did not go back to the Mac: it is at its maximum, and tried again.
    NotBack,
    /// Another program holds it, and it is left alone.
    Elsewhere,
    /// Not held: the firmware did not let go of it.
    NotLetGo,
    /// Not held: the Mac took it back too often.
    TakenBack,
    /// Not held: no CPU or GPU temperature reads.
    NoTemperature,
    /// Not held: the SMC refused.
    Refused,
    /// Not held yet: fans were taken too often in a short time.
    TakenTooOften,
    /// One that this version does not know. Only received.
    #[serde(other)]
    Unknown,
}

/// What goes before the settings.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Overruled {
    /// Too hot: every held fan is at its maximum.
    Hot,
    /// It got too hot again and again: they stay at their maximum until it has been cool a while.
    HotAgain,
    /// No CPU or GPU temperature reads: the fans are with the Mac.
    NoTemperature,
    /// Fans were taken too often in a short time: those to be held wait a while, and none is held.
    TakenTooOften,
    /// The daemon ended badly too often: the fans are with the Mac.
    Crashed,
    /// The settings could not be read: the fans are with the Mac.
    BadSettings,
    /// An anemo that controls the fans itself has them.
    Aside,
    /// The SMC does not open or answer.
    NoSmc,
    /// A fan that is to be held does not read.
    FanUnread,
    /// The daemon hung a while ago, and waits before it goes on.
    Hung,
    /// Something else is in the way, which the daemon's log tells.
    Trouble,
    /// One that this version does not know. Only received.
    #[serde(other)]
    Unknown,
}

/// A line of a window's.
#[derive(Clone, Debug, PartialEq)]
pub enum FromWindow {
    Hello(Hello),
    Request(Request),
}

/// A line of the daemon's.
#[derive(Clone, Debug, PartialEq)]
pub enum FromDaemon {
    Hello(Hello),
    State(State),
    Answer(Answer),
    /// A message that this version does not know, to be passed over. Only received.
    Unknown,
}

/// A request on its way from the socket to the daemon, which sends one answer. It may come too
/// late for anyone to hear.
#[derive(Debug)]
pub struct Ask {
    pub request: Request,
    pub answer: std_mpsc::Sender<Answer>,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum WindowLine {
    Hello(Hello),
    Set(SetLine),
    AllMac,
    Import(Vec<CurveLine>),
}

#[derive(Serialize, Deserialize)]
struct SetLine {
    fan: u8,
    mode: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    rpm: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    points: Option<Vec<[f64; 2]>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    seen: Option<u64>,
}

#[derive(Serialize, Deserialize)]
struct CurveLine {
    fan: u8,
    follow: bool,
    points: Vec<[f64; 2]>,
}

/// One of them is there. As fields, for one that is not known to be ignored.
#[derive(Default, Serialize, Deserialize)]
struct DaemonLine {
    #[serde(skip_serializing_if = "Option::is_none")]
    hello: Option<Hello>,
    #[serde(skip_serializing_if = "Option::is_none")]
    state: Option<StateLine>,
    #[serde(skip_serializing_if = "Option::is_none")]
    done: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    refused: Option<Refusal>,
}

#[derive(Serialize, Deserialize)]
struct StateLine {
    revision: u64,
    fans: Vec<FanLine>,
    #[serde(skip_serializing_if = "Option::is_none")]
    overruled: Option<Overruled>,
    #[serde(skip_serializing_if = "Option::is_none")]
    until: Option<u64>,
}

#[derive(Serialize, Deserialize)]
struct FanLine {
    fan: u8,
    mode: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    rpm: Option<u32>,
    points: Vec<[f64; 2]>,
    #[serde(skip_serializing_if = "Option::is_none")]
    since: Option<u64>,
    now: Now,
    #[serde(skip_serializing_if = "Option::is_none")]
    along: Option<u8>,
    #[serde(skip_serializing_if = "Option::is_none")]
    again: Option<u64>,
}

/// The line, without its end. `None` when it is longer than the other side reads.
fn line(message: &impl Serialize, max: usize) -> Option<String> {
    serde_json::to_string(message).ok().filter(|line| line.len() <= max)
}

/// Whether every fan there can be, and none twice.
fn each_once(fans: impl IntoIterator<Item = u8>) -> bool {
    let mut seen = BTreeSet::new();
    fans.into_iter().all(|fan| fan < MAX_FANS && seen.insert(fan))
}

impl FromWindow {
    /// The line for this, without its end. `None` when it is too long, which takes curves for more
    /// than [`MAX_FANS`] fans.
    pub fn to_line(&self) -> Option<String> {
        let message = match self {
            FromWindow::Hello(hello) => WindowLine::Hello(hello.clone()),
            FromWindow::Request(Request::Set { fan, setting, edit }) => {
                let (mode, rpm) = setting.to_parts();
                WindowLine::Set(SetLine {
                    fan: *fan,
                    mode: mode.into(),
                    rpm,
                    points: edit.as_ref().map(|edit| to_pairs(&edit.curve)),
                    seen: edit.as_ref().map(|edit| edit.seen),
                })
            }
            FromWindow::Request(Request::AllMac) => WindowLine::AllMac,
            FromWindow::Request(Request::Import(curves)) => {
                let curve = |(fan, its): (&u8, &FanCurve)| CurveLine {
                    fan: *fan,
                    follow: its.follow,
                    points: to_pairs(&its.curve),
                };
                WindowLine::Import(curves.fans.iter().map(curve).collect())
            }
        };
        line(&message, MAX_FROM_WINDOW)
    }

    /// Reads a line, without its end. Whatever is in it, it is a message within all bounds or a
    /// refusal to send back.
    pub fn from_line(line: &[u8]) -> Result<FromWindow, Refusal> {
        const NOT: Refusal = Refusal::NotUnderstood;
        if line.len() > MAX_FROM_WINDOW {
            return Err(NOT);
        }
        let request = match serde_json::from_slice(line).map_err(|_| NOT)? {
            WindowLine::Hello(hello) => return hello.checked().map(FromWindow::Hello).ok_or(NOT),
            WindowLine::Set(set) => {
                let setting = Setting::from_parts(&set.mode, set.rpm).map_err(|why| match why {
                    NoSetting::UnknownMode => Refusal::UnknownMode,
                    NoSetting::BadSpeed => NOT,
                })?;
                let edit = match (set.points, set.seen) {
                    (None, None) => None,
                    (Some(points), Some(seen)) => Some(Edit { curve: from_pairs(&points).ok_or(NOT)?, seen }),
                    _ => return Err(NOT),
                };
                if set.fan >= MAX_FANS {
                    return Err(Refusal::NoSuchFan);
                }
                Request::Set { fan: set.fan, setting, edit }
            }
            WindowLine::AllMac => Request::AllMac,
            WindowLine::Import(lines) => {
                if lines.iter().any(|its| its.fan >= MAX_FANS) {
                    return Err(Refusal::NoSuchFan);
                }
                if !each_once(lines.iter().map(|its| its.fan)) {
                    return Err(NOT);
                }
                let curve =
                    |its: CurveLine| Some((its.fan, FanCurve { curve: from_pairs(&its.points)?, follow: its.follow }));
                Request::Import(Curves { fans: lines.into_iter().map(curve).collect::<Option<_>>().ok_or(NOT)? })
            }
        };
        Ok(FromWindow::Request(request))
    }
}

impl FromDaemon {
    /// The line for this, without its end. `None` when it is too long, which takes more than
    /// [`MAX_FANS`] fans.
    pub fn to_line(&self) -> Option<String> {
        let message = match self {
            FromDaemon::Hello(hello) => DaemonLine { hello: Some(hello.clone()), ..DaemonLine::default() },
            FromDaemon::State(state) => DaemonLine { state: Some(StateLine::of(state)), ..DaemonLine::default() },
            FromDaemon::Answer(Ok(revision)) => DaemonLine { done: Some(*revision), ..DaemonLine::default() },
            FromDaemon::Answer(Err(why)) => DaemonLine { refused: Some(*why), ..DaemonLine::default() },
            FromDaemon::Unknown => DaemonLine::default(),
        };
        line(&message, MAX_FROM_DAEMON)
    }

    /// Reads a line, without its end. `None` when it is no message or has a value out of bounds.
    pub fn from_line(line: &[u8]) -> Option<FromDaemon> {
        if line.len() > MAX_FROM_DAEMON {
            return None;
        }
        match serde_json::from_slice(line).ok()? {
            DaemonLine { hello: Some(hello), state: None, done: None, refused: None } => {
                hello.checked().map(FromDaemon::Hello)
            }
            DaemonLine { hello: None, state: Some(state), done: None, refused: None } => {
                state.checked().map(FromDaemon::State)
            }
            DaemonLine { hello: None, state: None, done: Some(revision), refused: None } => {
                Some(FromDaemon::Answer(Ok(revision)))
            }
            DaemonLine { hello: None, state: None, done: None, refused: Some(why) } => {
                Some(FromDaemon::Answer(Err(why)))
            }
            DaemonLine { hello: None, state: None, done: None, refused: None } => Some(FromDaemon::Unknown),
            _ => None,
        }
    }
}

impl StateLine {
    fn of(state: &State) -> StateLine {
        let fan = |fan: &Fan| {
            let (mode, rpm) = fan.setting.map_or(("unknown", None), Setting::to_parts);
            FanLine {
                fan: fan.index,
                mode: mode.into(),
                rpm,
                points: to_pairs(&fan.curve),
                since: fan.since,
                now: fan.now,
                along: fan.along,
                again: fan.again,
            }
        };
        StateLine {
            revision: state.revision,
            fans: state.fans.iter().map(fan).collect(),
            overruled: state.overruled,
            until: state.until,
        }
    }

    fn checked(self) -> Option<State> {
        if !each_once(self.fans.iter().map(|fan| fan.fan)) {
            return None;
        }
        let fan = |fan: FanLine| {
            let setting = match Setting::from_parts(&fan.mode, fan.rpm) {
                Ok(setting) => Some(setting),
                Err(NoSetting::UnknownMode) => None,
                Err(NoSetting::BadSpeed) => return None,
            };
            Some(Fan {
                index: fan.fan,
                setting,
                curve: from_pairs(&fan.points)?,
                since: fan.since,
                now: fan.now,
                along: fan.along,
                again: fan.again,
            })
        };
        let fans = self.fans.into_iter().map(fan).collect::<Option<_>>()?;
        Some(State { revision: self.revision, fans, overruled: self.overruled, until: self.until })
    }
}
