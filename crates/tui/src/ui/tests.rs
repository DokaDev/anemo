use std::time::{Duration, Instant};

use anemo_core::control::{ControlError, ControlStatus, FanControl, Guard};
use anemo_core::sample::{STALE_AFTER, Sampler};
use anemo_core::smc::fake::FakeSmc;
use anemo_core::system::Machine;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer;

use super::render;
use crate::app::{App, Page, ReadOnly};
use crate::theme::{Depth, Theme};
use crate::ui::help::RESTORE_NOTE;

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
    assert_eq!(app.page, Page::Curve);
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
        &[
            " Keys ",
            "quit",
            "page: overview, sensors",
            "chart window: 1m, 5m, 10m",
            "+ -  PgUp PgDn  overview: ±100, ±500 rpm (sudo)",
            "x  a  A  overview: max, auto, all auto",
            "held for 30s",
            RESTORE_NOTE.trim(),
        ],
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
fn a_fan_in_manual_mode_that_anemo_did_not_set_is_held_elsewhere() {
    let smc = FakeSmc::m3_pro();
    smc.set_u8("F0Md", 1);
    smc.set_flt("F0Tg", 2683.0);
    smc.set_flt("F0Ac", 2685.0);
    let app = app_from(smc, &[Duration::ZERO]);
    assert_shows(
        &draw(&app, 140, 45),
        &[
            "2,685 rpm",
            "manual · 1,350–5,349 · held elsewhere",
            "fan 0 manual, not anemo's · killed anemo? sudo anemo --restore",
        ],
    );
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

fn with_control(mut app: App, fans: Vec<(u8, FanControl)>, guard: Option<Guard>) -> App {
    app.set_control(Ok(ControlStatus { fans, guard, unlock_not_back: false }), false);
    app
}

#[test]
fn without_root_the_status_line_says_how_to_control() {
    let screen = draw(&app(), 140, 45);
    assert_shows(&screen, &[ReadOnly::NotRoot.words(), "▸Fan 0"]);
}

#[test]
fn with_root_the_status_line_lists_the_fan_keys_and_j_moves_the_marker() {
    let mut app = with_control(app(), vec![(0, FanControl::System), (1, FanControl::System)], None);
    assert_shows(
        &draw(&app, 140, 45),
        &["j/k fan · +/- 100 rpm · PgUp/PgDn 500 · x max · c curve · a auto · A all auto"],
    );
    press(&mut app, KeyCode::Char('j'));
    let screen = draw(&app, 140, 45);
    assert_shows(&screen, &["▸Fan 1", " Fan 0"]);
    assert_hides(&screen, &["▸Fan 0"]);
}

#[test]
fn a_fan_being_taken_shows_it_with_its_target() {
    let app = with_control(app(), vec![(0, FanControl::Taking { target: 3000.0 })], None);
    assert_shows(&draw(&app, 140, 45), &["taking · 1,350–5,349 · target 3,000"]);
}

#[test]
fn a_fan_anemo_could_not_hold_says_why_before_anything_else() {
    let app = with_control(app(), vec![(0, FanControl::Failed(ControlError::Busy))], None);
    assert_shows(&draw(&app, 140, 45), &["auto · 1,350–5,349 · not held"]);
}

#[test]
fn a_tripped_guard_takes_the_status_line() {
    let app = with_control(app(), vec![(0, FanControl::Held { target: 5349.0 })], Some(Guard::Hot(96.5)));
    assert_shows(&draw(&app, 160, 45), &["96.5° reached: held fans at max until below 90.0° · a/A give them back"]);
    let blind = with_control(self::app(), vec![(0, FanControl::Held { target: 5349.0 })], Some(Guard::Blind));
    assert_shows(&draw(&blind, 160, 45), &["no CPU/GPU temperature: held fans at max until below 90.0°"]);
}

#[test]
fn another_fan_app_is_named() {
    let mut app = app();
    app.set_control(Ok(ControlStatus { fans: vec![], guard: None, unlock_not_back: false }), true);
    assert_shows(&draw(&app, 160, 45), &["Macs Fan Control runs and may fight anemo"]);
}

#[test]
fn a_fan_key_without_root_leaves_a_notice() {
    let mut app = app();
    press(&mut app, KeyCode::Char('+'));
    assert_shows(&draw(&app, 140, 45), &[ReadOnly::NotRoot.words()]);
}

#[test]
fn a_fan_anemo_holds_reads_held_and_retaking_after_the_system_took_it() {
    let smc = FakeSmc::m3_pro();
    smc.set_u8("F0Md", 1);
    smc.set_flt("F0Tg", 2000.0);
    let app = with_control(app_from(smc, &[Duration::ZERO]), vec![(0, FanControl::Held { target: 2000.0 })], None);
    assert_shows(&draw(&app, 140, 45), &["held · 1,350–5,349 · target 2,000"]);
    let app = with_control(self::app(), vec![(0, FanControl::Held { target: 2000.0 })], None);
    assert_shows(&draw(&app, 140, 45), &["retaking · 1,350–5,349 · target 2,000"]);
}

#[test]
fn a_fan_that_did_not_go_back_is_shouted() {
    let app = with_control(app(), vec![(0, FanControl::NotBack)], None);
    let screen = draw(&app, 160, 45);
    assert_shows(&screen, &["NOT BACK", "fan 0 did not go back · sudo anemo --restore if it stays"]);
}

#[test]
fn a_fan_another_program_holds_is_shown_as_such() {
    let smc = FakeSmc::m3_pro();
    smc.set_u8("F0Md", 1);
    let app = app_from(smc, &[Duration::ZERO]);
    let screen = draw(&app, 160, 45);
    assert_shows(
        &screen,
        &["manual · 1,350–5,349 · held elsewhere", "fan 0 manual, not anemo's · killed anemo? sudo anemo --restore"],
    );
}

#[test]
fn without_a_guard_the_read_only_reason_says_so() {
    let mut app = app();
    app.set_control(Err(ReadOnly::NoGuard), false);
    assert_shows(&draw(&app, 140, 45), &[ReadOnly::NoGuard.words()]);
}

#[test]
fn on_80_columns_the_status_line_keeps_its_action() {
    let not_back = with_control(app(), vec![(0, FanControl::NotBack)], None);
    assert_shows(&draw(&not_back, 80, 24), &["sudo anemo --restore if it stays"]);
    let smc = FakeSmc::m3_pro();
    smc.set_u8("F0Md", 1);
    assert_shows(&draw(&app_from(smc, &[Duration::ZERO]), 80, 24), &["killed anemo? sudo anemo --restore"]);
    let blind = with_control(app(), vec![(0, FanControl::Held { target: 5349.0 })], Some(Guard::Blind));
    assert_shows(&draw(&blind, 80, 24), &["a/A give them back"]);
}

#[test]
fn what_did_not_go_back_comes_before_a_notice() {
    let mut app = with_control(app(), vec![(0, FanControl::NotBack)], None);
    app.notice = Some("an old word".into());
    let screen = draw(&app, 140, 45);
    assert_shows(&screen, &["fan 0 did not go back"]);
    assert_hides(&screen, &["an old word"]);
    let mut unlock = with_control(self::app(), vec![(0, FanControl::System)], None);
    unlock.set_control(Ok(ControlStatus { fans: vec![], guard: None, unlock_not_back: true }), false);
    assert_shows(&draw(&unlock, 140, 45), &["Ftst did not go back · sudo anemo --restore if it stays"]);
}

#[test]
fn the_curve_page_shows_the_curve_its_points_and_now() {
    let mut app = with_control(app(), vec![(0, FanControl::System), (1, FanControl::System)], None);
    press(&mut app, KeyCode::Char('3'));
    let screen = draw(&app, 140, 45);
    assert_shows(
        &screen,
        &[
            " 3 Curve ",
            " Fan 0 curve ",
            "· Balanced",
            " now 87.8° → 43% · 3,060 rpm",
            "(hottest CPU/GPU, 5 s average)",
            " 1,350–5,349 rpm",
            " not following · Enter follows it",
            "▸ 1     65      0%    1,350",
            "   4    102    100%    5,349",
            "h/l pick · H/L ±1° · j/k ±5% · n/d · p preset · Enter follow · a auto · [ ] fan",
            "min",
            "max",
            "110°",
        ],
    );
}

#[test]
fn a_followed_curve_says_so_on_the_curve_page_and_the_fan_line() {
    let mut app = with_control(app(), vec![(0, FanControl::Following { target: 4000.0 })], None);
    app.curves.fan_mut(0).follow = true;
    let smc_mode_manual = draw(&app, 140, 45);
    // The fake reads mode 0, so the fan line says it is being taken back.
    assert_shows(&smc_mode_manual, &["retaking · 1,350–5,349 · target 4,000"]);
    press(&mut app, KeyCode::Char('3'));
    let screen = draw(&app, 140, 45);
    assert_shows(&screen, &[" following · at 4,000 rpm", " followed as anemo starts"]);
}

#[test]
fn the_curve_page_draws_at_any_size() {
    let mut app = app();
    press(&mut app, KeyCode::Char('3'));
    for (w, h) in [(1, 1), (20, 5), (60, 15), (80, 24), (250, 80)] {
        draw(&app, w, h);
    }
}

#[test]
fn a_curves_file_that_was_not_used_stays_said_on_the_curve_page() {
    let mut app = with_control(app(), vec![(0, FanControl::System)], None);
    app.curves_problem =
        Some("curves.toml: the curve of fan 0 breaks the rules · default curves, edits not saved".into());
    press(&mut app, KeyCode::Char('3'));
    press(&mut app, KeyCode::Char('l'));
    let screen = draw(&app, 160, 45);
    assert_shows(&screen, &[" curves file not used: see below", "default curves, edits not saved"]);
}

#[test]
fn eight_points_fit_the_curve_page_on_80_by_24() {
    let mut app = with_control(app(), vec![(0, FanControl::System)], None);
    press(&mut app, KeyCode::Char('3'));
    let points = (0..8).map(|i| anemo_core::curve::Point::new(40.0 + f64::from(i) * 9.0, f64::from(i) / 7.0)).collect();
    app.curves.fan_mut(0).curve = anemo_core::curve::Curve::new(points).unwrap();
    assert_shows(&draw(&app, 80, 24), &["   8    103    100%    5,349"]);
}

#[test]
fn the_curve_page_says_what_anemo_does_with_the_fan() {
    for (state, words) in [
        (FanControl::Held { target: 2000.0 }, " held at 2,000 rpm · Enter follows"),
        (FanControl::NotBack, " NOT BACK: sudo anemo --restore"),
        (FanControl::Failed(ControlError::Busy), " not held: another program holds it"),
        (FanControl::Taking { target: 3000.0 }, " taking the fan…"),
    ] {
        let mut app = with_control(app(), vec![(0, state)], None);
        press(&mut app, KeyCode::Char('3'));
        assert_shows(&draw(&app, 140, 45), &[words]);
    }
    let mut none = with_control(app(), vec![(1, FanControl::System)], None);
    press(&mut none, KeyCode::Char('3'));
    assert_shows(&draw(&none, 140, 45), &[" anemo cannot control this fan"]);
}
