use anemo_core::curve::Preset;

use super::*;
use crate::settings::Rpm;

const POINTS: &str = "[[50.0,0.0],[60.0,1.0]]";

fn fixed(rpm: f64) -> Setting {
    Setting::Fixed(Rpm::new(rpm).unwrap())
}

fn read(line: &str) -> Result<FromWindow, Refusal> {
    FromWindow::from_line(line.as_bytes())
}

fn hear(line: &str) -> Option<FromDaemon> {
    FromDaemon::from_line(line.as_bytes())
}

/// The curve whose numbers take the most room, and leave no room for a rounding error: the
/// temperatures are as close as they may be.
fn longest() -> Curve {
    let points: Vec<[f64; 2]> =
        (0..8).map(|i| [100.00000000000001 + f64::from(i), f64::MIN_POSITIVE * (1.0 + f64::EPSILON)]).collect();
    let curve = from_pairs(&points).unwrap();
    assert!(serde_json::to_string(&to_pairs(&curve)).unwrap().len() > 8 * 42);
    curve
}

fn fan(index: u8, setting: Option<Setting>) -> Fan {
    Fan { index, setting, curve: Preset::Cool.curve(), since: Some(7), now: Now::Held, along: None, again: None }
}

fn state(fans: Vec<Fan>) -> State {
    State { revision: 12, fans, overruled: None, until: None }
}

#[test]
fn what_a_window_sends_reads_back_the_same() {
    let edit = Edit { curve: longest(), seen: u64::MAX };
    let its = |follow| FanCurve { curve: longest(), follow };
    for message in [
        FromWindow::Hello(Hello::own()),
        FromWindow::Request(Request::Set { fan: 0, setting: Setting::Mac, edit: None }),
        FromWindow::Request(Request::Set { fan: 9, setting: fixed(1350.0), edit: None }),
        FromWindow::Request(Request::Set { fan: 1, setting: Setting::Custom, edit: Some(edit) }),
        FromWindow::Request(Request::AllMac),
        FromWindow::Request(Request::Import(Curves::default())),
        FromWindow::Request(Request::Import(Curves { fans: [(0, its(true)), (3, its(false))].into() })),
    ] {
        let line = message.to_line().unwrap();
        assert!(!line.contains('\n'), "{line}");
        assert_eq!(read(&line), Ok(message), "{line}");
    }
}

#[test]
fn what_the_daemon_sends_reads_back_the_same() {
    let whole = State {
        fans: vec![
            Fan { along: Some(1), since: None, now: Now::Taking, ..fan(0, Some(Setting::Mac)) },
            Fan { curve: longest(), ..fan(1, Some(fixed(1350.0))) },
            Fan { now: Now::Refused, again: Some(1_800_000_000), ..fan(2, Some(Setting::Custom)) },
        ],
        overruled: Some(Overruled::NoSmc),
        until: Some(1_800_000_000),
        ..state(vec![])
    };
    for message in [
        FromDaemon::Hello(Hello::own()),
        FromDaemon::State(state(vec![])),
        FromDaemon::State(whole),
        FromDaemon::Answer(Ok(3)),
        FromDaemon::Answer(Err(Refusal::NotSaved)),
    ] {
        let line = message.to_line().unwrap();
        assert!(!line.contains('\n'), "{line}");
        assert_eq!(hear(&line), Some(message), "{line}");
    }
}

#[test]
fn the_most_there_can_be_to_say_fits_in_a_line() {
    let its = FanCurve { curve: longest(), follow: false };
    let curves =
        |fans: u8| FromWindow::Request(Request::Import(Curves { fans: (0..fans).map(|i| (i, its.clone())).collect() }));
    let line = curves(MAX_FANS).to_line().expect("the curves of every fan");
    assert_eq!(read(&line), Ok(curves(MAX_FANS)));
    assert_eq!(curves(100).to_line(), None);

    let most = |index| Fan {
        curve: longest(),
        since: Some(u64::MAX),
        now: Now::NoTemperature,
        along: Some(9),
        again: Some(u64::MAX),
        ..fan(index, Some(fixed(20_000.0)))
    };
    let whole = State {
        revision: u64::MAX,
        overruled: Some(Overruled::TakenTooOften),
        until: Some(u64::MAX),
        ..state((0..MAX_FANS).map(most).collect())
    };
    let line = FromDaemon::State(whole.clone()).to_line().expect("the state of every fan");
    assert_eq!(hear(&line), Some(FromDaemon::State(whole)));
}

#[test]
fn the_form_of_the_lines_is_fixed() {
    let hello = Hello { protocol: 1, version: "0.5.0".into() };
    let said = r#"{"hello":{"protocol":1,"version":"0.5.0"}}"#;
    assert_eq!(FromWindow::Hello(hello.clone()).to_line().unwrap(), said);
    assert_eq!(FromDaemon::Hello(hello).to_line().unwrap(), said);
    let set = FromWindow::Request(Request::Set { fan: 0, setting: fixed(1350.0), edit: None });
    assert_eq!(set.to_line().unwrap(), r#"{"set":{"fan":0,"mode":"fixed","rpm":1350}}"#);
    assert_eq!(FromWindow::Request(Request::AllMac).to_line().unwrap(), r#""all_mac""#);
    assert_eq!(FromDaemon::Answer(Ok(3)).to_line().unwrap(), r#"{"done":3}"#);
    assert_eq!(FromDaemon::Answer(Err(Refusal::NoSuchFan)).to_line().unwrap(), r#"{"refused":"no_such_fan"}"#);
}

#[test]
fn a_broken_line_of_a_window_is_refused() {
    let deep = "[".repeat(MAX_FROM_WINDOW);
    let nested = format!(r#"{{"set":{{"fan":0,"mode":"mac","x":{}}}}}"#, "[".repeat(3000));
    let set = |rest: &str| format!(r#"{{"set":{{"fan":0,{rest}}}}}"#);
    let import = |points: &str| format!(r#"{{"import":[{{"fan":0,"follow":true,"points":{points}}}]}}"#);
    let twice = format!(r#"{{"fan":0,"follow":true,"points":{POINTS}}}"#);
    for line in [
        "",
        " ",
        "null",
        "aside 1",
        "{}",
        "{\"set\"",
        r#""all_mac" "all_mac""#,
        r#"{"later":{}}"#,
        r#""later""#,
        &deep,
        &nested,
        r#"{"set":{"fan":-1,"mode":"mac"}}"#,
        r#"{"set":{"fan":256,"mode":"mac"}}"#,
        r#"{"set":{"fan":0.5,"mode":"mac"}}"#,
        r#"{"set":{"mode":"mac"}}"#,
        r#"{"set":{"fan":0,"fan":1,"mode":"mac"}}"#,
        &set(r#""mode":7"#),
        &set(r#""mode":"fixed""#),
        &set(r#""mode":"fixed","rpm":NaN"#),
        &set(r#""mode":"fixed","rpm":null"#),
        &set(r#""mode":"fixed","rpm":-1"#),
        &set(r#""mode":"fixed","rpm":1e999"#),
        &set(r#""mode":"fixed","rpm":1350.5"#),
        &set(r#""mode":"fixed","rpm":20001"#),
        &set(r#""mode":"fixed","rpm":99999999999999999999"#),
        &set(r#""mode":"mac","rpm":1350"#),
        &set(&format!(r#""mode":"custom","points":{POINTS}"#)),
        &set(r#""mode":"custom","seen":1"#),
        &set(r#""mode":"custom","seen":1,"points":[]"#),
        &set(&format!(r#""mode":"custom","seen":-1,"points":{POINTS}"#)),
        &import("[[50.0,0.0]]"),
        &import("[[50.0,0.0],[60.0,NaN]]"),
        &import("[[50.0,0.0],[60.0,null]]"),
        &import("[[50.0,0.0],[60.0,1e999]]"),
        &import("[[50.0,-0.1],[60.0,1.0]]"),
        &import("[[50.0,0.5],[60.0,0.4]]"),
        &import("[[50.0,0.5,1.0],[60.0,0.6]]"),
        &import(&format!("[{}[60.0,1.0]]", "[50.0,0.0],".repeat(200))),
        &format!(r#"{{"import":[{twice},{twice}]}}"#),
        r#"{"hello":{"protocol":-1,"version":"0.5.0"}}"#,
        r#"{"hello":{"protocol":1,"version":""}}"#,
        r#"{"hello":{"protocol":1,"version":"\u001b[2J"}}"#,
        r#"{"hello":{"protocol":1,"version":"0.5.0\n"}}"#,
        &format!(r#"{{"hello":{{"protocol":1,"version":"{}"}}}}"#, "1".repeat(33)),
    ] {
        assert_eq!(read(line), Err(Refusal::NotUnderstood), "{line}");
    }
    for bytes in [&b"\xff\xfe"[..], b"\0", b"{\"set\":{\"fan\":0,\"mode\":\"\xff\"}}"] {
        assert_eq!(FromWindow::from_line(bytes), Err(Refusal::NotUnderstood));
    }
}

#[test]
fn a_line_is_no_longer_than_it_may_be() {
    let padded = |len: usize| format!("{:len$}", r#""all_mac""#);
    assert_eq!(read(&padded(MAX_FROM_WINDOW)), Ok(FromWindow::Request(Request::AllMac)));
    assert_eq!(read(&padded(MAX_FROM_WINDOW + 1)), Err(Refusal::NotUnderstood));
    let padded = |len: usize| format!("{:len$}", r#"{"done":3}"#);
    assert_eq!(hear(&padded(MAX_FROM_DAEMON)), Some(FromDaemon::Answer(Ok(3))));
    assert_eq!(hear(&padded(MAX_FROM_DAEMON + 1)), None);
}

#[test]
fn every_line_cut_short_is_refused() {
    let edit = Edit { curve: longest(), seen: 3 };
    let line = FromWindow::Request(Request::Set { fan: 1, setting: Setting::Custom, edit: Some(edit) });
    let line = line.to_line().unwrap();
    for end in 0..line.len() {
        assert_eq!(read(&line[..end]), Err(Refusal::NotUnderstood), "{}", &line[..end]);
    }
    let line = FromDaemon::State(state(vec![fan(0, Some(fixed(1350.0)))])).to_line().unwrap();
    for end in 0..line.len() {
        assert_eq!(hear(&line[..end]), None, "{}", &line[..end]);
    }
}

#[test]
fn a_request_for_an_unknown_mode_or_fan_says_so() {
    assert_eq!(read(r#"{"set":{"fan":0,"mode":"auto","profile":"quiet"}}"#), Err(Refusal::UnknownMode));
    assert_eq!(read(r#"{"set":{"fan":10,"mode":"mac"}}"#), Err(Refusal::NoSuchFan));
    let import = format!(r#"{{"import":[{{"fan":10,"follow":true,"points":{POINTS}}}]}}"#);
    assert_eq!(read(&import), Err(Refusal::NoSuchFan));
}

#[test]
fn unknown_fields_are_ignored() {
    let mac = FromWindow::Request(Request::Set { fan: 0, setting: Setting::Mac, edit: None });
    assert_eq!(read(r#"{"set":{"fan":0,"mode":"mac","later":{"a":[1]}}}"#), Ok(mac));
    let hello = Hello { protocol: 2, version: "0.9.0".into() };
    let line = r#"{"hello":{"protocol":2,"version":"0.9.0","later":true}}"#;
    assert_eq!(read(line), Ok(FromWindow::Hello(hello.clone())));
    assert_eq!(hear(line), Some(FromDaemon::Hello(hello)));
}

#[test]
fn a_window_takes_what_it_does_not_know_for_just_that() {
    let line = format!(
        r#"{{"state":{{"revision":4,"overruled":"later","fans":[
            {{"fan":0,"mode":"auto","profile":"quiet","points":{POINTS},"now":"later"}},
            {{"fan":1,"mode":"fixed","rpm":1350,"points":{POINTS},"now":"held"}}]}}}}"#
    );
    let Some(FromDaemon::State(state)) = hear(&line) else { panic!("not understood") };
    assert_eq!((state.fans[0].setting, state.fans[0].now), (None, Now::Unknown));
    assert_eq!(
        (state.fans[1].setting, state.fans[1].now),
        (Some(fixed(1350.0)), Now::Held),
        "the others are as they are"
    );
    assert_eq!(state.overruled, Some(Overruled::Unknown));
    assert_eq!(hear(r#"{"refused":"later"}"#), Some(FromDaemon::Answer(Err(Refusal::Unknown))));
    assert_eq!(hear(r#"{"later":{"a":1}}"#), Some(FromDaemon::Unknown));
}

#[test]
fn a_broken_line_of_the_daemon_is_not_understood() {
    let fan =
        |rest: &str| format!(r#"{{"state":{{"revision":1,"fans":[{{"now":"held","points":{POINTS},{rest}}}]}}}}"#);
    let one = format!(r#"{{"fan":0,"mode":"mac","now":"mac","points":{POINTS}}}"#);
    for line in [
        "",
        "7",
        r#"{"done":-1}"#,
        r#"{"done":1,"refused":"busy"}"#,
        r#"{"hello":{"protocol":1,"version":"\u001b[2J"}}"#,
        &fan(r#""fan":10,"mode":"mac""#),
        &fan(r#""fan":0,"mode":"fixed""#),
        &fan(r#""fan":0,"mode":"fixed","rpm":20001"#),
        &format!(r#"{{"state":{{"revision":1,"fans":[{one},{one}]}}}}"#),
        r#"{"state":{"revision":1,"fans":[{"fan":0,"mode":"mac","now":"mac","points":[]}]}}"#,
    ] {
        assert_eq!(hear(line), None, "{line}");
    }
}
