use std::time::{Duration, Instant};

use anemo_core::control::Request;
use anemo_core::control::{ControlError, ControlStatus, FanControl, Guard};
use anemo_core::sample::{STALE_AFTER, Sampler};
use anemo_core::smc::fake::FakeSmc;
use anemo_core::system::Machine;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer;
use ratatui::layout::{Position, Rect};
use ratatui::style::Color;

use super::render;
use crate::app::{App, Daemons, MOUSE_OFF, MOUSE_ON, Other, Page, ReadOnly, UNLOCK_SAID_AFTER};
use crate::icons::Icons;
use crate::mode::Mode;
use crate::slider::Slides;
use crate::spin::FRAME;
use crate::theme::{Depth, Theme};
use crate::ui::fan_art::{Part, art};
use crate::ui::help::RESTORE_NOTE;

fn machine() -> Machine {
    Machine { model: Some("Mac15,7".into()), chip: Some("Apple M3 Pro".into()) }
}

/// An app fed one snapshot from `smc` at each of `times` (after a common start).
pub(super) fn app_from(smc: FakeSmc, times: &[Duration]) -> App {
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

pub(super) fn press(app: &mut App, code: KeyCode) {
    app.on_key(KeyEvent::new(code, KeyModifiers::NONE));
}

pub(super) fn draw(app: &App, width: u16, height: u16) -> String {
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
pub(super) fn assert_shows(screen: &str, wanted: &[&str]) {
    for w in wanted {
        assert!(screen.contains(w), "{w:?} is not on the screen:\n{screen}");
    }
}

#[track_caller]
pub(super) fn assert_hides(screen: &str, unwanted: &[&str]) {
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
            " Mac  Fixed  Curve  · 1,350–5,349",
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
            "CPU · P cores · 3 sensors · avg 82.5° · max 87.8°",
            "Tp0c ▇  87.8°",
            "Other · 2 sensors",
            "TaXX       — ",
            "j/k scroll",
        ],
    );
    assert_hides(&screen, &[" Fans ", "Fan rpm"]);
}

#[test]
fn tab_moves_between_the_pages() {
    let mut app = app();
    press(&mut app, KeyCode::Tab);
    assert_eq!(app.page, Page::Sensors);
    assert_shows(&draw(&app, 140, 45), &["Tp0c ▇  87.8°"]);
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
            "space  overview: Mac, Fixed or Curve, in turn",
            "+ -  PgUp PgDn  overview: Fixed, ±100, ±500 rpm",
            "x  a  A  overview: max, Mac, every fan Mac",
            "j k  ↓ ↑  overview: pick a fan, or All below them",
            "m  mouse on/off (off: select text)",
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
    assert_shows(&draw(&app, 140, 10), &["TaLP ▃  47.6°"]);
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
    assert_shows(&sensors, &["Tp0c ▇  87.8~", "CPU · P cores · 3 sensors"]);
    assert_hides(&sensors, &["CPU · P cores · 3 sensors · avg"]);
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
        &["2,685 rpm", "held elsewhere · 1,350–5,349", "fan 0 held elsewhere: by another app or anemo"],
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
    app.set_control(Ok(ControlStatus { fans, guard, unlock_not_back: false, ..ControlStatus::default() }), false);
    app
}

#[test]
fn without_root_the_status_line_says_how_to_control() {
    let screen = draw(&app(), 140, 45);
    assert_shows(&screen, &[ReadOnly::View.words(), "▸Fan 0"]);
}

#[test]
fn with_root_the_status_line_lists_the_fan_keys_and_j_moves_the_marker() {
    let mut app = with_control(app(), vec![(0, FanControl::System), (1, FanControl::System)], None);
    assert_shows(
        &draw(&app, 140, 45),
        &["space Mac/Fixed/Curve · j/k fan · +/- 100 · x max · a Mac · A all Mac · c curve"],
    );
    press(&mut app, KeyCode::Char('j'));
    let screen = draw(&app, 140, 45);
    assert_shows(&screen, &["▸Fan 1", " Fan 0"]);
    assert_hides(&screen, &["▸Fan 0"]);
}

#[test]
fn a_fan_being_taken_shows_it_with_its_target() {
    let app = with_control(app(), vec![(0, FanControl::Taking { target: 3000.0 })], None);
    assert_shows(&draw(&app, 140, 45), &[" Mac  Fixed  Curve  taking…"]);
}

#[test]
fn a_fan_anemo_could_not_hold_says_why_before_anything_else() {
    let app = with_control(app(), vec![(0, FanControl::Failed(ControlError::Busy))], None);
    assert_shows(&draw(&app, 140, 45), &[" Mac  Fixed  Curve  · not held"]);
}

#[test]
fn a_tripped_guard_takes_the_status_line() {
    let app = with_control(app(), vec![(0, FanControl::Held { target: 5349.0 })], Some(Guard::Hot(96.5)));
    assert_shows(&draw(&app, 160, 45), &["96.5° reached: fans at max until below 90.0° · a/A give them back"]);
    let blind = with_control(self::app(), vec![(0, FanControl::Held { target: 5349.0 })], Some(Guard::Blind));
    assert_shows(&draw(&blind, 160, 45), &["no CPU temperature reads: fans at max until below 90.0°"]);
}

#[test]
fn another_fan_app_is_named() {
    let mut app = app();
    app.set_control(
        Ok(ControlStatus { fans: vec![], guard: None, unlock_not_back: false, ..ControlStatus::default() }),
        true,
    );
    assert_shows(&draw(&app, 160, 45), &["Macs Fan Control runs and may fight anemo"]);
}

#[test]
fn a_fan_key_without_root_leaves_a_notice() {
    let mut app = app();
    press(&mut app, KeyCode::Char('+'));
    assert_shows(&draw(&app, 140, 45), &[ReadOnly::View.words()]);
}

#[test]
fn a_fan_anemo_holds_reads_held_and_retaking_after_the_system_took_it() {
    let smc = FakeSmc::m3_pro();
    smc.set_u8("F0Md", 1);
    smc.set_flt("F0Tg", 2000.0);
    let app = with_control(app_from(smc, &[Duration::ZERO]), vec![(0, FanControl::Held { target: 2000.0 })], None);
    assert_shows(&draw(&app, 140, 45), &[" Mac  Fixed  Curve  → 2,000"]);
    let app = with_control(self::app(), vec![(0, FanControl::Held { target: 2000.0 })], None);
    assert_shows(&draw(&app, 140, 45), &[" Mac  Fixed  Curve  taking…"]);
}

#[test]
fn a_fan_that_did_not_go_back_is_shouted() {
    let app = with_control(app(), vec![(0, FanControl::NotBack)], None);
    let screen = draw(&app, 160, 45);
    assert_shows(&screen, &["NOT BACK", "fan 0 did not go back · anemo --restore if it stays"]);
}

#[test]
fn a_fan_another_program_holds_is_shown_as_such() {
    let smc = FakeSmc::m3_pro();
    smc.set_u8("F0Md", 1);
    let app = app_from(smc, &[Duration::ZERO]);
    let screen = draw(&app, 160, 45);
    assert_shows(&screen, &["held elsewhere · 1,350–5,349", "fan 0 held elsewhere: by another app or anemo"]);
}

#[test]
fn without_a_guard_the_read_only_reason_says_so() {
    let mut app = app();
    app.set_control(Err(ReadOnly::NoGuard), false);
    assert_shows(&draw(&app, 140, 45), &[ReadOnly::NoGuard.words()]);
}

#[test]
fn a_second_anemo_says_that_another_controls_the_fans() {
    // With no fan held, and with one the other anemo holds, which reads manual here: then too,
    // not the hint about a killed anemo.
    for mode in [0, 1] {
        let smc = FakeSmc::m3_pro();
        smc.set_u8("F0Md", mode);
        let mut app = app_from(smc, &[Duration::ZERO]);
        app.icons = Icons::NERD;
        app.set_control(Err(ReadOnly::OtherAnemo), false);
        assert_shows(&draw(&app, 80, 45), &[ReadOnly::OtherAnemo.words()]);
    }
    let mut app = app();
    app.set_control(Err(ReadOnly::NoLease), false);
    assert_shows(&draw(&app, 80, 45), &[ReadOnly::NoLease.words()]);
}

#[test]
fn on_80_columns_the_status_line_keeps_its_action() {
    let not_back = with_control(app(), vec![(0, FanControl::NotBack)], None);
    assert_shows(&draw(&not_back, 80, 24), &["anemo --restore if it stays"]);
    let smc = FakeSmc::m3_pro();
    smc.set_u8("F0Md", 1);
    let mut killed = app_from(smc, &[Duration::ZERO]);
    killed.other_anemo = Some(Other::Nobody);
    assert_shows(&draw(&killed, 80, 24), &["killed anemo? anemo --restore"]);
    let mut blind = with_control(app(), vec![(0, FanControl::Held { target: 5349.0 })], Some(Guard::Blind));
    assert_shows(&draw(&blind, 80, 24), &["a/A give them back"]);
    // With icons too.
    blind.icons = Icons::NERD;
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
    unlock_not_back(&mut unlock, UNLOCK_SAID_AFTER);
    assert_shows(&draw(&unlock, 140, 45), &["Ftst did not go back · anemo --restore if it stays"]);
}

/// `Ftst` has not gone back for as long as `since`.
fn unlock_not_back(app: &mut App, since: Duration) {
    let t0 = Instant::now();
    app.set_control(
        Ok(ControlStatus { fans: vec![], guard: None, unlock_not_back: true, ..ControlStatus::default() }),
        false,
    );
    app.watch_unlock(t0);
    app.watch_unlock(t0 + since);
}

#[test]
fn an_unlock_that_goes_back_a_moment_later_is_not_spoken_of() {
    let mut app = app();
    // The controller looks again after a second.
    unlock_not_back(&mut app, Duration::from_millis(1500));
    assert_hides(&draw(&app, 140, 45), &["Ftst"]);
    app.set_control(
        Ok(ControlStatus { fans: vec![], guard: None, unlock_not_back: false, ..ControlStatus::default() }),
        false,
    );
    app.watch_unlock(Instant::now() + Duration::from_secs(2));
    // The next one counts from its own start.
    unlock_not_back(&mut app, Duration::from_millis(1500));
    assert_hides(&draw(&app, 140, 45), &["Ftst"]);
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
    assert_shows(&smc_mode_manual, &[" Mac  Fixed  Curve  taking…"]);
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
        (FanControl::NotBack, " NOT BACK: anemo --restore"),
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

fn is_braille(c: char) -> bool {
    ('\u{2801}'..='\u{28ff}').contains(&c)
}

/// The braille cells in these rows and columns of the screen.
fn braille_in(screen: &str, rows: std::ops::Range<usize>, cols: std::ops::Range<usize>) -> usize {
    screen
        .lines()
        .skip(rows.start)
        .take(rows.len())
        .map(|l| l.chars().skip(cols.start).take(cols.len()).filter(|c| is_braille(*c)).count())
        .sum()
}

/// The braille cells in the fans panel at 140×45 (rows 2 to 16, columns 1 to 44): the drawings.
fn fan_drawing(screen: &str) -> usize {
    braille_in(screen, 2..17, 1..45)
}

/// The screen at 140×45 with the fans panel's braille blanked: what must stay as the fans turn.
fn without_drawings(screen: &str) -> String {
    screen
        .lines()
        .enumerate()
        .map(|(r, l)| {
            l.chars()
                .enumerate()
                .map(|(c, ch)| if (2..17).contains(&r) && (1..45).contains(&c) && is_braille(ch) { ' ' } else { ch })
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// The names under the drawings: the lines of the fans panel with a fan's name and no figures.
fn drawing_names(screen: &str) -> Vec<String> {
    screen
        .lines()
        .take(18)
        .map(|l| l.chars().take(46).collect::<String>())
        .filter(|l| l.contains("Fan ") && !l.contains("Fans") && !l.contains("rpm"))
        .map(|l| l.trim_matches(|c: char| c == '│' || c.is_whitespace()).to_owned())
        .collect()
}

#[test]
fn the_overview_draws_each_fan_turning_when_there_is_room() {
    let mut app = app();
    app.advance_spin(Instant::now());
    let screen = draw(&app, 140, 45);
    // Side by side, a drawing in each half of the panel.
    let (left, right) = (braille_in(&screen, 6..17, 1..23), braille_in(&screen, 6..17, 23..45));
    assert!(left > 50 && right > 50, "{left} and {right} cells\n{screen}");
    // Each has its fan's name below, the selected one marked.
    let names = drawing_names(&screen);
    assert_eq!(names.len(), 1, "{names:?}\n{screen}");
    assert!(names[0].starts_with("▸Fan 0") && names[0].ends_with("Fan 1") && !names[0].contains("▸Fan 1"), "{names:?}");
    assert!(app.spin_drawn());
}

#[test]
fn the_drawings_turn_as_time_passes_and_nothing_else_moves() {
    let mut app = app();
    let t0 = Instant::now();
    app.advance_spin(t0);
    let before = draw(&app, 140, 45);
    app.advance_spin(t0 + Duration::from_millis(200));
    let after = draw(&app, 140, 45);
    assert_ne!(before, after);
    assert_eq!(without_drawings(&before), without_drawings(&after));
}

#[test]
fn the_mark_under_the_drawings_follows_the_selected_fan() {
    let mut app = app();
    app.advance_spin(Instant::now());
    press(&mut app, KeyCode::Char('j'));
    let names = drawing_names(&draw(&app, 140, 45));
    assert!(names[0].starts_with("Fan 0") && names[0].ends_with("▸Fan 1"), "{names:?}");
}

#[test]
fn a_fan_is_turned_and_named_by_its_index_not_its_place() {
    // A Mac where fan 0 does not answer: fan 1 is the first and only fan.
    let smc = FakeSmc::m3_pro();
    smc.remove("F0Ac");
    let mut app = app_from(smc, &[Duration::ZERO]);
    let t0 = Instant::now();
    app.advance_spin(t0);
    let before = draw(&app, 140, 45);
    assert_eq!(drawing_names(&before), ["▸Fan 1"], "{before}");
    assert!(app.spin_drawn());
    app.advance_spin(t0 + Duration::from_millis(200));
    assert_ne!(before, draw(&app, 140, 45));
}

#[test]
fn a_short_terminal_leaves_the_fans_undrawn() {
    let mut app = app();
    app.advance_spin(Instant::now());
    draw(&app, 140, 45);
    assert!(app.spin_drawn());
    let screen = draw(&app, 80, 24);
    assert_eq!(braille_in(&screen, 2..9, 1..39), 0, "{screen}");
    assert!(!app.spin_drawn(), "a frame without drawings still asks for the next");
    // Nor does anything break smaller still.
    for (w, h) in [(20, 8), (46, 12), (60, 10), (1, 1)] {
        draw(&app, w, h);
    }
}

#[test]
fn stopped_fans_are_drawn_still() {
    let smc = FakeSmc::m3_pro();
    smc.set_flt("F0Ac", 0.0);
    smc.set_flt("F1Ac", 0.0);
    let mut app = app_from(smc, &[Duration::ZERO]);
    let t0 = Instant::now();
    app.advance_spin(t0);
    let before = draw(&app, 140, 45);
    assert!(fan_drawing(&before) > 100, "{before}");
    assert!(!app.spin_drawn(), "a still screen is drawn again every frame");
    app.advance_spin(t0 + Duration::from_millis(200));
    assert_eq!(before, draw(&app, 140, 45));
}

#[test]
fn fans_that_stop_let_the_screen_rest() {
    let smc = std::sync::Arc::new(FakeSmc::m3_pro());
    let mut sampler = Sampler::discover(smc.clone()).unwrap();
    let mut app = App::new(machine(), Duration::from_secs(1), Theme::new(Depth::TrueColor));
    let t0 = Instant::now();
    app.on_snapshot(sampler.sample(t0), 0);
    app.advance_spin(t0);
    draw(&app, 140, 45);
    assert!(app.spin_drawn());
    smc.set_flt("F0Ac", 0.0);
    smc.set_flt("F1Ac", 0.0);
    app.on_snapshot(sampler.sample(t0 + Duration::from_secs(1)), 0);
    let mut t = t0;
    for _ in 0..100 {
        t += Duration::from_millis(70);
        app.advance_spin(t);
    }
    draw(&app, 140, 45);
    assert!(!app.spin_drawn());
}

#[test]
fn every_page_draws_the_fans_turning() {
    let mut app = app();
    app.advance_spin(Instant::now());
    draw(&app, 140, 45);
    assert!(app.spin_drawn());
    for page in ['2', '3'] {
        press(&mut app, KeyCode::Char(page));
        draw(&app, 140, 45);
        assert!(app.spin_drawn(), "page {page}");
    }
}

/// The rows of the screen the strip draws in, below the header if there is one, as text.
fn strip_lines(screen: &str) -> Vec<&str> {
    screen
        .lines()
        .skip(usize::from(screen.starts_with(" anemo")))
        .take_while(|l| l.contains(" Fan ") && !l.contains('╭'))
        .map(str::trim_end)
        .collect()
}

#[test]
fn the_sensors_and_curve_pages_open_with_a_line_for_each_fan() {
    let mut app = with_control(app(), vec![(0, FanControl::System), (1, FanControl::System)], None);
    app.advance_spin(Instant::now());
    for page in ['2', '3'] {
        press(&mut app, KeyCode::Char(page));
        for (w, h) in [(80, 24), (140, 45)] {
            let screen = draw(&app, w, h);
            // Fan 1 starts half a blade on, not yet an eighth of a turn.
            assert_eq!(
                strip_lines(&screen),
                [" ⣷ Fan 0  1,349 rpm   Mac", " ⣷ Fan 1  1,495 rpm   Mac"],
                "page {page} at {w}×{h}\n{screen}"
            );
        }
    }
    press(&mut app, KeyCode::Char('1'));
    assert_eq!(strip_lines(&draw(&app, 140, 45)), [""; 0]);
}

#[test]
fn the_strip_says_how_each_fan_runs_as_the_overview_does() {
    let theme = Theme::new(Depth::TrueColor);
    let held = FanControl::Held { target: 2000.0 };
    let following = FanControl::Following { target: 2000.0 };
    for (manual, control, words, style) in [
        (true, held, " Fixed", theme.badge()),
        (true, following, " Curve", theme.badge()),
        (false, FanControl::System, " Mac", theme.badge()),
        (false, FanControl::Taking { target: 2000.0 }, " Fixed  taking…", theme.manual()),
        (false, following, " Curve  taking…", theme.manual()),
        (true, FanControl::System, "held elsewhere", theme.manual()),
        (true, FanControl::Failed(ControlError::Busy), "held elsewhere", theme.manual()),
        (false, FanControl::NotBack, "NOT BACK", theme.error()),
        (false, FanControl::Failed(ControlError::Busy), " Mac  · not held", theme.badge()),
    ] {
        let smc = FakeSmc::m3_pro();
        smc.set_u8("F0Md", u8::from(manual));
        let mut app = with_control(app_from(smc, &[Duration::ZERO]), vec![(0, control)], None);
        assert_shows(&draw(&app, 140, 45), &[words.split("  ").last().unwrap()]);
        for page in ['2', '3'] {
            press(&mut app, KeyCode::Char(page));
            let buffer = draw_buffer(&app, 80, 24);
            let screen = text(&buffer);
            assert_eq!(strip_lines(&screen)[0], format!(" ⣷ Fan 0  1,349 rpm  {words}"), "{control:?}\n{screen}");
            let cell = buffer.cell((22, 1)).unwrap();
            assert_eq!((Some(cell.fg), cell.bg), (style.fg, style.bg.unwrap_or(Color::Reset)), "{control:?}");
            if words.ends_with("not held") {
                assert_eq!(Some(buffer.cell((29, 1)).unwrap().fg), theme.error().fg);
            }
        }
    }
}

#[test]
fn the_strip_turns_with_its_fans_and_nothing_else_moves() {
    let mut app = app();
    let t0 = Instant::now();
    app.advance_spin(t0);
    for (i, page) in (0u32..).zip(['2', '3']) {
        press(&mut app, KeyCode::Char(page));
        let before = draw(&app, 80, 24);
        assert_eq!(app.spinners(), [(0, Position::new(1, 1)), (1, Position::new(1, 2))], "page {page}");
        for step in 1..=20 {
            app.advance_spin(t0 + FRAME * (i * 20 + step));
        }
        let after = draw(&app, 80, 24);
        assert_ne!(strip_lines(&before), strip_lines(&after), "page {page}");
        let still = |s: &str| {
            s.lines()
                .enumerate()
                .map(|(r, l)| if r == 1 || r == 2 { l.chars().skip(2).collect() } else { l.to_owned() })
                .collect::<Vec<String>>()
        };
        assert_eq!(still(&before), still(&after), "page {page}");
    }
}

#[test]
fn a_stopped_fan_is_still_in_the_strip_and_asks_for_no_frames() {
    let smc = FakeSmc::m3_pro();
    smc.set_flt("F0Ac", 0.0);
    let mut one = app_from(smc, &[Duration::ZERO]);
    let smc = FakeSmc::m3_pro();
    smc.set_flt("F0Ac", 0.0);
    smc.set_flt("F1Ac", 0.0);
    let mut none = app_from(smc, &[Duration::ZERO]);
    let t0 = Instant::now();
    for page in ['2', '3'] {
        for app in [&mut one, &mut none] {
            press(app, KeyCode::Char(page));
            app.advance_spin(t0);
        }
        let before = (draw(&one, 80, 24), draw(&none, 80, 24));
        // Only fan 1 turns; then neither.
        assert_eq!(one.spinners(), [(1, Position::new(1, 2))]);
        assert!(!none.spin_drawn(), "a still screen is drawn again every frame");
        for app in [&mut one, &mut none] {
            for step in 1..=20 {
                app.advance_spin(t0 + FRAME * step);
            }
        }
        let after = (draw(&one, 80, 24), draw(&none, 80, 24));
        assert_eq!(strip_lines(&before.0)[0], strip_lines(&after.0)[0]);
        assert_eq!(before.1, after.1);
    }
}

#[test]
fn the_strip_gives_way_to_a_page_that_needs_its_rows() {
    let mut app = app();
    app.advance_spin(Instant::now());
    // The header, the strip's two lines, the page's rows and the status line.
    for (page, fewest) in [('2', 16), ('3', 22)] {
        press(&mut app, KeyCode::Char(page));
        let screen = draw(&app, 80, fewest);
        assert_eq!(strip_lines(&screen).len(), 2, "{screen}");
        assert!(app.spin_drawn());
        let screen = draw(&app, 80, fewest - 1);
        assert!(strip_lines(&screen).is_empty(), "{screen}");
        assert!(screen.lines().nth(1).unwrap().starts_with('╭'), "{screen}");
        assert!(!app.spin_drawn(), "a hidden strip asks for frames");
    }
}

#[test]
fn without_fans_there_is_no_strip() {
    let smc = FakeSmc::m3_pro();
    smc.remove("F0Ac");
    smc.remove("F1Ac");
    let mut app = app_from(smc, &[Duration::ZERO]);
    assert!(app.snapshot().unwrap().fans.is_empty());
    app.advance_spin(Instant::now());
    press(&mut app, KeyCode::Char('2'));
    let screen = draw(&app, 80, 24);
    assert!(screen.lines().nth(1).unwrap().starts_with("╭ Sensors"), "{screen}");
    assert!(!app.spin_drawn());
    press(&mut app, KeyCode::Char('3'));
    let screen = draw(&app, 80, 24);
    assert!(screen.lines().nth(1).unwrap().starts_with("the SMC reports no fans"), "{screen}");
    assert!(!app.spin_drawn());
}

#[test]
fn the_strip_has_nothing_for_the_mouse() {
    let mut app = with_control(app(), vec![(0, FanControl::System), (1, FanControl::System)], None);
    for page in ['2', '3'] {
        // From the overview, whose bars and words must not linger.
        press(&mut app, KeyCode::Char('1'));
        draw(&app, 80, 24);
        assert!(!app.sliders().is_empty() && !app.choices().is_empty());
        press(&mut app, KeyCode::Char(page));
        assert_eq!(strip_lines(&draw(&app, 80, 24)).len(), 2);
        assert!(app.sliders().is_empty() && app.choices().is_empty(), "page {page}");
        for (x, y) in (1..3).flat_map(|y| (0..80).map(move |x| (x, y))) {
            assert_eq!(app.on_mouse(down(x, y)), None);
            assert_eq!(app.on_mouse(up(x, y)), None);
        }
        assert_eq!((app.selected, app.together), (0, false));
    }
}

#[test]
fn a_narrow_strip_drops_the_speeds_then_goes_but_never_cuts_how_a_fan_runs() {
    let mut app = with_control(app(), vec![(0, FanControl::Failed(ControlError::Busy)), (1, FanControl::System)], None);
    app.advance_spin(Instant::now());
    for (page, width) in [('3', 44), ('3', 59), ('2', 44)] {
        press(&mut app, KeyCode::Char(page));
        let screen = draw(&app, width, 24);
        assert_eq!(strip_lines(&screen), [" ⣷ Fan 0  1,349 rpm   Mac  · not held", " ⣷ Fan 1  1,495 rpm   Mac"]);
    }
    // The curve page goes no narrower.
    assert_eq!(strip_lines(&draw(&app, 37, 24))[0], " ⣷ Fan 0  1,349 rpm   Mac  · not held");
    for width in [36, 25] {
        assert_eq!(strip_lines(&draw(&app, width, 24)), [" ⣷ Fan 0  Mac  · not held", " ⣷ Fan 1  Mac"]);
    }
    assert!(strip_lines(&draw(&app, 24, 24)).is_empty());
    assert!(!app.spin_drawn());
}

#[test]
fn the_fullest_curve_page_is_whole_under_the_strip() {
    let mut app = with_control(app(), vec![(0, FanControl::System)], None);
    press(&mut app, KeyCode::Char('3'));
    let points = (0..8).map(|i| anemo_core::curve::Point::new(40.0 + f64::from(i) * 9.0, f64::from(i) / 7.0)).collect();
    app.curves.fan_mut(0).curve = anemo_core::curve::Curve::new(points).unwrap();
    app.curves.fan_mut(0).follow = true;
    app.curves_problem = Some("curves.toml: not read".into());
    // On 80×24, and at the least height the strip shows at.
    for height in [24, 22] {
        let screen = draw(&app, 80, height);
        assert_eq!(strip_lines(&screen).len(), 2, "{screen}");
        assert_shows(
            &screen,
            &[
                " 1,350–5,349 rpm",
                " curves file not used: see below",
                " not following · Enter follows it",
                " followed as anemo starts",
                " now 87.8°",
                "(hottest CPU/GPU, 5 s average)",
                "   #     °C   place      rpm",
                "▸ 1     40      0%    1,350",
                "   8    103    100%    5,349",
                " Fan 0 curve ",
                "110°",
                " curves.toml: not read",
            ],
        );
        // The panels close below their last line.
        assert!(screen.lines().nth(usize::from(height) - 2).unwrap().ends_with('╯'), "{screen}");
    }
}

#[test]
fn the_sensors_scroll_to_the_last_one_under_the_strip() {
    let mut app = app();
    press(&mut app, KeyCode::Char('2'));
    draw(&app, 40, 16);
    press(&mut app, KeyCode::Char('G'));
    let screen = draw(&app, 40, 16);
    assert_eq!(strip_lines(&screen).len(), 2, "{screen}");
    assert_shows(&screen, &["TaXX"]);
}

#[test]
fn the_strip_turns_without_a_nerd_font_and_shows_its_mode_icon_with_one() {
    let mut app = app();
    press(&mut app, KeyCode::Char('2'));
    app.icons = Icons::NONE;
    assert_eq!(strip_lines(&draw(&app, 80, 24))[0], " ⣷ Fan 0  1,349 rpm   Mac");
    app.icons = Icons::NERD;
    assert_eq!(strip_lines(&draw(&app, 80, 24))[0], " ⣷ Fan 0  1,349 rpm   \u{F0035} Mac");
}

#[test]
fn the_fans_keep_turning_beside_the_help_and_rest_under_it() {
    let mut app = app();
    app.advance_spin(Instant::now());
    press(&mut app, KeyCode::Char('?'));
    // At 140×45 the help sits mid-screen and the drawings stay in view: they go on turning.
    let screen = draw(&app, 140, 45);
    assert!(fan_drawing(&screen) > 100, "{screen}");
    assert!(app.spin_drawn());
    // At 60×20 the help covers them both: nothing turning is in view.
    press(&mut app, KeyCode::Char('?'));
    draw(&app, 60, 20);
    assert!(app.spin_drawn(), "no drawings at 60×20 to cover");
    press(&mut app, KeyCode::Char('?'));
    let screen = draw(&app, 60, 20);
    assert_eq!(braille_in(&screen, 0..20, 0..28), 0, "{screen}");
    assert!(!app.spin_drawn());
    press(&mut app, KeyCode::Char('?'));
    draw(&app, 60, 20);
    assert!(app.spin_drawn());
}

/// The style of each cell of a drawing `cols`×`rows` at `x`, `y`, after checking the screen shows
/// the drawing `turn` there, by its part.
fn drawing_styles(buffer: &Buffer, x: u16, y: u16, cols: u16, rows: u16, turn: f64) -> Vec<(Part, Color)> {
    let mut out = Vec::new();
    for (r, row) in art(usize::from(cols), usize::from(rows), turn).iter().enumerate() {
        for (c, dots) in row.iter().enumerate() {
            let cell = buffer.cell((x + c as u16, y + r as u16)).unwrap();
            assert_eq!(cell.symbol(), dots.symbol().to_string(), "the drawing is not at {x},{y}");
            if let Some(part) = dots.part() {
                out.push((part, cell.fg));
            }
        }
    }
    out
}

/// Where the two drawings lie at 140×45: the box round the braille in each half of the fans
/// panel (the ring meets all four sides of a drawing).
fn drawing_rects(buffer: &Buffer) -> Vec<(u16, u16, u16, u16)> {
    [(1u16, 23u16), (23, 45)]
        .into_iter()
        .map(|(x0, x1)| {
            let cells: Vec<(u16, u16)> = (2..17u16)
                .flat_map(|y| (x0..x1).map(move |x| (x, y)))
                .filter(|&(x, y)| buffer.cell((x, y)).unwrap().symbol().chars().next().is_some_and(is_braille))
                .collect();
            let (left, right) = (cells.iter().map(|c| c.0).min().unwrap(), cells.iter().map(|c| c.0).max().unwrap());
            let (top, bottom) = (cells.iter().map(|c| c.1).min().unwrap(), cells.iter().map(|c| c.1).max().unwrap());
            (left, top, right - left + 1, bottom - top + 1)
        })
        .collect()
}

pub(super) fn draw_buffer(app: &App, width: u16, height: u16) -> Buffer {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal.draw(|frame| render(frame, app)).unwrap();
    terminal.backend().buffer().clone()
}

#[test]
fn the_blades_take_their_fans_colour_and_the_ring_and_hub_keep_theirs() {
    let mut app = app();
    let theme = Theme::new(Depth::TrueColor);
    let fg = |style: ratatui::style::Style| style.fg.unwrap();
    let t0 = Instant::now();
    for step in 0..8u32 {
        app.advance_spin(t0 + FRAME * step);
        let buffer = draw_buffer(&app, 140, 45);
        for (i, (x, y, cols, rows)) in drawing_rects(&buffer).into_iter().enumerate() {
            let fan = &app.snapshot().unwrap().fans[i];
            let blade = theme.fan_level(fan.fraction().unwrap());
            let mut parts = Vec::new();
            for (part, colour) in drawing_styles(&buffer, x, y, cols, rows, app.spin.turn(fan.index)) {
                let wanted = match part {
                    Part::Ring => fg(theme.border()),
                    Part::Hub => fg(theme.text()),
                    Part::Blade => blade,
                };
                assert_eq!(colour, wanted, "fan {i}, step {step}: a {part:?} cell");
                parts.push(part);
            }
            assert!(parts.contains(&Part::Ring) && parts.contains(&Part::Hub) && parts.contains(&Part::Blade));
        }
    }
}

#[test]
fn a_stopped_fan_is_drawn_dim_throughout() {
    let smc = FakeSmc::m3_pro();
    smc.set_flt("F0Ac", 0.0);
    smc.set_flt("F1Ac", 0.0);
    let mut app = app_from(smc, &[Duration::ZERO]);
    app.advance_spin(Instant::now());
    let buffer = draw_buffer(&app, 140, 45);
    let dim = Theme::new(Depth::TrueColor).dim().fg.unwrap();
    for (i, (x, y, cols, rows)) in drawing_rects(&buffer).into_iter().enumerate() {
        let i = i as u8;
        let styles = drawing_styles(&buffer, x, y, cols, rows, app.spin.turn(i));
        assert!(!styles.is_empty());
        for (part, colour) in styles {
            assert_eq!(colour, dim, "fan {i}: a {part:?} cell is not dim");
        }
    }
}

/// An app that may control the fans (as with root), both with the system.
fn root_app() -> App {
    let mut app = app();
    let fans = vec![(0, FanControl::System), (1, FanControl::System)];
    app.set_control(Ok(ControlStatus { fans, guard: None, unlock_not_back: false, ..ControlStatus::default() }), false);
    app
}

fn mouse(kind: MouseEventKind, column: u16, row: u16) -> MouseEvent {
    MouseEvent { kind, column, row, modifiers: KeyModifiers::NONE }
}

pub(super) fn down(column: u16, row: u16) -> MouseEvent {
    mouse(MouseEventKind::Down(MouseButton::Left), column, row)
}

pub(super) fn drag(column: u16, row: u16) -> MouseEvent {
    mouse(MouseEventKind::Drag(MouseButton::Left), column, row)
}

pub(super) fn up(column: u16, row: u16) -> MouseEvent {
    mouse(MouseEventKind::Up(MouseButton::Left), column, row)
}

/// The bar of what `slides` moves, as the last frame drew it.
pub(super) fn bar(app: &App, slides: Slides) -> Rect {
    app.sliders().into_iter().find(|s| s.slides == slides).unwrap_or_else(|| panic!("no bar for {slides:?}")).bar
}

const FAN0: Slides = Slides::Fan { position: 0, index: 0 };
const FAN1: Slides = Slides::Fan { position: 1, index: 1 };

#[test]
fn the_overview_has_a_line_for_the_fans_together() {
    let screen = draw(&app(), 140, 45);
    assert_shows(&screen, &[" All ", " Mac  Fixed  Curve  · 1,458–5,349"]);
}

#[test]
fn dragging_a_fans_bar_holds_it_where_the_pointer_is() {
    let mut app = root_app();
    draw(&app, 140, 45);
    let b = bar(&app, FAN0);
    assert_eq!(app.on_mouse(down(b.x + 4, b.y)), None, "a press alone asks for nothing");
    assert_eq!(app.on_mouse(drag(b.x, b.y)), Some(Request::Hold { fan: 0, rpm: 1350.0 }));
    assert_eq!(app.on_mouse(drag(b.right() - 1, b.y + 3)), Some(Request::Hold { fan: 0, rpm: 5349.0 }), "any row");
    assert_eq!(app.on_mouse(drag(b.right() + 20, b.y)), None, "past the end is the end, asked once");
    let middle = app.on_mouse(drag(b.x + b.width / 2, b.y));
    assert!(matches!(middle, Some(Request::Hold { fan: 0, rpm }) if (3000.0..3700.0).contains(&rpm)), "{middle:?}");
    assert_eq!(app.on_mouse(up(b.x, b.y)), None);
    assert_eq!(app.on_mouse(drag(b.x, b.y)), None, "the button is up");
}

#[test]
fn a_press_on_a_fans_name_picks_it_and_asks_for_nothing() {
    let mut app = root_app();
    draw(&app, 140, 45);
    let b = bar(&app, FAN1);
    assert_eq!(app.on_mouse(down(2, b.y + 1)), None);
    assert_eq!(app.selected, 1);
    assert!(!app.together);
    assert_eq!(app.on_mouse(drag(b.x + 3, b.y)), None, "no bar was pressed");
}

#[test]
fn the_together_bar_holds_every_fan_within_the_range_they_share() {
    let mut app = root_app();
    draw(&app, 140, 45);
    let b = bar(&app, Slides::All);
    assert_eq!(app.on_mouse(down(b.x + 3, b.y)), None);
    assert!(app.together);
    assert_eq!(app.on_mouse(drag(b.right() - 1, b.y)), Some(Request::HoldAll { rpm: 5349.0 }));
    assert_eq!(app.on_mouse(drag(b.x, b.y)), Some(Request::HoldAll { rpm: 1458.0 }));
}

#[test]
fn a_bar_shows_its_handle_where_it_is_dragged() {
    let mut app = root_app();
    draw(&app, 140, 45);
    let b = bar(&app, FAN0);
    app.on_mouse(down(b.x + 3, b.y));
    app.on_mouse(drag(b.x + 10, b.y));
    let screen = draw(&app, 140, 45);
    let row: String = screen.lines().nth(usize::from(b.y)).unwrap().chars().collect();
    assert_eq!(row.chars().position(|c| c == '┃'), Some(usize::from(b.x + 10)), "{row}");
}

#[test]
fn the_mouse_asks_for_nothing_when_anemo_only_reads() {
    let mut app = app();
    draw(&app, 140, 45);
    let b = bar(&app, FAN0);
    assert_eq!(app.on_mouse(down(b.x + 5, b.y)), None);
    assert_eq!(app.notice.as_deref(), Some(ReadOnly::View.words()));
    assert_eq!(app.on_mouse(drag(b.x + 9, b.y)), None);
    let screen = draw(&app, 140, 45);
    assert_hides(&screen, &["┃"]);
}

#[test]
fn the_mouse_does_nothing_off_the_overview_under_the_help_or_turned_off() {
    let mut app = root_app();
    draw(&app, 140, 45);
    let b = bar(&app, FAN0);
    press(&mut app, KeyCode::Char('?'));
    assert_eq!(app.on_mouse(down(b.x, b.y)), None);
    press(&mut app, KeyCode::Char('?'));
    press(&mut app, KeyCode::Char('2'));
    assert_eq!(app.on_mouse(down(b.x, b.y)), None);
    press(&mut app, KeyCode::Char('1'));
    press(&mut app, KeyCode::Char('m'));
    assert!(!app.mouse);
    assert_eq!(app.notice.as_deref(), Some(MOUSE_OFF));
    assert_eq!(app.on_mouse(down(b.x, b.y)), None);
    press(&mut app, KeyCode::Char('m'));
    assert_eq!(app.notice.as_deref(), Some(MOUSE_ON));
    app.on_mouse(down(b.x, b.y));
    assert!(app.on_mouse(drag(b.x + 5, b.y)).is_some());
}

#[test]
fn turning_the_mouse_off_ends_a_drag() {
    let mut app = root_app();
    draw(&app, 140, 45);
    let b = bar(&app, FAN0);
    app.on_mouse(down(b.x, b.y));
    assert!(app.on_mouse(drag(b.x + 3, b.y)).is_some());
    press(&mut app, KeyCode::Char('m'));
    press(&mut app, KeyCode::Char('m'));
    assert_eq!(app.on_mouse(drag(b.x + 8, b.y)), None);
}

#[test]
fn the_keys_reach_the_fans_together_below_the_last_fan() {
    let mut app = root_app();
    press(&mut app, KeyCode::Char('j'));
    press(&mut app, KeyCode::Char('j'));
    assert!(app.together);
    let screen = draw(&app, 140, 45);
    assert_shows(&screen, &["▸All"]);
    // The fans' own lines are not marked.
    let rows: Vec<&str> = screen.lines().collect();
    assert!(rows[2].starts_with("│ Fan 0") && rows[4].starts_with("│ Fan 1"), "{screen}");
    // The drawings both carry the mark.
    let names = drawing_names(&screen);
    assert!(names[0].starts_with("▸Fan 0") && names[0].ends_with("▸Fan 1"), "{names:?}");
    assert_eq!(app.on_key(KeyEvent::new(KeyCode::Char('+'), KeyModifiers::NONE)), Some(Request::StepAll { by: 100.0 }));
    assert_eq!(app.on_key(KeyEvent::new(KeyCode::PageDown, KeyModifiers::NONE)), Some(Request::StepAll { by: -500.0 }));
    assert_eq!(
        app.on_key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE)),
        Some(Request::HoldAll { rpm: 5349.0 })
    );
    assert_eq!(app.on_key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE)), Some(Request::ReleaseAll));
    press(&mut app, KeyCode::Char('j'));
    assert!(app.together, "nothing below");
    press(&mut app, KeyCode::Char('k'));
    assert!(!app.together);
    assert_eq!(app.selected, 1);
}

#[test]
fn moving_the_fans_together_stops_their_curves_as_anemo_starts() {
    let mut app = root_app();
    app.curves.fan_mut(0).follow = true;
    app.curves.fan_mut(1).follow = true;
    app.together = true;
    assert!(app.on_key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE)).is_some());
    assert!(!app.curves.fan(0).follow && !app.curves.fan(1).follow);
}

#[test]
fn a_single_fan_has_no_line_for_the_fans_together() {
    let smc = FakeSmc::m3_pro();
    smc.remove("F0Ac");
    let mut app = app_from(smc, &[Duration::ZERO]);
    let screen = draw(&app, 140, 45);
    assert_hides(&screen, &[" All ", "together"]);
    press(&mut app, KeyCode::Char('j'));
    assert!(!app.together);
}

#[test]
fn a_click_that_only_brings_the_pane_forward_sets_no_fan() {
    let mut app = root_app();
    app.curves.fan_mut(0).follow = true;
    draw(&app, 140, 45);
    let b = bar(&app, FAN0);
    assert_eq!(app.on_mouse(down(b.x + 6, b.y)), None);
    assert_eq!(app.on_mouse(up(b.x + 6, b.y)), None);
    assert!(app.curves.fan(0).follow, "its curve is still followed as anemo starts");
    assert_hides(&draw(&app, 140, 45), &["┃"]);
}

#[test]
fn dragging_a_bar_stops_its_fans_curves_as_anemo_starts() {
    let mut app = root_app();
    app.curves.fan_mut(0).follow = true;
    app.curves.fan_mut(1).follow = true;
    draw(&app, 140, 45);
    let b = bar(&app, FAN0);
    app.on_mouse(down(b.x, b.y));
    assert!(app.on_mouse(drag(b.x + 4, b.y)).is_some());
    assert!(!app.curves.fan(0).follow && app.curves.fan(1).follow);
    app.on_mouse(up(b.x + 4, b.y));
    let all = bar(&app, Slides::All);
    app.on_mouse(down(all.x, all.y));
    assert!(app.on_mouse(drag(all.x + 4, all.y)).is_some());
    assert!(!app.curves.fan(1).follow);
}

#[test]
fn a_press_on_a_fan_after_the_together_line_picks_that_fan() {
    let mut app = root_app();
    draw(&app, 140, 45);
    let all = bar(&app, Slides::All);
    app.on_mouse(down(all.x, all.y));
    assert!(app.together);
    let b = bar(&app, FAN1);
    app.on_mouse(down(2, b.y));
    assert!(!app.together);
    assert_eq!(
        app.on_key(KeyEvent::new(KeyCode::Char('+'), KeyModifiers::NONE)),
        Some(Request::Step { fan: 1, by: 100.0 })
    );
}

#[test]
fn a_key_ends_a_drag_and_its_handle() {
    let mut app = root_app();
    draw(&app, 140, 45);
    let b = bar(&app, FAN0);
    app.on_mouse(down(b.x, b.y));
    app.on_mouse(drag(b.x + 6, b.y));
    press(&mut app, KeyCode::Char('w'));
    assert_hides(&draw(&app, 140, 45), &["┃"]);
    assert_eq!(app.on_mouse(drag(b.x + 9, b.y)), None);
}

#[test]
fn the_wheel_scrolls_the_sensors_and_picks_fans_but_leaves_curves_alone() {
    let mut app = app();
    let wheel = |app: &mut App, kind| app.on_mouse(mouse(kind, 50, 10));
    press(&mut app, KeyCode::Char('2'));
    // Short enough that the fake's few sensors scroll.
    draw(&app, 140, 8);
    wheel(&mut app, MouseEventKind::ScrollDown);
    wheel(&mut app, MouseEventKind::ScrollDown);
    assert_eq!(app.scroll, 2);
    wheel(&mut app, MouseEventKind::ScrollUp);
    assert_eq!(app.scroll, 1);
    press(&mut app, KeyCode::Char('1'));
    draw(&app, 140, 45);
    wheel(&mut app, MouseEventKind::ScrollDown);
    assert_eq!(app.selected, 1);
    press(&mut app, KeyCode::Char('3'));
    let before = app.curves.fan(1).curve;
    assert_eq!(wheel(&mut app, MouseEventKind::ScrollUp), None);
    assert_eq!(app.curves.fan(1).curve, before, "the wheel moved a point");
    press(&mut app, KeyCode::Char('1'));
    press(&mut app, KeyCode::Char('m'));
    wheel(&mut app, MouseEventKind::ScrollUp);
    assert_eq!(app.selected, 1, "the mouse is off");
}

#[test]
fn the_together_line_keeps_its_target_on_a_narrow_screen() {
    let smc = FakeSmc::m3_pro();
    smc.set_u8("F0Md", 1);
    smc.set_u8("F1Md", 1);
    let mut app = app_from(smc, &[Duration::ZERO]);
    let fans = vec![(0, FanControl::Held { target: 2000.0 }), (1, FanControl::Held { target: 2000.0 })];
    app.set_control(Ok(ControlStatus { fans, guard: None, unlock_not_back: false, ..ControlStatus::default() }), false);
    let screen = draw(&app, 80, 24);
    let all = screen.lines().nth(usize::from(words_row(&app, Slides::All))).unwrap().to_owned();
    assert!(all.contains("→ 2,000"), "{all}");
}

#[test]
fn the_sensors_page_says_what_m_did() {
    let mut app = app();
    press(&mut app, KeyCode::Char('2'));
    assert_shows(&draw(&app, 140, 45), &["j/k scroll"]);
    press(&mut app, KeyCode::Char('m'));
    assert_shows(&draw(&app, 140, 45), &[MOUSE_OFF]);
}

#[test]
fn the_sensors_page_gives_each_group_room() {
    let mut app = app();
    press(&mut app, KeyCode::Char('2'));
    let screen = draw(&app, 140, 45);
    let rows: Vec<&str> = screen.lines().collect();
    let heading = rows.iter().position(|r| r.contains("CPU · E cores")).unwrap();
    // A blank line before each group but the first, a space inside the border, a rule to the edge.
    assert!(rows[heading - 1].trim_matches(|c| c == '│' || c == ' ').is_empty(), "{screen}");
    assert!(rows[heading].starts_with("│ CPU · E cores"), "{}", rows[heading]);
    assert!(rows[heading].trim_end_matches('│').trim_end().ends_with('─'), "{}", rows[heading]);
    // Cells stand apart.
    let cells = rows.iter().find(|r| r.contains("Tp0a")).unwrap();
    assert!(cells.contains("°   Tp0"), "{cells}");
}

#[test]
fn with_icons_the_pages_panels_groups_and_states_carry_them() {
    let mut app = app();
    app.icons = Icons::NERD;
    let screen = draw(&app, 140, 45);
    assert_shows(
        &screen,
        &[
            "\u{F056E} Overview",
            "\u{F050F} Sensors",
            "\u{F0C50} Curve",
            "\u{F0035} Mac15,7",
            "\u{F0210} Fans",
            "\u{F0035} Mac",
            "\u{F050F} Temperatures",
            "\u{F0EE0} CPU · P cores",
            "\u{F07B1} Fan rpm",
            "\u{F0E03} Hottest °C",
            "\u{F0341} read-only",
        ],
    );
    press(&mut app, KeyCode::Char('2'));
    assert_shows(&draw(&app, 140, 45), &["\u{F050F} Sensors · 12", "\u{F02CA} SSD · 1 sensor"]);
    press(&mut app, KeyCode::Char('m'));
    assert_eq!(app.notice.as_deref(), Some(format!("\u{F037D} {MOUSE_OFF}").as_str()));
}

#[test]
fn without_icons_nothing_from_the_icon_font_is_drawn() {
    let mut app = app();
    for page in ['1', '2', '3'] {
        press(&mut app, KeyCode::Char(page));
        let screen = draw(&app, 140, 45);
        assert!(!screen.chars().any(|c| ('\u{F0000}'..='\u{F1AF0}').contains(&c)), "page {page}:\n{screen}");
    }
}

#[test]
fn with_icons_each_fan_state_carries_its_own() {
    let smc = FakeSmc::m3_pro();
    smc.set_u8("F0Md", 1);
    smc.set_u8("F1Md", 1);
    let mut held = app_from(smc, &[Duration::ZERO]);
    held.icons = Icons::NERD;
    let held = with_control(
        held,
        vec![(0, FanControl::Held { target: 2000.0 }), (1, FanControl::Following { target: 2100.0 })],
        None,
    );
    assert_shows(&draw(&held, 140, 45), &["\u{F033E} Fixed", "\u{F0C50} Curve"]);

    let mut taking = app();
    taking.icons = Icons::NERD;
    // Fan 1 held by anemo but reading automatic: the system took it back, anemo takes it again.
    let taking = with_control(
        taking,
        vec![(0, FanControl::Taking { target: 2000.0 }), (1, FanControl::Held { target: 2000.0 })],
        None,
    );
    assert_shows(&draw(&taking, 140, 45), &["\u{F033E} Fixed", "taking…"]);

    let mut not_back = app();
    not_back.icons = Icons::NERD;
    let not_back = with_control(not_back, vec![(0, FanControl::NotBack)], None);
    assert_shows(&draw(&not_back, 140, 45), &["\u{F0026} NOT BACK", "\u{F0026} fan 0 did not go back"]);

    let mut hot = app();
    hot.icons = Icons::NERD;
    let hot = with_control(hot, vec![(0, FanControl::Held { target: 5349.0 })], Some(Guard::Hot(96.5)));
    assert_shows(&draw(&hot, 140, 45), &["\u{F0238} 96.5° reached"]);
}

#[test]
fn with_icons_the_read_only_notice_keeps_its_icon() {
    let mut app = app();
    app.icons = Icons::NERD;
    press(&mut app, KeyCode::Char('+'));
    assert_eq!(app.notice.as_deref(), Some(format!("\u{F0341} {}", ReadOnly::View.words()).as_str()));
}

#[test]
fn with_icons_80_columns_cut_nothing_in_half() {
    let mut app = with_control(app(), vec![(0, FanControl::System), (1, FanControl::System)], None);
    app.icons = Icons::NERD;
    // The header shows the machine whole, or not at all.
    for (interval, window_presses) in [(1.0, 0), (1.0, 1), (2.5, 0), (0.25, 0)] {
        let mut app = App::new(machine(), Duration::from_secs_f64(interval), Theme::new(Depth::TrueColor));
        app.icons = Icons::NERD;
        for _ in 0..window_presses {
            press(&mut app, KeyCode::Char('w'));
        }
        let header = draw(&app, 80, 24).lines().next().unwrap().to_owned();
        assert!(header.contains("Mac15,7 · Apple M3 Pro") || !header.contains('M'), "{header}");
        assert!(!header.contains("\u{F0035} every"), "{header}");
    }
    // The curve page's legend keeps its last entry.
    press(&mut app, KeyCode::Char('3'));
    assert_shows(&draw(&app, 80, 24), &["│ now"]);
}

/// The row of the screen that shows `slides`' mode words.
fn words_row(app: &App, slides: Slides) -> u16 {
    app.choices().iter().find(|c| c.slides == slides).unwrap().area.y
}

/// What a mode word reads on screen and how it is drawn.
fn word_on(buffer: &Buffer, app: &App, slides: Slides, mode: Mode) -> (String, ratatui::style::Style) {
    let c = app.choices().into_iter().find(|c| c.slides == slides && c.mode == mode).unwrap();
    let text: String =
        (c.area.x..c.area.right()).map(|x| buffer.cell((x, c.area.y)).unwrap().symbol().to_owned()).collect();
    (text, buffer.cell((c.area.x + 1, c.area.y)).unwrap().style())
}

#[test]
fn each_fan_shows_mac_fixed_and_curve_with_the_one_it_runs_in_lit() {
    let smc = FakeSmc::m3_pro();
    smc.set_u8("F1Md", 1);
    let app = with_control(
        app_from(smc, &[Duration::ZERO]),
        vec![(0, FanControl::System), (1, FanControl::Held { target: 2000.0 })],
        None,
    );
    let buffer = draw_buffer(&app, 140, 45);
    let badge = Theme::new(Depth::TrueColor).badge();
    let (mac, mac_style) = word_on(&buffer, &app, FAN0, Mode::Mac);
    assert_eq!(mac, " Mac ");
    assert_eq!(mac_style.bg, badge.bg, "Mac is fan 0's");
    let (fixed, fixed_style) = word_on(&buffer, &app, FAN0, Mode::Fixed);
    assert_eq!(fixed, " Fixed ");
    assert_ne!(fixed_style.bg, badge.bg);
    assert_eq!(word_on(&buffer, &app, FAN1, Mode::Fixed).1.bg, badge.bg, "Fixed is fan 1's");
    // Fixed shows where.
    let row = text(&buffer).lines().nth(usize::from(words_row(&app, FAN1))).unwrap().to_owned();
    assert!(row.contains("→ 2,000"), "{row}");
}

/// Fan 0 held on a Mac that runs none therefore, and fan 1 so; the fans read as they would.
pub(super) fn first_held(fan0: FanControl, fan1: FanControl) -> App {
    let smc = FakeSmc::m3_pro();
    smc.set_u8("Ftst", 1);
    smc.set_u8("F0Md", 1);
    smc.set_u8("F1Md", u8::from(matches!(fan1, FanControl::Following { .. })));
    let mut app = app_from(smc, &[Duration::ZERO]);
    let along = if fan1.owned() { vec![(1, 0)] } else { Vec::new() };
    let fans = vec![(0, fan0), (1, fan1)];
    app.set_control(Ok(ControlStatus { fans, along, unlocked: true, ..ControlStatus::default() }), false);
    app
}

const HELD: FanControl = FanControl::Held { target: 2000.0 };
const ALONG: FanControl = FanControl::Following { target: 1500.0 };

/// The line under a fan's bar.
fn modes_line(app: &App, slides: Slides, width: u16) -> String {
    let screen = draw(app, width, 45);
    let line = screen.lines().nth(usize::from(words_row(app, slides))).unwrap();
    line.split(['│', '\u{2503}']).nth(1).unwrap().trim().to_owned()
}

#[test]
fn a_fan_that_goes_along_says_with_which_and_is_not_the_macs() {
    let badge = Theme::new(Depth::TrueColor).badge();
    for icons in [Icons::NONE, Icons::NERD] {
        for (width, words) in [
            (140, "· with fan 0"),
            (100, "· with fan 0"),
            (80, if icons == Icons::NONE { "Curve  with fan 0" } else { "Curve  w/ fan 0" }),
        ] {
            let mut app = first_held(HELD, ALONG);
            app.icons = icons;
            let line = modes_line(&app, FAN1, width);
            assert!(line.contains(words), "{width}: {line}");
            let buffer = draw_buffer(&app, width, 45);
            assert_eq!(word_on(&buffer, &app, FAN1, Mode::Curve).1.bg, badge.bg);
            assert_ne!(word_on(&buffer, &app, FAN1, Mode::Mac).1.bg, badge.bg);
            assert!(!modes_line(&app, FAN0, width).contains("with"), "the one asked for");
        }
        // Refused, it is only being taken for up to 15 s, now and again: that comes first.
        let mut taking = first_held(HELD, FanControl::Taking { target: 1500.0 });
        taking.icons = icons;
        for width in [140, 80] {
            let line = modes_line(&taking, FAN1, width);
            assert!(line.ends_with("taking…"), "{width}: {line}");
        }
    }
    let taking = first_held(HELD, FanControl::Taking { target: 1500.0 });
    assert!(modes_line(&taking, FAN1, 140).contains("w/ fan 0 taking…"), "with room for both");
}

#[test]
fn a_fan_nobody_runs_is_said_to_be_at_its_minimum() {
    let failed = FanControl::Failed(ControlError::Timeout);
    let badge = Theme::new(Depth::TrueColor).badge();
    for (fan1, colour) in [(FanControl::System, Theme::manual as fn(&Theme) -> _), (failed, Theme::error)] {
        let app = first_held(HELD, fan1);
        for (width, words) in [(140, "· at its minimum"), (80, "at minimum")] {
            let line = modes_line(&app, FAN1, width);
            assert!(line.contains(words), "{width}: {line}");
            let buffer = draw_buffer(&app, width, 45);
            for mode in Mode::ALL {
                assert_ne!(word_on(&buffer, &app, FAN1, mode).1.bg, badge.bg, "{mode:?} is not what it runs in");
            }
            let c = app.choices().into_iter().find(|c| c.slides == FAN1 && c.mode == Mode::Curve).unwrap();
            let style = buffer.cell((c.area.right() + 3, c.area.y)).unwrap().style();
            assert_eq!(style.fg, colour(&Theme::new(Depth::TrueColor)).fg);
        }
    }
    // A view sees it too, whoever holds the other.
    let mut view = first_held(HELD, FanControl::System);
    view.set_control(Err(ReadOnly::View), false);
    assert!(modes_line(&view, FAN1, 140).contains("at its minimum"));
}

#[test]
fn a_fan_on_its_way_back_is_the_macs_unless_the_unlock_stays() {
    let mut app = first_held(HELD, FanControl::System);
    let status = ControlStatus { fans: vec![(1, FanControl::System)], unlock_not_back: true, ..Default::default() };
    app.set_control(Ok(status), false);
    app.watch_unlock(Instant::now());
    assert!(!modes_line(&app, FAN1, 140).contains("minimum"));
    app.watch_unlock(Instant::now() + UNLOCK_SAID_AFTER);
    assert!(modes_line(&app, FAN1, 140).contains("at its minimum"));
}

#[test]
fn the_strip_and_the_curve_page_say_with_which_fan_one_goes() {
    let following = FanControl::Following { target: 2000.0 };
    let mut app = first_held(following, ALONG);
    app.advance_spin(Instant::now());
    let first = " ⣷ Fan 0  1,349 rpm   Curve";
    for page in ['2', '3'] {
        press(&mut app, KeyCode::Char(page));
        let strip = |app: &App, width| strip_lines(&draw(app, width, 24)).iter().map(|l| l.to_string()).collect();
        let lines: Vec<String> = strip(&app, 80);
        assert_eq!(lines, [first, " ⣷ Fan 1  1,495 rpm   Curve  · with fan 0"]);
        let lines: Vec<String> = strip(&app, 44);
        assert_eq!(lines, [first, " ⣷ Fan 1  1,495 rpm   Curve  · with fan 0"]);
        if page == '3' {
            // The curve page goes no narrower.
            continue;
        }
        // Narrower: which one goes first, then the speeds. How it runs is never cut.
        let lines: Vec<String> = strip(&app, 41);
        assert_eq!(lines, [first, " ⣷ Fan 1  1,495 rpm   Curve  · with fan 0"]);
        for width in [40, 29] {
            let lines: Vec<String> = strip(&app, width);
            assert_eq!(lines, [first, " ⣷ Fan 1  1,495 rpm   Curve"], "{width}");
        }
        let lines: Vec<String> = strip(&app, 27);
        assert_eq!(lines, [" ⣷ Fan 0  Curve", " ⣷ Fan 1  Curve"]);
    }
    press(&mut app, KeyCode::Char(']'));
    assert_shows(&draw(&app, 140, 45), &["along with fan 0 · at 1,500 rpm"]);
    let mut parked = first_held(HELD, FanControl::System);
    parked.advance_spin(Instant::now());
    press(&mut parked, KeyCode::Char('3'));
    press(&mut parked, KeyCode::Char(']'));
    assert_shows(&draw(&parked, 140, 45), &["Fan 1  1,495 rpm  at its minimum", "at its minimum · Enter follows it"]);
}

#[test]
fn the_mouse_on_mac_explains_a_fan_that_goes_along_and_curve_asks_for_it() {
    let mut app = first_held(HELD, ALONG);
    draw(&app, 140, 45);
    assert_eq!(click(&mut app, FAN1, Mode::Mac), Some(Request::Release { fan: 1 }));
    draw(&app, 140, 45);
    assert_shows(&draw(&app, 80, 45), &["fan 1 goes with fan 0: the Mac runs none until fan 0 is given back too"]);
    assert!(!app.curves.fan(1).follow);
    assert!(matches!(click(&mut app, FAN1, Mode::Curve), Some(Request::Follow { fan: 1, .. })));
    // The line of all of them: on a curve, but one of them only along with the other.
    let mut app = first_held(FanControl::Following { target: 2000.0 }, ALONG);
    let buffer = draw_buffer(&app, 140, 45);
    let badge = Theme::new(Depth::TrueColor).badge();
    assert_eq!(word_on(&buffer, &app, Slides::All, Mode::Curve).1.bg, badge.bg);
    let all = click(&mut app, Slides::All, Mode::Curve);
    assert!(matches!(&all, Some(Request::FollowAll { curves }) if curves.len() == 2), "{all:?}");
    let mut app = first_held(HELD, ALONG);
    assert!(modes_line(&app, Slides::All, 140).contains("mixed"));
    assert_eq!(click(&mut app, Slides::All, Mode::Mac), Some(Request::ReleaseAll));
    assert_eq!(app.notice, None);
}

/// A press on a mode word, let go there.
fn click(app: &mut App, slides: Slides, mode: Mode) -> Option<Request> {
    let c = app.choices().into_iter().find(|c| c.slides == slides && c.mode == mode).unwrap();
    assert_eq!(app.on_mouse(down(c.area.x + 1, c.area.y)), None);
    app.on_mouse(up(c.area.x + 1, c.area.y))
}

#[test]
fn a_mode_word_is_a_button() {
    let mut app = root_app();
    draw(&app, 140, 45);
    let at = |app: &App, slides, mode| {
        let c = app.choices().into_iter().find(|c| c.slides == slides && c.mode == mode).unwrap();
        down(c.area.x + 1, c.area.y)
    };
    // Pressed and let go on the word.
    let press_word = |app: &mut App, slides, mode| {
        let event = at(app, slides, mode);
        assert_eq!(app.on_mouse(event), None, "a press alone picks nothing");
        app.on_mouse(up(event.column, event.row))
    };
    assert_eq!(press_word(&mut app, FAN1, Mode::Fixed), Some(Request::Step { fan: 1, by: 0.0 }));
    assert_eq!(app.selected, 1, "the press picks the fan too");
    let curve = press_word(&mut app, FAN0, Mode::Curve);
    assert!(matches!(curve, Some(Request::Follow { fan: 0, .. })), "{curve:?}");
    assert!(app.curves.fan(0).follow, "Curve is followed as anemo starts too");
    assert_eq!(press_word(&mut app, FAN0, Mode::Mac), Some(Request::Release { fan: 0 }));
    assert!(!app.curves.fan(0).follow);
    // The fans together.
    assert_eq!(press_word(&mut app, Slides::All, Mode::Mac), Some(Request::ReleaseAll));
    assert!(app.together);
    assert_eq!(press_word(&mut app, Slides::All, Mode::Fixed), Some(Request::FixAll));
    let all = press_word(&mut app, Slides::All, Mode::Curve);
    assert!(matches!(&all, Some(Request::FollowAll { curves }) if curves.len() == 2), "{all:?}");
    assert!(app.curves.fan(0).follow && app.curves.fan(1).follow);
}

#[test]
fn space_goes_round_mac_fixed_and_curve() {
    let smc = std::sync::Arc::new(FakeSmc::m3_pro());
    let mut sampler = Sampler::discover(smc.clone()).unwrap();
    let mut app = App::new(machine(), Duration::from_secs(1), Theme::new(Depth::TrueColor));
    app.on_snapshot(sampler.sample(Instant::now()), 0);
    let status = |app: &mut App, fan0: FanControl| {
        app.set_control(
            Ok(ControlStatus {
                fans: vec![(0, fan0), (1, FanControl::System)],
                guard: None,
                unlock_not_back: false,
                ..ControlStatus::default()
            }),
            false,
        );
    };
    let space = |app: &mut App| app.on_key(KeyEvent::new(KeyCode::Char(' '), KeyModifiers::NONE));
    status(&mut app, FanControl::System);
    assert_eq!(space(&mut app), Some(Request::Step { fan: 0, by: 0.0 }), "Mac, then Fixed");
    smc.set_u8("F0Md", 1);
    app.on_snapshot(sampler.sample(Instant::now()), 0);
    status(&mut app, FanControl::Held { target: 2000.0 });
    assert!(matches!(space(&mut app), Some(Request::Follow { fan: 0, .. })), "Fixed, then Curve");
    status(&mut app, FanControl::Following { target: 2000.0 });
    assert_eq!(space(&mut app), Some(Request::Release { fan: 0 }), "Curve, then Mac");
    // On the line below the fans: both.
    app.together = true;
    status(&mut app, FanControl::System);
    smc.set_u8("F0Md", 0);
    app.on_snapshot(sampler.sample(Instant::now()), 0);
    assert_eq!(space(&mut app), Some(Request::FixAll));
}

#[test]
fn picking_a_mode_while_anemo_only_reads_says_so() {
    let mut app = app();
    draw(&app, 140, 45);
    let c = app.choices().into_iter().find(|c| c.slides == FAN0 && c.mode == Mode::Fixed).unwrap();
    assert_eq!(app.on_mouse(down(c.area.x, c.area.y)), None);
    assert_eq!(app.on_mouse(up(c.area.x, c.area.y)), None);
    assert_eq!(app.notice.as_deref(), Some(ReadOnly::View.words()));
    assert_eq!(app.on_key(KeyEvent::new(KeyCode::Char(' '), KeyModifiers::NONE)), None);
}

#[test]
fn a_fan_another_app_holds_has_no_mode_to_pick() {
    let smc = FakeSmc::m3_pro();
    smc.set_u8("F0Md", 1);
    let app =
        with_control(app_from(smc, &[Duration::ZERO]), vec![(0, FanControl::System), (1, FanControl::System)], None);
    let screen = draw(&app, 140, 45);
    assert_shows(&screen, &["held elsewhere"]);
    assert!(app.choices().iter().all(|c| c.slides != FAN0));
}

#[test]
fn the_together_line_lights_what_every_fan_runs_in_or_none() {
    let mut app = root_app();
    draw(&app, 140, 45);
    let row = |app: &App| {
        let screen = draw(app, 140, 45);
        screen.lines().nth(usize::from(words_row(app, Slides::All))).unwrap().to_owned()
    };
    let lit = |app: &App, mode| {
        let buffer = draw_buffer(app, 140, 45);
        word_on(&buffer, app, Slides::All, mode).1.bg == Theme::new(Depth::TrueColor).badge().bg
    };
    assert!(lit(&app, Mode::Mac));
    // One fan on its way to Fixed: the line says so.
    let fans = vec![(0, FanControl::Taking { target: 2000.0 }), (1, FanControl::System)];
    app.set_control(Ok(ControlStatus { fans, guard: None, unlock_not_back: false, ..ControlStatus::default() }), false);
    assert!(row(&app).contains("mixed"), "{}", row(&app));
    assert!(!lit(&app, Mode::Mac) && !lit(&app, Mode::Fixed) && !lit(&app, Mode::Curve));
    let fans = vec![(0, FanControl::Taking { target: 2000.0 }), (1, FanControl::Taking { target: 2000.0 })];
    app.set_control(Ok(ControlStatus { fans, guard: None, unlock_not_back: false, ..ControlStatus::default() }), false);
    assert!(row(&app).contains("taking…"), "{}", row(&app));
}

#[test]
fn the_mode_words_fit_80_columns_with_the_target() {
    let smc = FakeSmc::m3_pro();
    smc.set_u8("F0Md", 1);
    let mut app = with_control(
        app_from(smc, &[Duration::ZERO]),
        vec![(0, FanControl::Held { target: 2000.0 }), (1, FanControl::System)],
        None,
    );
    for icons in [Icons::NONE, Icons::NERD] {
        app.icons = icons;
        let screen = draw(&app, 80, 24);
        let row = screen.lines().nth(usize::from(words_row(&app, FAN0))).unwrap().to_owned();
        assert!(row.contains("Fixed") && row.contains("Curve ") && row.contains("→ 2,000"), "{row}");
    }
}

#[test]
fn a_press_on_a_mode_word_let_go_elsewhere_picks_nothing() {
    let mut app = root_app();
    draw(&app, 140, 45);
    let c = app.choices().into_iter().find(|c| c.slides == FAN0 && c.mode == Mode::Fixed).unwrap();
    assert_eq!(app.on_mouse(down(c.area.x, c.area.y)), None);
    assert_eq!(app.on_mouse(up(c.area.x + 30, c.area.y + 5)), None);
    // Nor does a later release anywhere.
    assert_eq!(app.on_mouse(up(c.area.x, c.area.y)), None);
}

#[test]
fn picking_curve_again_leaves_a_fan_on_its_curve_alone() {
    let smc = FakeSmc::m3_pro();
    smc.set_u8("F0Md", 1);
    let mut app = with_control(
        app_from(smc, &[Duration::ZERO]),
        vec![(0, FanControl::Following { target: 3000.0 }), (1, FanControl::System)],
        None,
    );
    assert_eq!(app.choose(FAN0, Mode::Curve), None);
    assert!(matches!(app.choose(FAN1, Mode::Curve), Some(Request::Follow { fan: 1, .. })));
}

#[test]
fn a_fan_on_its_way_lights_where_it_goes_in_the_manual_colour() {
    let theme = Theme::new(Depth::TrueColor);
    let taking = with_control(app(), vec![(0, FanControl::Taking { target: 3000.0 })], None);
    let buffer = draw_buffer(&taking, 140, 45);
    assert_eq!(word_on(&buffer, &taking, FAN0, Mode::Fixed).1.fg, theme.manual().fg);
    assert_eq!(word_on(&buffer, &taking, FAN0, Mode::Curve).1.fg, theme.dim().fg);
    let mut following = with_control(app(), vec![(0, FanControl::Taking { target: 3000.0 })], None);
    following.curves.fan_mut(0).follow = true;
    let buffer = draw_buffer(&following, 140, 45);
    assert_eq!(word_on(&buffer, &following, FAN0, Mode::Curve).1.fg, theme.manual().fg);
    assert_eq!(word_on(&buffer, &following, FAN0, Mode::Fixed).1.fg, theme.dim().fg);
}

#[test]
fn with_icons_each_mode_word_is_where_it_is_drawn() {
    let smc = FakeSmc::m3_pro();
    smc.set_u8("F0Md", 1);
    let mut app = with_control(
        app_from(smc, &[Duration::ZERO]),
        vec![(0, FanControl::Held { target: 2000.0 }), (1, FanControl::System)],
        None,
    );
    app.icons = Icons::NERD;
    for (w, h) in [(80, 24), (140, 45)] {
        let buffer = draw_buffer(&app, w, h);
        assert_eq!(word_on(&buffer, &app, FAN0, Mode::Mac).0, " Mac ");
        assert_eq!(word_on(&buffer, &app, FAN0, Mode::Fixed).0, " \u{F033E} Fixed ");
        assert_eq!(word_on(&buffer, &app, FAN0, Mode::Curve).0, " Curve ");
        assert_eq!(word_on(&buffer, &app, FAN1, Mode::Mac).0, " \u{F0035} Mac ");
        assert_eq!(word_on(&buffer, &app, FAN1, Mode::Fixed).0, " Fixed ");
    }
}

#[test]
fn a_fan_held_elsewhere_is_not_said_to_be_anyones_in_particular() {
    let smc = FakeSmc::m3_pro();
    smc.set_u8("F0Md", 1);
    let mut app = app_from(smc, &[Duration::ZERO]);
    let control = ControlStatus {
        fans: vec![(0, FanControl::System)],
        guard: None,
        unlock_not_back: false,
        ..ControlStatus::default()
    };
    for state in [Err(ReadOnly::View), Err(ReadOnly::OtherAnemo), Ok(control)] {
        let waiting = state == Err(ReadOnly::OtherAnemo);
        let running = match state {
            Ok(_) => "fan 0 held elsewhere · by another app, or anemo 0.2.0 if it runs",
            Err(_) => "fan 0 held elsewhere · another anemo runs and may hold it",
        };
        app.set_control(state, false);
        for (other, words) in [
            (Some(Other::Anemo), running),
            (Some(Other::Nobody), "fan 0 held elsewhere · killed anemo? anemo --restore"),
            (None, "fan 0 held elsewhere: by another app or anemo"),
        ] {
            let nobody = other == Some(Other::Nobody);
            app.other_anemo = other;
            let screen = draw(&app, 80, 45);
            // Another anemo has the lock: that is known, whatever the processes say.
            assert_shows(&screen, &["held elsewhere", if waiting { ReadOnly::OtherAnemo.words() } else { words }]);
            assert!(!screen.contains("another app holds") && !screen.contains("not anemo's"));
            assert_eq!(screen.contains("--restore"), !waiting && nobody);
        }
    }
}

/// A view beside a daemon that has fan 0, with fan 1 the Mac's.
fn beside_the_daemon(daemons: Daemons) -> App {
    let smc = FakeSmc::m3_pro();
    smc.set_u8("F0Md", 1);
    smc.set_flt("F0Tg", 2683.0);
    let mut app = app_from(smc, &[Duration::ZERO]);
    app.other_anemo = Some(Other::Daemon(daemons));
    app
}

#[test]
fn a_fan_the_daemon_has_is_on_its_curve_and_no_trouble() {
    let badge = Theme::new(Depth::TrueColor).badge();
    let app = beside_the_daemon(Daemons { follows: vec![0], ..Daemons::default() });
    let screen = draw(&app, 140, 45);
    assert_shows(&screen, &["· by the daemon", ReadOnly::View.words()]);
    assert_hides(&screen, &["elsewhere"]);
    let buffer = draw_buffer(&app, 140, 45);
    assert_eq!(word_on(&buffer, &app, FAN0, Mode::Curve).1.bg, badge.bg);
    // It is only being taken yet, with every fan unlocked for that.
    let smc = FakeSmc::m3_pro();
    smc.set_u8("Ftst", 1);
    let mut taking = app_from(smc, &[Duration::ZERO]);
    taking.other_anemo = app.other_anemo.clone();
    assert!(modes_line(&taking, FAN0, 140).contains("taking…"));
    assert!(modes_line(&taking, FAN1, 140).contains("at its minimum"), "which it does not have");
}

#[test]
fn what_goes_wrong_with_the_daemons_fans_is_said() {
    let hot = beside_the_daemon(Daemons { follows: vec![0], hot: true, ..Daemons::default() });
    assert_shows(&draw(&hot, 80, 45), &["too hot: the anemo daemon has the fans at max"]);
    let stuck = beside_the_daemon(Daemons { stuck: vec![0], ..Daemons::default() });
    assert_shows(&draw(&stuck, 80, 45), &["NOT BACK", "fan 0 did not go back · the anemo daemon tries on"]);
}

#[test]
fn where_a_daemon_is_installed_the_words_do_not_send_to_restore() {
    let smc = FakeSmc::m3_pro();
    smc.set_u8("F0Md", 1);
    let mut held = app_from(smc, &[Duration::ZERO]);
    held.other_anemo = Some(Other::Daemon(Daemons { follows: vec![1], ..Daemons::default() }));
    let screen = draw(&held, 80, 45);
    assert_shows(&screen, &["fan 0 held elsewhere · by another app: the anemo daemon leaves it"]);
    assert!(!screen.contains("--restore"));
    let mut stuck = with_control(app(), vec![(0, FanControl::NotBack)], None);
    let mut unlock = app();
    unlock_not_back(&mut unlock, UNLOCK_SAID_AFTER);
    for app in [&mut stuck, &mut unlock] {
        app.daemon = true;
        app.help = true;
        let screen = draw(app, 80, 45);
        assert_shows(&screen, &["did not go back · restart the Mac if it stays", "the anemo daemon hands it back"]);
        assert!(!screen.contains("--restore"), "{screen}");
    }
    stuck.page = Page::Curve;
    stuck.help = false;
    assert_shows(&draw(&stuck, 140, 45), &["NOT BACK: restart the Mac"]);
}
