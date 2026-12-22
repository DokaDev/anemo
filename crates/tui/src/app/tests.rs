use std::time::{Duration, Instant};

use anemo_core::control::{ControlError, ControlStatus, FanControl, Request};
use anemo_core::sample::Sampler;
use anemo_core::smc::fake::FakeSmc;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use super::*;
use crate::device::Message;
use crate::theme::Depth;

fn app(interval: Duration) -> App {
    App::new(Machine::default(), interval, Theme::new(Depth::TrueColor))
}

fn press(app: &mut App, code: KeyCode) {
    app.on_key(KeyEvent::new(code, KeyModifiers::NONE));
}

#[test]
fn the_history_covers_ten_minutes_at_any_interval() {
    assert_eq!(app(Duration::from_secs(1)).cap, 600);
    assert_eq!(app(Duration::from_millis(500)).cap, 1200);
    assert_eq!(app(Duration::from_secs(10)).cap, 60);
}

#[test]
fn snapshots_feed_one_history_per_group_and_per_fan() {
    let mut sampler = Sampler::discover(FakeSmc::m3_pro()).unwrap();
    let mut app = app(Duration::from_secs(1));
    let t0 = Instant::now();
    for i in 0..3 {
        app.on_snapshot(sampler.sample(t0 + Duration::from_secs(i)), 0);
    }
    let p = app.group_history(Group::CpuPerformance).unwrap();
    assert_eq!(p.len(), 3);
    assert!((p.last().unwrap() - 87.8).abs() < 0.01);
    assert_eq!(app.fan_history(1).unwrap().len(), 3);
    assert!(app.fan_history(2).is_none());
    assert!(app.snapshot().is_some());
}

#[test]
fn quit_keys_quit() {
    for code in [KeyCode::Char('q'), KeyCode::Esc] {
        let mut a = app(Duration::from_secs(1));
        press(&mut a, code);
        assert!(a.quit, "{code:?}");
    }
    let mut a = app(Duration::from_secs(1));
    a.on_key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL));
    assert!(a.quit);
}

#[test]
fn help_opens_closes_and_keeps_other_keys_away() {
    let mut a = app(Duration::from_secs(1));
    press(&mut a, KeyCode::Char('?'));
    assert!(a.help);
    press(&mut a, KeyCode::Char('w'));
    assert_eq!(a.window(), WINDOWS[1], "keys other than close and quit do nothing under help");
    press(&mut a, KeyCode::Esc);
    assert!(!a.help && !a.quit, "Esc closes help, it does not quit");
    press(&mut a, KeyCode::Char('?'));
    press(&mut a, KeyCode::Char('q'));
    assert!(a.quit);
}

#[test]
fn w_cycles_the_chart_window() {
    let mut a = app(Duration::from_secs(1));
    assert_eq!(a.window(), Duration::from_secs(300));
    press(&mut a, KeyCode::Char('w'));
    assert_eq!(a.window(), Duration::from_secs(600));
    press(&mut a, KeyCode::Char('w'));
    assert_eq!(a.window(), Duration::from_secs(60));
}

#[test]
fn tab_and_numbers_switch_pages() {
    let mut a = app(Duration::from_secs(1));
    assert_eq!(a.page, Page::Overview);
    press(&mut a, KeyCode::Tab);
    assert_eq!(a.page, Page::Sensors);
    press(&mut a, KeyCode::Tab);
    assert_eq!(a.page, Page::Curve);
    press(&mut a, KeyCode::Tab);
    assert_eq!(a.page, Page::Overview, "Tab wraps around");
    press(&mut a, KeyCode::BackTab);
    assert_eq!(a.page, Page::Curve, "Shift-Tab wraps the other way");
    press(&mut a, KeyCode::Char('1'));
    assert_eq!(a.page, Page::Overview);
    press(&mut a, KeyCode::Char('2'));
    assert_eq!(a.page, Page::Sensors);
    press(&mut a, KeyCode::Char('3'));
    assert_eq!(a.page, Page::Curve);
}

#[test]
fn scroll_keys_belong_to_the_sensors_page() {
    let mut a = app(Duration::from_secs(1));
    a.set_scroll_max(12);
    press(&mut a, KeyCode::Char('j'));
    press(&mut a, KeyCode::Char('G'));
    assert_eq!(a.scroll, 0, "the overview has nothing to scroll");
}

#[test]
fn scrolling_stays_within_what_the_list_drew() {
    let mut a = app(Duration::from_secs(1));
    press(&mut a, KeyCode::Char('2'));
    press(&mut a, KeyCode::Char('j'));
    assert_eq!(a.scroll, 0, "nothing to scroll before a frame");
    a.set_scroll_max(12);
    press(&mut a, KeyCode::Char('j'));
    assert_eq!(a.scroll, 1);
    press(&mut a, KeyCode::PageDown);
    assert_eq!(a.scroll, 11);
    a.on_key(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::CONTROL));
    assert_eq!(a.scroll, 12);
    press(&mut a, KeyCode::Char('g'));
    assert_eq!(a.scroll, 0);
    press(&mut a, KeyCode::Char('k'));
    assert_eq!(a.scroll, 0);
    press(&mut a, KeyCode::Char('G'));
    assert_eq!(a.scroll, 12);
    a.set_scroll_max(4);
    press(&mut a, KeyCode::Char('k'));
    assert_eq!(a.scroll, 3, "a shorter list: up moves from where the list shows, its end");
}

#[test]
fn missed_samples_stay_as_gaps() {
    let mut sampler = Sampler::discover(FakeSmc::m3_pro()).unwrap();
    let mut app = app(Duration::from_secs(1));
    let t0 = Instant::now();
    app.on_snapshot(sampler.sample(t0), 0);
    app.on_snapshot(sampler.sample(t0 + Duration::from_secs(4)), 3);
    let fan = app.fan_history(0).unwrap();
    assert_eq!(fan.len(), 5);
    assert_eq!(fan.tail(5).filter(Option::is_none).count(), 3);
    let p = app.group_history(Group::CpuPerformance).unwrap();
    assert_eq!(p.tail(5).map(|v| v.is_some()).collect::<Vec<_>>(), [true, false, false, false, true]);
}

#[test]
fn a_long_absence_fills_the_history_with_gaps_and_no_more() {
    let mut sampler = Sampler::discover(FakeSmc::m3_pro()).unwrap();
    let mut app = app(Duration::from_secs(10));
    app.on_snapshot(sampler.sample(Instant::now()), 1_000_000);
    let fan = app.fan_history(0).unwrap();
    assert_eq!(fan.len(), 60);
    assert_eq!(fan.last(), Some(1349.1f32 as f64));
}

#[test]
fn other_has_no_chart_history() {
    let mut sampler = Sampler::discover(FakeSmc::m3_pro()).unwrap();
    let mut app = app(Duration::from_secs(1));
    app.on_snapshot(sampler.sample(Instant::now()), 0);
    assert!(app.group_history(Group::Other).is_none());
    assert!(app.group_history(Group::Battery).is_some());
}

/// An app with one reading of the fake M3 Pro, with control when `root`.
fn app_with_fans(root: bool) -> App {
    let mut sampler = Sampler::discover(FakeSmc::m3_pro()).unwrap();
    let mut app = app(Duration::from_secs(1));
    app.on_snapshot(sampler.sample(Instant::now()), 0);
    if root {
        let status = ControlStatus {
            fans: vec![(0, FanControl::System), (1, FanControl::System)],
            guard: None,
            unlock_not_back: false,
            ..ControlStatus::default()
        };
        app.set_control(Ok(status), false);
    }
    app
}

fn key(app: &mut App, code: KeyCode) -> Option<Request> {
    app.on_key(KeyEvent::new(code, KeyModifiers::NONE))
}

#[test]
fn fan_keys_ask_the_device_thread_to_step_or_hold() {
    let mut a = app_with_fans(true);
    assert_eq!(key(&mut a, KeyCode::Char('+')), Some(Request::Step { fan: 0, by: 100.0 }));
    assert_eq!(key(&mut a, KeyCode::Char('=')), Some(Request::Step { fan: 0, by: 100.0 }));
    assert_eq!(key(&mut a, KeyCode::Char('-')), Some(Request::Step { fan: 0, by: -100.0 }));
    assert_eq!(key(&mut a, KeyCode::PageUp), Some(Request::Step { fan: 0, by: 500.0 }));
    assert_eq!(key(&mut a, KeyCode::PageDown), Some(Request::Step { fan: 0, by: -500.0 }));
    assert_eq!(key(&mut a, KeyCode::Char('x')), Some(Request::Hold { fan: 0, rpm: 5349.0 }));
    assert_eq!(key(&mut a, KeyCode::Char('a')), Some(Request::Release { fan: 0 }));
    assert_eq!(key(&mut a, KeyCode::Char('A')), Some(Request::ReleaseAll));
    assert_eq!(key(&mut a, KeyCode::Char('z')), None);
}

#[test]
fn j_and_k_pick_the_fan() {
    let mut a = app_with_fans(true);
    key(&mut a, KeyCode::Char('j'));
    assert_eq!(a.selected, 1);
    assert_eq!(key(&mut a, KeyCode::Char('+')), Some(Request::Step { fan: 1, by: 100.0 }));
    key(&mut a, KeyCode::Down);
    assert_eq!(a.selected, 1, "no fan after the last");
    key(&mut a, KeyCode::Char('k'));
    key(&mut a, KeyCode::Up);
    assert_eq!(a.selected, 0);
}

#[test]
fn without_root_fan_keys_only_say_so() {
    let mut a = app_with_fans(false);
    assert_eq!(key(&mut a, KeyCode::Char('+')), None);
    assert_eq!(a.notice.as_deref(), Some(ReadOnly::View.words()));
    key(&mut a, KeyCode::Char('w'));
    assert_eq!(a.notice, None, "the next key clears it");
    assert_eq!(key(&mut a, KeyCode::Char('j')), None);
    assert_eq!(a.notice, None, "picking a fan needs no root");
}

#[test]
fn fan_keys_do_nothing_on_the_sensors_page() {
    let mut a = app_with_fans(true);
    key(&mut a, KeyCode::Char('2'));
    assert_eq!(key(&mut a, KeyCode::Char('+')), None);
    assert_eq!(key(&mut a, KeyCode::Char('A')), None);
}

#[test]
fn a_sample_without_control_keeps_the_last_state() {
    let mut a = app_with_fans(true);
    let mut sampler = Sampler::discover(FakeSmc::m3_pro()).unwrap();
    a.on_message(Message::Sample { snapshot: sampler.sample(Instant::now()), missed: 0, control: None });
    assert!(a.control().is_some());
}

fn status(fans: Vec<(u8, FanControl)>) -> ControlStatus {
    ControlStatus { fans, guard: None, unlock_not_back: false, ..ControlStatus::default() }
}

#[test]
fn a_fan_that_fails_to_be_held_leaves_a_notice_once() {
    let mut a = app_with_fans(true);
    a.on_message(Message::Control(status(vec![(0, FanControl::Failed(ControlError::Busy))])));
    assert_eq!(a.notice.as_deref(), Some("fan 0 not held: another program holds it"));
    a.notice = None;
    a.on_message(Message::Control(status(vec![(0, FanControl::Failed(ControlError::Busy))])));
    assert_eq!(a.notice, None, "no news, no notice");
}

#[test]
fn holding_a_fan_at_its_minimum_says_what_that_means() {
    let mut a = app_with_fans(true);
    a.on_message(Message::Control(status(vec![(0, FanControl::Held { target: 1350.0 })])));
    assert!(a.notice.as_deref().is_some_and(|n| n.starts_with("fan 0 held at its minimum, 1,350 rpm")));
    a.notice = None;
    a.on_message(Message::Control(status(vec![(0, FanControl::Held { target: 2000.0 })])));
    assert_eq!(a.notice, None);
}

#[test]
fn a_fan_another_program_holds_is_named_and_a_does_not_pretend() {
    let smc = FakeSmc::m3_pro();
    smc.set_u8("F0Md", 1);
    let mut sampler = Sampler::discover(smc).unwrap();
    let mut a = app(Duration::from_secs(1));
    a.on_snapshot(sampler.sample(Instant::now()), 0);
    a.set_control(Ok(status(vec![(0, FanControl::System), (1, FanControl::System)])), false);
    assert_eq!(a.held_elsewhere(), Some(0));
    assert_eq!(key(&mut a, KeyCode::Char('a')), None);
    assert!(a.notice.as_deref().is_some_and(|n| n.contains("fan 0 held elsewhere")));
    assert_eq!(key(&mut a, KeyCode::Char('A')), Some(Request::ReleaseAll), "anemo's own fans still go back");
    // Once anemo holds it, it is anemo's.
    a.on_message(Message::Control(status(vec![(0, FanControl::Held { target: 2000.0 })])));
    assert_eq!(a.held_elsewhere(), None);
}

#[test]
fn the_fans_read_after_a_request_replace_the_snapshots() {
    let mut a = app_with_fans(true);
    let mut fans = a.snapshot().unwrap().fans.clone();
    fans[0].target = Some(2000.0);
    a.on_message(Message::Fans(fans));
    assert_eq!(a.snapshot().unwrap().fans[0].target, Some(2000.0));
    assert_eq!(a.fan_history(0).unwrap().len(), 1, "not a sample: the history does not grow");
}

#[test]
fn owning_a_fan_is_known() {
    let mut a = app_with_fans(true);
    assert!(!a.owns_any());
    a.on_message(Message::Control(status(vec![(1, FanControl::NotBack)])));
    assert!(a.owns_any());
}

#[test]
fn a_on_any_fan_held_elsewhere_says_so() {
    let smc = FakeSmc::m3_pro();
    smc.set_u8("F0Md", 1);
    smc.set_u8("F1Md", 1);
    let mut sampler = Sampler::discover(smc).unwrap();
    let mut a = app(Duration::from_secs(1));
    a.on_snapshot(sampler.sample(Instant::now()), 0);
    a.set_control(Ok(status(vec![(0, FanControl::System), (1, FanControl::System)])), false);
    key(&mut a, KeyCode::Char('j'));
    assert_eq!(key(&mut a, KeyCode::Char('a')), None);
    assert!(a.notice.as_deref().is_some_and(|n| n.starts_with("fan 1 held elsewhere")));
}

fn on_curve_page(root: bool) -> App {
    let mut a = app_with_fans(root);
    key(&mut a, KeyCode::Char('c'));
    assert_eq!(a.page, Page::Curve, "c on the overview opens the curve");
    a
}

#[test]
fn curve_keys_pick_and_move_points() {
    use anemo_core::curve::{Point, Preset};
    let mut a = on_curve_page(true);
    assert_eq!(a.curves.fan(0).curve, Preset::Balanced.curve());
    key(&mut a, KeyCode::Char('l'));
    assert_eq!(a.point, 1);
    let edited = key(&mut a, KeyCode::Char('L'));
    let curve = a.curves.fan(0).curve;
    assert_eq!(edited, Some(Request::Curve { fan: 0, curve }), "not following: only what to go by along with another");
    key(&mut a, KeyCode::Char('k'));
    key(&mut a, KeyCode::Char('J'));
    assert_eq!(a.curves.fan(0).curve.points()[1], Point::new(81.0, 0.24));
    for _ in 0..10 {
        key(&mut a, KeyCode::Char('l'));
    }
    assert_eq!(a.point, 3, "not past the last point");
    key(&mut a, KeyCode::Char('n'));
    assert_eq!(a.curves.fan(0).curve.points().len(), 5);
    key(&mut a, KeyCode::Char('d'));
    key(&mut a, KeyCode::Char('d'));
    key(&mut a, KeyCode::Char('d'));
    assert_eq!(a.curves.fan(0).curve.points().len(), 2);
    key(&mut a, KeyCode::Char('d'));
    assert!(a.notice.as_deref().is_some_and(|n| n.contains("at least 2 points")));
}

#[test]
fn p_cycles_the_presets() {
    use anemo_core::curve::Preset;
    let mut a = on_curve_page(true);
    key(&mut a, KeyCode::Char('p'));
    assert_eq!(a.curves.fan(0).curve, Preset::Cool.curve(), "after Balanced");
    key(&mut a, KeyCode::Char('p'));
    assert_eq!(a.curves.fan(0).curve, Preset::Quiet.curve());
    key(&mut a, KeyCode::Char('L'));
    key(&mut a, KeyCode::Char('p'));
    assert_eq!(a.curves.fan(0).curve, Preset::Quiet.curve(), "a custom curve starts the presets over");
}

#[test]
fn enter_follows_the_curve_and_a_stops() {
    use anemo_core::curve::Preset;
    let mut a = on_curve_page(true);
    assert_eq!(key(&mut a, KeyCode::Enter), Some(Request::Follow { fan: 0, curve: Preset::Balanced.curve() }));
    assert!(a.curves.fan(0).follow);
    assert_eq!(key(&mut a, KeyCode::Char('a')), Some(Request::Release { fan: 0 }));
    assert!(!a.curves.fan(0).follow);
}

/// Fan 0 held at 2,000 rpm on a Mac that runs none therefore, and fan 1 so.
fn with_the_first_held(a: &mut App, fan1: FanControl) {
    let along = if fan1.owned() { vec![(1, 0)] } else { Vec::new() };
    let fans = vec![(0, FanControl::Held { target: 2000.0 }), (1, fan1)];
    a.on_message(Message::Control(ControlStatus { fans, along, unlocked: true, ..ControlStatus::default() }));
}

const ALONG: FanControl = FanControl::Following { target: 1500.0 };

#[test]
fn a_fan_that_goes_along_is_explained_and_nothing_of_it_is_saved() {
    let mut a = app_with_fans(true);
    a.on_message(Message::Control(status(vec![(0, FanControl::System), (1, FanControl::System)])));
    with_the_first_held(&mut a, FanControl::Taking { target: 1500.0 });
    let why = "to hold fan 0 the Mac must now let go of all fans: fan 1 follows its curve";
    assert_eq!(a.notice.as_deref(), Some(why));
    assert!(why.len() < 80, "whole on 80 columns");
    a.notice = None;
    with_the_first_held(&mut a, ALONG);
    assert_eq!(a.notice, None, "said once");
    assert!(a.curves.fans.is_empty());
    // Mac is where it is already, as far as it can be.
    key(&mut a, KeyCode::Char('j'));
    for page in ['1', '3'] {
        key(&mut a, KeyCode::Char(page));
        assert_eq!(key(&mut a, KeyCode::Char('a')), Some(Request::Release { fan: 1 }));
        let why = "fan 1 goes with fan 0: the Mac runs none until fan 0 is given back too";
        assert_eq!(a.notice.as_deref(), Some(why), "on page {page}");
        assert!(why.len() < 80, "whole on 80 columns");
    }
}

#[test]
fn with_both_curves_followed_as_it_starts_neither_is_said_to_go_along() {
    let mut a = app_with_fans(true);
    for fan in [0, 1] {
        a.curves.fan_mut(fan).follow = true;
    }
    a.on_message(Message::Control(status(vec![(0, FanControl::System), (1, FanControl::System)])));
    // One request after the other: between them fan 1 is only along.
    with_the_first_held(&mut a, FanControl::Taking { target: 1500.0 });
    assert_eq!(a.notice, None);
}

#[test]
fn a_fan_that_goes_along_is_asked_for_like_one_of_the_macs() {
    let mut a = app_with_fans(true);
    with_the_first_held(&mut a, ALONG);
    key(&mut a, KeyCode::Char('j'));
    assert_eq!(key(&mut a, KeyCode::Char(' ')), Some(Request::Step { fan: 1, by: 0.0 }), "Fixed comes after Mac");
    let fan1 = Slides::Fan { position: 1, index: 1 };
    let follow = a.choose(fan1, Mode::Curve);
    assert!(matches!(follow, Some(Request::Follow { fan: 1, .. })), "{follow:?}");
    assert!(a.curves.fan(1).follow, "that is saved");
    assert_eq!(a.choose(fan1, Mode::Mac), Some(Request::Release { fan: 1 }));
    assert!(!a.curves.fan(1).follow);
}

#[test]
fn an_edit_to_the_curve_of_a_fan_that_goes_along_does_not_ask_for_the_fan() {
    let mut a = on_curve_page(true);
    with_the_first_held(&mut a, ALONG);
    key(&mut a, KeyCode::Char(']'));
    let edited = key(&mut a, KeyCode::Char('k'));
    let curve = a.curves.fan(1).curve;
    assert_eq!(edited, Some(Request::Curve { fan: 1, curve }));
    assert!(!a.curves.fan(1).follow);
}

#[test]
fn a_fan_nobody_runs_says_why_the_mac_does_not() {
    let mut a = app_with_fans(true);
    with_the_first_held(&mut a, FanControl::System);
    key(&mut a, KeyCode::Char('j'));
    assert_eq!(key(&mut a, KeyCode::Char('a')), Some(Request::Release { fan: 1 }));
    let why = "fan 1 stays at its minimum: the Mac runs no fan while fan 0 is held";
    assert_eq!(a.notice.as_deref(), Some(why));
    assert_eq!(key(&mut a, KeyCode::Char(' ')), Some(Request::Step { fan: 1, by: 0.0 }));
    // With none held here, all that is known is that it is set.
    let fans = vec![(0, FanControl::System), (1, FanControl::System)];
    a.on_message(Message::Control(ControlStatus { fans, unlocked: true, ..ControlStatus::default() }));
    key(&mut a, KeyCode::Char('a'));
    let why = "fan 1 stays at its minimum: the Mac runs no fan while Ftst is set";
    assert_eq!(a.notice.as_deref(), Some(why));
    // The Mac's own needs no word.
    a.on_message(Message::Control(status(vec![(0, FanControl::System), (1, FanControl::System)])));
    key(&mut a, KeyCode::Char('a'));
    assert_eq!(a.notice, None);
}

#[test]
fn an_edit_to_a_followed_curve_goes_to_the_device_at_once() {
    let mut a = on_curve_page(true);
    a.on_message(Message::Control(status(vec![(0, FanControl::Following { target: 3000.0 })])));
    let request = key(&mut a, KeyCode::Char('k'));
    let Some(Request::Follow { fan: 0, curve }) = request else { panic!("{request:?}") };
    assert_eq!(curve.points()[0].fraction, 0.05);
}

#[test]
fn without_root_the_curve_is_edited_and_kept_but_not_followed() {
    let mut a = on_curve_page(false);
    assert_eq!(key(&mut a, KeyCode::Enter), None);
    assert_eq!(a.notice.as_deref(), Some(ReadOnly::View.words()));
    assert!(!a.curves.fan(0).follow);
    key(&mut a, KeyCode::Char('k'));
    let edited = a.curves.fan(0).curve;
    assert_ne!(edited, anemo_core::curve::Preset::Balanced.curve(), "kept for when it controls the fans");
}

#[test]
fn brackets_pick_the_other_fan_on_the_curve_page() {
    let mut a = on_curve_page(true);
    key(&mut a, KeyCode::Char('l'));
    key(&mut a, KeyCode::Char(']'));
    assert_eq!((a.selected, a.point), (1, 0));
    key(&mut a, KeyCode::Char(']'));
    assert_eq!(a.selected, 1);
    key(&mut a, KeyCode::Char('['));
    assert_eq!(a.selected, 0);
}

#[test]
fn what_the_curve_asks_for_now_is_worked_out() {
    let a = on_curve_page(true);
    // The hottest is Tp0c at 87.8 °C; Balanced there is 0.2 + 0.35 * 7.8 / 12.
    let (c, f, rpm) = a.curve_now().unwrap();
    assert!((c - 87.8).abs() < 0.01);
    assert!((f - (0.2 + 0.35 * 7.8 / 12.0)).abs() < 0.001);
    assert_eq!(rpm, (1350.0 + f * 3999.0).round());
}

#[test]
fn the_point_follows_the_fan_picked_on_the_overview() {
    let mut a = app_with_fans(true);
    key(&mut a, KeyCode::Char('c'));
    for _ in 0..3 {
        key(&mut a, KeyCode::Char('l'));
    }
    key(&mut a, KeyCode::Char('n'));
    assert_eq!(a.curves.fan(0).curve.points().len(), 5);
    key(&mut a, KeyCode::Char('1'));
    key(&mut a, KeyCode::Char('j'));
    key(&mut a, KeyCode::Char('c'));
    // Fan 1 has four points; the point index was 4.
    key(&mut a, KeyCode::Char('k'));
    assert_eq!(a.point, 3);
    assert_eq!(a.curves.fan(1).curve.points()[3].fraction, 1.0, "the last point, already at the top");
}

#[test]
fn an_edit_that_changes_nothing_is_not_saved_or_sent() {
    let mut a = on_curve_page(true);
    a.on_message(Message::Control(status(vec![(0, FanControl::Following { target: 2000.0 })])));
    // The first point is already at 0%.
    let before = a.curves.clone();
    assert_eq!(key(&mut a, KeyCode::Char('j')), None);
    assert_eq!(a.curves.fan(0), before.fan(0));
}

#[test]
fn an_edit_while_the_fan_is_being_taken_to_its_curve_goes_to_the_device() {
    let mut a = on_curve_page(true);
    key(&mut a, KeyCode::Enter);
    a.on_message(Message::Control(status(vec![(0, FanControl::Taking { target: 2000.0 })])));
    assert!(matches!(key(&mut a, KeyCode::Char('k')), Some(Request::Follow { fan: 0, .. })));
}

#[test]
fn setting_a_fan_by_hand_ends_following_it_as_anemo_starts() {
    let mut a = on_curve_page(true);
    key(&mut a, KeyCode::Enter);
    key(&mut a, KeyCode::Char('1'));
    assert_eq!(key(&mut a, KeyCode::Char('x')), Some(Request::Hold { fan: 0, rpm: 5349.0 }));
    assert!(!a.curves.fan(0).follow);
    a.curves.fan_mut(1).follow = true;
    key(&mut a, KeyCode::Char('A'));
    assert!(!a.curves.fan(1).follow);
}

#[test]
fn a_reason_to_only_read_can_change_and_end() {
    let mut a = app(Duration::from_secs(1));
    a.set_control(Err(ReadOnly::OtherAnemo), false);
    a.notice = Some("another anemo controls the fans".into());
    a.on_message(Message::ReadOnly(ReadOnly::OtherAnemo));
    assert!(a.notice.is_some(), "nothing changed");
    a.on_message(Message::NoLease("the folder is a link".into()));
    assert_eq!(a.no_lease.as_deref(), Some("the folder is a link"), "said as anemo ends");
    assert_eq!((a.read_only(), a.notice.as_deref()), (Some(ReadOnly::NoLease), None));
    a.on_message(Message::Control(status(vec![(0, FanControl::System)])));
    assert_eq!((a.read_only(), &a.no_lease), (None, &None));
    assert!(a.notice.as_deref().is_some_and(|n| n.contains("this one controls the fans now")));
}
