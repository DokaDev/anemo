use std::time::{Duration, Instant};

use anemo_core::sample::{STALE_AFTER, Sampler};
use anemo_core::smc::fake::FakeSmc;
use anemo_core::system::Machine;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer;

use super::render;
use crate::app::{App, Page};
use crate::theme::{Depth, Theme};

fn machine() -> Machine {
    Machine { model: Some("Mac15,7".into()), chip: Some("Apple M3 Pro".into()) }
}

/// An app fed one snapshot from `smc` at each of `times` (after a common start).
fn app_from(smc: FakeSmc, times: &[Duration]) -> App {
    let mut sampler = Sampler::discover(smc).unwrap();
    let mut app = App::new(machine(), Duration::from_secs(1), Theme::new(Depth::TrueColor));
    let t0 = Instant::now();
    for t in times {
        app.on_snapshot(sampler.sample(t0 + *t), 0);
    }
    app
}

fn app() -> App {
    app_from(FakeSmc::m3_pro(), &(0..5).map(Duration::from_secs).collect::<Vec<_>>())
}

fn press(app: &mut App, code: KeyCode) {
    app.on_key(KeyEvent::new(code, KeyModifiers::NONE));
}

fn draw(app: &App, width: u16, height: u16) -> String {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal.draw(|frame| render(frame, app)).unwrap();
    text(terminal.backend().buffer())
}

fn text(buffer: &Buffer) -> String {
    let width = usize::from(buffer.area.width);
    buffer
        .content()
        .chunks(width)
        .map(|row| row.iter().map(|c| c.symbol()).collect::<String>())
        .collect::<Vec<_>>()
        .join("\n")
}

#[track_caller]
fn assert_shows(screen: &str, wanted: &[&str]) {
    for w in wanted {
        assert!(screen.contains(w), "{w:?} is not on the screen:\n{screen}");
    }
}

#[track_caller]
fn assert_hides(screen: &str, unwanted: &[&str]) {
    for u in unwanted {
        assert!(!screen.contains(u), "{u:?} is on the screen:\n{screen}");
    }
}

#[test]
fn the_overview_shows_fans_charts_and_figures_but_not_the_sensors() {
    let screen = draw(&app(), 140, 45);
    assert_shows(
        &screen,
        &[
            " anemo ",
            " 1 Overview ",
            " 2 Sensors ",
            "Mac15,7 · Apple M3 Pro",
            "every 1s · last 5m · ? help",
            " Fans ",
            "Fan 0",
            "1,349 rpm",
            "auto · 1,350–5,349",
            "Fan 1",
            "1,495 rpm",
            " Fan rpm ",
            "● Fan 0 1,349",
            "● Fan 1 1,495",
            "2k",
            "-5m",
            "-2m30s",
            "now",
            " Temperatures ",
            "CPU · P cores",
            "87.8°",
            "avg 82.5°",
            " 3/3",
            " Hottest °C ",
            "● CPU P 87.8°",
            "● Battery 33.6°",
        ],
    );
    assert_hides(&screen, &["Sensors · 12", "Tp0c"]);
}

#[test]
fn the_sensors_page_shows_every_sensor_by_group() {
    let mut app = app();
    press(&mut app, KeyCode::Char('2'));
    let screen = draw(&app, 140, 45);
    assert_shows(
        &screen,
        &[
            " Sensors · 12 ",
            "CPU · P cores · 3 · max 87.8°",
            "Tp0c 87.8",
            "Other · 2 · max 47.6°",
            "TaXX —",
            "g/G ends",
        ],
    );
    assert_hides(&screen, &[" Fans ", "Fan rpm"]);
}

#[test]
fn tab_moves_between_the_pages() {
    let mut app = app();
    press(&mut app, KeyCode::Tab);
    assert_eq!(app.page, Page::Sensors);
    assert_shows(&draw(&app, 140, 45), &["Tp0c 87.8"]);
    press(&mut app, KeyCode::Tab);
    assert_eq!(app.page, Page::Overview);
    press(&mut app, KeyCode::BackTab);
    assert_eq!(app.page, Page::Sensors);
    press(&mut app, KeyCode::Char('1'));
    assert_eq!(app.page, Page::Overview);
}

#[test]
fn the_overview_gives_the_charts_the_room() {
    // On a tall terminal the temperature chart grows with it.
    let short = draw(&app(), 140, 30);
    let tall = draw(&app(), 140, 60);
    let chart_rows = |screen: &str| screen.lines().filter(|l| l.contains("│    │") || l.contains("°│")).count();
    assert!(chart_rows(&tall) > chart_rows(&short) + 10, "short:\n{short}\ntall:\n{tall}");
}

#[test]
fn before_the_first_snapshot_it_says_so() {
    let app = App::new(machine(), Duration::from_secs(1), Theme::new(Depth::TrueColor));
    assert_shows(&draw(&app, 80, 10), &["reading the SMC…"]);
}

#[test]
fn any_size_draws_without_panicking() {
    let sizes = [(1, 1), (2, 2), (10, 3), (30, 8), (60, 15), (79, 24), (250, 80)];
    for page in [KeyCode::Char('1'), KeyCode::Char('2')] {
        let mut app = app();
        press(&mut app, page);
        for (w, h) in sizes {
            draw(&app, w, h);
        }
        app.help = true;
        for (w, h) in sizes {
            draw(&app, w, h);
        }
    }
}

#[test]
fn help_lists_the_keys() {
    let mut app = app();
    app.help = true;
    assert_shows(
        &draw(&app, 120, 40),
        &[" Keys ", "quit", "page: overview, sensors", "chart window: 1m, 5m, 10m", "held for 30s"],
    );
}

#[test]
fn the_window_key_changes_the_charts_and_header() {
    let mut app = app();
    press(&mut app, KeyCode::Char('w'));
    assert_shows(&draw(&app, 140, 45), &["last 10m", "-10m", "-5m"]);
}

#[test]
fn the_sensor_list_scrolls_to_its_end() {
    let mut app = app();
    press(&mut app, KeyCode::Char('2'));
    // 10 rows: the header, two border rows and 7 rows of list for 12 lines.
    let before = draw(&app, 140, 10);
    assert_hides(&before, &["TaLP"]);
    press(&mut app, KeyCode::Char('G'));
    assert_shows(&draw(&app, 140, 10), &["TaLP 47.6"]);
    press(&mut app, KeyCode::Char('g'));
    assert_hides(&draw(&app, 140, 10), &["TaLP"]);
}

#[test]
fn scroll_keys_do_nothing_on_the_overview() {
    let mut app = app();
    press(&mut app, KeyCode::Char('2'));
    draw(&app, 140, 10);
    press(&mut app, KeyCode::Char('1'));
    press(&mut app, KeyCode::Char('G'));
    press(&mut app, KeyCode::Char('2'));
    assert_hides(&draw(&app, 140, 10), &["TaLP"]);
}

#[test]
fn a_held_value_is_marked_and_left_out_of_the_figures() {
    // Nothing moves, so after STALE_AFTER every sensor is stale.
    let mut app = app_from(FakeSmc::m3_pro(), &[Duration::ZERO, STALE_AFTER]);
    assert_shows(&draw(&app, 140, 45), &[" 0/3"]);
    press(&mut app, KeyCode::Char('2'));
    let sensors = draw(&app, 140, 45);
    assert_shows(&sensors, &["Tp0c 87.8~", "CPU · P cores · 3"]);
    assert_hides(&sensors, &["CPU · P cores · 3 · max"]);
}

#[test]
fn a_fan_in_manual_mode_shows_it_and_its_target() {
    let smc = FakeSmc::m3_pro();
    smc.set_u8("F0Md", 1);
    smc.set_flt("F0Tg", 2683.0);
    smc.set_flt("F0Ac", 2685.0);
    let app = app_from(smc, &[Duration::ZERO]);
    assert_shows(&draw(&app, 140, 45), &["2,685 rpm", "manual · 1,350–5,349 · target 2,683"]);
}

#[test]
fn a_mac_without_fans_says_so() {
    let smc = FakeSmc::m3_pro();
    smc.remove("FNum");
    let app = app_from(smc, &[Duration::ZERO]);
    assert_shows(&draw(&app, 140, 45), &["the SMC reports no fans"]);
}

#[test]
fn a_narrow_screen_drops_whole_parts_and_never_cuts_a_number() {
    let screen = draw(&app(), 80, 24);
    assert_shows(&screen, &["CPU · P cores   87.8°   3/3", "Other           47.6°   1/2"]);
    assert_hides(&screen, &["avg 82.5°"]);
    for line in screen.lines() {
        assert!(
            !line.contains("●") || !line.trim_end_matches(['─', '╮', '│']).ends_with('.'),
            "a cut legend value: {line}"
        );
    }
}
