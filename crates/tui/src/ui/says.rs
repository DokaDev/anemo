//! What a window says of the daemon that has the fans: that one is Fixed low while the Mac is hot, why
//! the fans are with the Mac or at their maximum, why it only looks, and the offer to install one.
//!
//! Each is said in full where there is room, and else in fewer words that are whole all the same.
//! Without a daemon that windows control, all but the last two are silent.

#[cfg(test)]
mod tests;

use anemo_core::control::{COOL_CELSIUS, COOL_FOR, ControlError, FanControl};

use super::{Said, fans, fans_named};
use crate::app::remote::{Link, Remote, overruled_words, refused_words};
use crate::app::{App, Other, ReadOnly, TOO_OFTEN, UNSAID, control_error};
use crate::daemon::remote::wire::{Now, Overruled, Refusal};

fn note(app: &App, long: String, short: Vec<String>) -> Said {
    Said { long, short, wrong: None, style: app.theme.manual() }
}

/// The offer to install the daemon, with the key that takes it. Any other key is a no.
pub(super) fn offered(app: &App) -> Option<Said> {
    let (what, again) = match app.read_only().filter(|_| app.offer)? {
        ReadOnly::OtherProtocol => ("update", ""),
        ReadOnly::DaemonDown => ("install", " again"),
        _ => ("install", ""),
    };
    let long = format!("{what} the anemo daemon{again} to control the fans? y yes, with your password · n no");
    let short = vec![
        format!("{what} the daemon{again}? y yes · n no"),
        format!("{what} daemon? y/n"),
        format!("{what}? y/n"),
        "y/n?".into(),
    ];
    Some(note(app, long, short))
}

/// A fan that the daemon keeps slow while the Mac is hot: it does not speed up by itself, and whoever
/// set it may have done so days ago.
pub(super) fn low_and_hot(app: &App) -> Option<Said> {
    // What is wrong with a fan is said first, a notice or not.
    if super::elsewhere(app).or_else(|| super::of_fans(app)).is_some() {
        return None;
    }
    let low = app.snapshot()?.fans.iter().filter(|fan| fans::low_while_hot(fan, app));
    let fans: Vec<u8> = low.map(|fan| fan.index).collect();
    let (are, it) = match fans.len() {
        0 => return None,
        1 => ("is", "it"),
        _ => ("are", "them"),
    };
    let (named, hot) = (fans_named(&fans), format!("{:.0}°", fans::HOT));
    let plain = format!("{named} {are} Fixed low while the Mac is over {hot}");
    let long = match app.read_only() {
        None => format!("{plain} · raise {it} or give {it} back"),
        Some(_) => plain.clone(),
    };
    let short = vec![
        plain,
        format!("{named} Fixed low, Mac over {hot}"),
        format!("{named} Fixed low"),
        "Fixed low".into(),
        "low!".into(),
    ];
    Some(Said { style: app.theme.error(), ..note(app, long, short) })
}

/// The fans stay at their maximum, for the Mac got too hot again and again.
pub(super) fn kept_at_max(app: &App) -> Option<Said> {
    let state = app.remote.as_ref()?.state()?;
    if state.overruled != Some(Overruled::HotAgain) {
        return None;
    }
    let cool = format!("under {COOL_CELSIUS:.0}° for {} min", COOL_FOR.as_secs() / 60);
    let plain = format!("{}too hot again and again: fans at max until {cool}", app.icons.hot());
    let long = if app.read_only().is_none() { format!("{plain} · a/A give them back") } else { plain.clone() };
    let short = vec![plain, format!("fans at max until {cool}"), "too hot: kept at max".into()];
    Some(Said { short, ..super::wrong(app, long, None, "too hot") })
}

/// `in about 8 min`, or `soon`: when something is tried again.
fn until(at: u64, about: &str) -> String {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_secs();
    match at.saturating_sub(now) {
        0..60 => "soon".into(),
        left @ 60..3600 => format!("in {about}{} min", left.div_ceil(60)),
        left => format!("in {about}{} h", left.div_ceil(3600)),
    }
}

/// Fans that were to be held and are not: which, why, and when they are tried again.
pub(super) fn refused(app: &App) -> Option<Said> {
    let failed: Vec<(u8, ControlError)> = match (app.control(), &app.remote) {
        (Some(control), _) => {
            let error = |(fan, state): &(u8, FanControl)| match state {
                FanControl::Failed(e) if *e != TOO_OFTEN => Some((*fan, *e)),
                _ => None,
            };
            control.fans.iter().filter_map(error).collect()
        }
        // A view knows it from the daemon alone.
        (None, Some(remote)) => told(remote),
        (None, None) => Vec::new(),
    };
    let (fans, errors): (Vec<u8>, Vec<_>) = failed.into_iter().unzip();
    let e = errors.first()?;
    let why = if errors.iter().all(|other| other == e) { format!(": {}", control_error(*e)) } else { String::new() };
    let named = fans_named(&fans);
    let mut long = format!("{named} not held{why}");
    let mut short = Vec::new();
    let again = |fan: &u8| app.remote.as_ref().and_then(|remote| remote.fan(*fan)?.again);
    if let Some(at) = fans.iter().filter_map(again).min() {
        short = vec![long.clone(), format!("{named} not held · again {}", until(at, ""))];
        long = format!("{long} · tried again {}", until(at, "about "));
        // Why goes before when, where there is room for one.
        short.swap(0, 1);
    }
    Some(Said { long, short, wrong: Some((fans, "not held")), style: app.theme.error() })
}

fn told(remote: &Remote) -> Vec<(u8, ControlError)> {
    let fans = remote.state().map_or(&[][..], |state| &state.fans);
    let error = |now| match now {
        Now::NotLetGo => Some(ControlError::Timeout),
        Now::TakenBack => Some(ControlError::TakenBack),
        Now::NoTemperature => Some(ControlError::Blind),
        Now::Refused => Some(UNSAID),
        _ => None,
    };
    fans.iter().filter_map(|fan| Some((fan.index, error(fan.now)?))).collect()
}

/// Why the fans are with the Mac though something else is set, and about when that is tried again.
pub(super) fn waits(app: &App) -> Option<Said> {
    let state = app.remote.as_ref()?.state()?;
    let Some(overruled) = state.overruled else { return switched(app) };
    let (long, short) = match overruled {
        Overruled::Hot | Overruled::HotAgain | Overruled::Aside => return None,
        Overruled::NoTemperature => ("no CPU temperature reads", "no CPU °C"),
        Overruled::TakenTooOften => ("switched too often", "switched too often"),
        Overruled::Crashed => ("the daemon failed too often, install it again", "daemon failed"),
        Overruled::BadSettings => ("the daemon cannot read its settings", "settings unreadable"),
        Overruled::NoSmc => ("the SMC does not answer", "fans not reached"),
        Overruled::FanUnread => ("a fan does not read", "a fan does not read"),
        Overruled::Hung => ("the daemon hung a while ago", "daemon hung"),
        Overruled::Trouble | Overruled::Unknown => {
            ("the daemon does not hold the fans, its log says why", "see daemon log")
        }
    };
    let plain = format!("{long}: the Mac runs them");
    let plain = if long.contains("fans") { plain } else { plain.replace("runs them", "runs the fans") };
    let (long, mut shorter) = match state.until {
        Some(at) => {
            let again = until(at, "");
            let tried = format!("{plain} · tried again {}", until(at, "about "));
            (tried, vec![format!("{short} · again {again}")])
        }
        None => (plain, vec![format!("{short} · Mac runs the fans"), format!("{short} · Mac")]),
    };
    shorter.push(short.into());
    Some(note(app, long, shorter))
}

/// Fans that are set and wait, since fans were taken too often, while others are held.
fn switched(app: &App) -> Option<Said> {
    let state = app.remote.as_ref()?.state()?;
    let waiting = || state.fans.iter().filter(|fan| fan.now == Now::TakenTooOften);
    let fans: Vec<u8> = waiting().map(|fan| fan.index).collect();
    if fans.is_empty() {
        return None;
    }
    let plain = format!("{} wait{}", fans_named(&fans), if fans.len() == 1 { "s" } else { "" });
    let when = |about| waiting().filter_map(|fan| fan.again).min().map(|at| format!(" · held {}", until(at, about)));
    let long = format!("{plain}: switched too often{}", when("about ").unwrap_or_default());
    Some(note(app, long, vec![format!("{plain}{}", when("").unwrap_or_default()), plain, "waits".into()]))
}

/// Why this window only looks.
pub(super) fn read_only(app: &App, why: ReadOnly) -> Said {
    let long = format!("{}{}", app.icons.read_only(), why.words());
    let short: &[&str] = match why {
        ReadOnly::Connecting => &["view only: no answer from the daemon"],
        ReadOnly::NoDaemon => &["view only: install the daemon to control", "view only: no daemon"],
        ReadOnly::DaemonDown => &[
            "read-only: the anemo daemon does not answer · anemo daemon install",
            "view only: the daemon does not answer",
            "view only: daemon down",
        ],
        ReadOnly::LeftHeld => &["a fan may be held: run anemo --restore", "run anemo --restore"],
        ReadOnly::NotAllowed => &["view only: the daemon is another user's", "view only: other user"],
        ReadOnly::OtherProtocol => &["view only: update the daemon to control", "view only: old daemon"],
        ReadOnly::NewerDaemon => &["view only: update anemo to control", "view only: update anemo"],
        ReadOnly::TooMany => &["view only: too many windows are open", "view only: many windows"],
        ReadOnly::Unusable => &["view only: anemo daemon status tells why", "view only: daemon trouble"],
        ReadOnly::OtherAnemo if app.remote.is_some() => &["view only: another anemo has the fans"],
        _ => return note(app, long, Vec::new()),
    };
    let last = if why == ReadOnly::LeftHeld { "--restore" } else { "view only" };
    note(app, long, short.iter().chain([&last]).map(|words| (*words).to_owned()).collect())
}

/// Before the daemon's first word, or that there is none: a moment in which nothing is said to be wrong.
pub(super) fn is_looking(app: &App) -> bool {
    app.remote.as_ref().is_some_and(|remote| remote.link == Link::Looking)
}

/// A fan reads held, and by whom is not known, for the daemon that would tell does not answer.
pub(super) fn whose_is_unknown(app: &App) -> bool {
    let Some(remote) = &app.remote else { return false };
    matches!(app.read_only(), Some(ReadOnly::Connecting | ReadOnly::DaemonDown | ReadOnly::LeftHeld))
        && (remote.none_for_a_moment() || !matches!(app.other_anemo, Some(Other::Anemo)))
}

/// Whether the notice says why a key does nothing in this window, which only looks.
pub(super) fn is_why(app: &App, why: ReadOnly) -> bool {
    app.remote.is_some() && why != ReadOnly::View && app.notice.as_deref() == Some(&read_only(app, why).long)
}

/// Whether this notice is the daemon's answer to what was asked for here: a no, or that it is not all
/// done.
pub(super) fn is_answer(notice: &str) -> bool {
    use Refusal::*;
    let refusals = [NotAllowed, OtherProtocol, TooMany, NotUnderstood, UnknownMode, NoSuchFan, Changed, NotSaved];
    let more = [HandedBackNotSaved, OthersUnread, NotYet, Busy, Unknown];
    refusals.iter().chain(&more).any(|why| refused_words(*why) == notice)
        || notice.ends_with("not done")
        || notice.contains("yours is not taken")
}

/// Whether this notice only tells of something that is said for as long as it lasts, with more to it.
pub(super) fn stands(app: &App, notice: &str) -> bool {
    let Some(remote) = app.remote.as_ref().filter(|_| !is_looking(app)) else { return false };
    let waits = |index| notice.starts_with(&format!("fan {index} is set, and waits"));
    let mut waiting = remote.state().into_iter().flat_map(|s| &s.fans).filter(|fan| fan.now == Now::TakenTooOften);
    let not_yet = notice == refused_words(Refusal::NotYet);
    if waiting.any(|fan| not_yet || waits(fan.index)) {
        return true;
    }
    let overruled = remote.state().and_then(|state| overruled_words(state.overruled?));
    overruled == Some(notice) || refused(app).is_some_and(|said| said.long.starts_with(notice))
}

/// A notice in fewer words.
pub(super) fn shorter(notice: &str) -> Vec<String> {
    if notice == refused_words(Refusal::OthersUnread) {
        // Its first part alone would hide the rest.
        return ["set · the other fans are the Mac's now", "set · others are the Mac's", "others: Mac"]
            .map(String::from)
            .into();
    }
    if notice == refused_words(Refusal::NotSaved) {
        return ["the daemon could not save that", "could not save that", "not saved"].map(String::from).into();
    }
    shortened(notice)
}

/// A notice in fewer words, longest first: up to the end of a part of it, else of a word, never within
/// a number.
fn shortened(notice: &str) -> Vec<String> {
    let parts = notice.rmatch_indices([':', '·']).map(|(at, _)| notice[..at].trim_end().to_owned());
    let ends = notice.rmatch_indices(' ').map(|(at, _)| notice[..at].trim_end_matches([' ', ',', ':', '·']));
    parts.chain(ends.map(|words| format!("{words}…"))).collect()
}
