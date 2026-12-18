use std::time::{Duration, Instant};

use anemo_core::sample::Sampler;
use anemo_core::smc::fake::FakeSmc;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use super::*;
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
    assert_eq!(a.page, Page::Overview, "Tab wraps around");
    press(&mut a, KeyCode::BackTab);
    assert_eq!(a.page, Page::Sensors, "Shift-Tab wraps the other way");
    press(&mut a, KeyCode::Char('1'));
    assert_eq!(a.page, Page::Overview);
    press(&mut a, KeyCode::Char('2'));
    assert_eq!(a.page, Page::Sensors);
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
