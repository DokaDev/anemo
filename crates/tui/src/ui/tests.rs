use std::time::{Duration, Instant};

use anemo_core::sample::{STALE_AFTER, Sampler};
use anemo_core::smc::fake::FakeSmc;
use anemo_core::system::Machine;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer;

use super::render;
use crate::app::App;
use crate::theme::{Depth, Theme};

fn machine() -> Machine {
    Machine { model: Some("Mac15,7".into()), chip: Some("Apple M3 Pro".into()) }
}

/// An app fed `samples` one second apart from `smc`, the last at `t0 + last`.
fn app_from(smc: FakeSmc, times: &[Duration]) -> App {
    let mut sampler = Sampler::discover(smc).unwrap();
    let mut app = App::new(machine(), Duration::from_secs(1), Theme::new(Depth::TrueColor));
    let t0 = Instant::now();
    for t in times {
        app.on_snapshot(sampler.sample(t0 + *t));
    }
    app
}

fn app() -> App {
    app_from(FakeSmc::m3_pro(), &(0..5).map(Duration::from_secs).collect::<Vec<_>>())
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

#[test]
fn a_full_screen_shows_fans_charts_figures_and_sensors() {
    let screen = draw(&app(), 140, 45);
    assert_shows(
        &screen,
        &[
            " anemo ",
            "Mac15,7 · Apple M3 Pro",
            "every 1s · last 5m · ? help",
            " Fans ",
            "Fan 0",
            "1,349 rpm",
            "auto · 1,350–5,349",
            "Fan 1",
            "1,495 rpm",
            " Fan speed · rpm ",
            "6k",
            "-5m",
            "-2m30s",
            "now",
            " Temperatures ",
            "CPU · P cores",
            "87.8°",
            "avg 82.5°",
            " 3/3",
            " Temperature · °C, hottest per group ",
            "● CPU P",
            "● Fan 1",
            " Sensors · 12 ",
            "Tp0c 87.8",
            "TaXX —",
        ],
    );
}

#[test]
fn before_the_first_snapshot_it_says_so() {
    let app = App::new(machine(), Duration::from_secs(1), Theme::new(Depth::TrueColor));
    assert_shows(&draw(&app, 80, 10), &["reading the SMC…"]);
}

#[test]
fn any_size_draws_without_panicking() {
    let app = app();
    for (w, h) in [(1, 1), (2, 2), (10, 3), (30, 8), (60, 15), (79, 24), (250, 80)] {
        draw(&app, w, h);
    }
    let mut help = self::app();
    help.help = true;
    for (w, h) in [(1, 1), (20, 5), (80, 24)] {
        draw(&help, w, h);
    }
}

#[test]
fn help_lists_the_keys() {
    let mut app = app();
    app.help = true;
    assert_shows(&draw(&app, 120, 40), &[" Keys ", "quit", "chart window: 1m, 5m, 10m", "held for 30 s"]);
}

#[test]
fn the_window_key_changes_the_charts_and_header() {
    let mut app = app();
    app.on_key(KeyEvent::new(KeyCode::Char('w'), KeyModifiers::NONE));
    assert_shows(&draw(&app, 140, 45), &["last 10m", "-10m", "-5m"]);
}

#[test]
fn the_sensor_list_scrolls_to_its_end() {
    let mut app = app();
    let before = draw(&app, 140, 30);
    assert!(!before.contains("TaLP"), "the last group starts off screen:\n{before}");
    app.on_key(KeyEvent::new(KeyCode::Char('G'), KeyModifiers::NONE));
    assert_shows(&draw(&app, 140, 30), &["TaLP 47.6"]);
}

#[test]
fn a_held_value_is_marked_and_left_out_of_the_figures() {
    let smc = FakeSmc::m3_pro();
    // Nothing moves, so after STALE_AFTER every P sensor is stale.
    let app = {
        let mut sampler = Sampler::discover(smc).unwrap();
        let mut app = App::new(machine(), Duration::from_secs(1), Theme::new(Depth::TrueColor));
        let t0 = Instant::now();
        app.on_snapshot(sampler.sample(t0));
        app.on_snapshot(sampler.sample(t0 + STALE_AFTER));
        app
    };
    let screen = draw(&app, 140, 45);
    assert_shows(&screen, &["Tp0c 87.8~", " 0/3"]);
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
