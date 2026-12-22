use std::time::{Duration, Instant};

use anemo_core::control::{ControlError, ControlStatus, FanControl, Guard, Request};
use anemo_core::smc::fake::FakeSmc;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::buffer::Buffer;

use super::super::tests::{
    app_from, assert_hides, assert_shows, bar, down, drag, draw, draw_buffer, first_held, press, up,
};
use super::*;
use crate::app::{Daemons, Other, Page, ReadOnly, TOO_SMALL, UNLOCK_SAID_AFTER};
use crate::mode::Mode;
use crate::slider::Slides;
use crate::spin::FRAME;
use crate::theme::{Depth, Theme};

const HELD: FanControl = FanControl::Held { target: 2000.0 };
const ALONG: FanControl = FanControl::Following { target: 1500.0 };
const FAN0: Slides = Slides::Fan { position: 0, index: 0 };

/// Both fans held, the second along with the first, turning.
fn both() -> App {
    let mut app = first_held(HELD, ALONG);
    app.advance_spin(Instant::now());
    app
}

/// A Mac with one fan, held.
fn one() -> App {
    let smc = FakeSmc::m3_pro();
    smc.set_u8("FNum", 1);
    smc.set_u8("Ftst", 1);
    smc.set_u8("F0Md", 1);
    let mut app = app_from(smc, &[Duration::ZERO]);
    let fans = vec![(0, HELD)];
    app.set_control(Ok(ControlStatus { fans, unlocked: true, ..ControlStatus::default() }), false);
    app.advance_spin(Instant::now());
    app
}

/// `app` with all of its fans picked, as by `j` past the last.
fn all_picked(mut app: App) -> App {
    draw(&app, 200, 50);
    press(&mut app, KeyCode::Char('j'));
    press(&mut app, KeyCode::Char('j'));
    assert!(app.together);
    app
}

/// Both fans the Mac's, in an anemo that only looks.
fn view() -> App {
    let mut app = app_from(FakeSmc::m3_pro(), &[Duration::ZERO]);
    app.advance_spin(Instant::now());
    app
}

fn rows(screen: &str) -> Vec<&str> {
    screen.lines().map(str::trim_end).collect()
}

/// Whether the fans are drawn large: a graph of one reading and the one-cell drawings have few dots.
fn is_drawn(screen: &str) -> bool {
    screen.chars().filter(|c| ('\u{2801}'..='\u{28FF}').contains(c)).count() > 20
}

#[test]
fn six_rows_as_wide_as_a_screen_show_everything_side_by_side() {
    let screen = draw(&both(), 200, 6);
    assert!(is_drawn(&screen), "{screen}");
    assert_shows(&screen, &["▸Fan 0", "Fan 1", "1,349 rpm", "1,495 rpm", "→ 2,000", "with fan 0", "100°│", "-5m"]);
    assert_shows(&screen, &["CPU · P cores   87.8°  avg 82.5°     3/3", "Other           47.6°  at TaLP"]);
    assert_hides(&screen, &["╭", "Overview", "rpm  ●"]);
}

#[test]
fn a_narrow_and_tall_pane_has_the_fans_turning_with_their_speeds_below() {
    let screen = draw(&both(), 30, 16);
    assert!(is_drawn(&screen), "{screen}");
    let lines = rows(&screen);
    assert_eq!(lines[7], "  ▸1,349 rpm      1,495 rpm", "{screen}");
    assert!(lines[8].contains("Fixed") && lines[8].contains("Curve"), "{screen}");
    assert!(lines[10].contains("CPU · P cores   87.8°"), "{screen}");
    // Narrower still, one below the other, for as large as they get.
    let screen = draw(&both(), 14, 20);
    let speeds: Vec<usize> =
        rows(&screen).iter().enumerate().filter(|(_, l)| l.contains("rpm")).map(|(y, _)| y).collect();
    assert_eq!(speeds, [6, 14], "{screen}");
}

#[test]
fn each_size_shows_what_there_is_room_for() {
    let line = "▸⣷ Fan 0  1,349 rpm  Fixed";
    for (cols, height, wanted) in [
        (30, 3, vec![line, " ⣷ Fan 1  1,495 rpm  Curve", "● CPU · P cores   87.8°   3/3"]),
        (43, 2, vec!["▸⣷ Fan 0  1,349 rpm  Fixed", " ⣷ Fan 1  1,495 rpm  Curve  · with fan 0"]),
        (28, 2, vec![line, " ⣷ Fan 1  1,495 rpm  Curve"]),
        (19, 2, vec!["▸⣷ Fan 0  1,349 rpm", " ⣷ Fan 1  1,495 rpm"]),
        (12, 2, vec!["▸⣷ 1,349 rpm", " ⣷ 1,495 rpm"]),
        (11, 2, vec!["⣷ 1,349", "⣷ 1,495"]),
        (6, 2, vec!["⣷1,349", "⣷1,495"]),
        (5, 2, vec!["1,349", "1,495"]),
        (9, 1, vec!["1.3k 1.5k"]),
        (12, 1, vec!["1,349  1,495"]),
        (16, 1, vec!["⣷ 1,349  ⣷ 1,495"]),
        (24, 1, vec!["⣷ 1,349 rpm  ⣷ 1,495 rpm"]),
        (40, 1, vec!["⣷ Fan 0 1,349 rpm  ⣷ Fan 1 1,495 rpm"]),
        (60, 1, vec!["⣷ Fan 0 1,349 rpm Fixed   ⣷ Fan 1 1,495 rpm Curve"]),
        (68, 1, vec!["⣷ Fan 0 1,349 rpm Fixed   ⣷ Fan 1 1,495 rpm Curve   CPU P 87.8°"]),
    ] {
        assert_eq!(rows(&draw(&both(), cols, height)), wanted, "{cols}x{height}");
    }
    let two = draw(&both(), 60, 2);
    assert_eq!(rows(&two)[1], "CPU P 87.8°  CPU E 71.6°  GPU 63.2°  SSD 38.0°", "the second row, {two}");
}

/// Which layout a pane of this size has, by what only that one shows.
fn kind(app: &App, cols: u16, height: u16) -> &'static str {
    let screen = draw(app, cols, height);
    let graph = screen.contains("°│") || screen.contains("° │");
    match () {
        _ if screen.contains("╭") => "full",
        _ if graph && is_drawn(&screen) => "drawn beside a graph",
        _ if graph => "beside a graph",
        _ if is_drawn(&screen) && rows(&screen)[0].contains('●') => "drawn beside",
        _ if is_drawn(&screen) => "drawn",
        _ if rows(&screen)[0].contains("rpm") && rows(&screen)[0].contains('●') => "beside",
        _ if rows(&screen)[0].starts_with('▸') => "lines",
        _ if rows(&screen)[0].matches("1,").count() == 2 => "one line",
        _ => "speeds",
    }
}

#[test]
fn each_threshold_is_where_it_is_said_to_be() {
    let (two, one) = (both(), one());
    for (app, (cols, height), here, (less_cols, less_height), before) in [
        (&two, (78, 14), "full", (77, 14), "drawn"),
        (&two, (78, 14), "full", (78, 13), "drawn beside a graph"),
        (&two, (78, 8), "drawn beside a graph", (78, 7), "beside a graph"),
        (&two, (78, 6), "beside a graph", (77, 6), "drawn beside"),
        // Without a graph the fans are drawn from five rows on, and from four with their words beside
        // them.
        (&two, (74, 4), "drawn beside", (73, 4), "beside"),
        (&two, (56, 5), "drawn beside", (56, 4), "beside"),
        (&two, (56, 5), "drawn beside", (55, 5), "drawn"),
        (&two, (56, 14), "drawn", (56, 13), "drawn beside"),
        (&two, (56, 3), "beside", (56, 2), "one line"),
        // Narrower, the temperatures come below.
        (&two, (40, 5), "drawn", (40, 4), "lines"),
        (&two, (30, 5), "drawn", (30, 4), "lines"),
        (&two, (18, 5), "drawn", (17, 5), "lines"),
        // One below the other.
        (&two, (17, 10), "drawn", (17, 9), "lines"),
        (&two, (12, 10), "drawn", (11, 10), "speeds"),
        (&two, (30, 2), "lines", (30, 1), "one line"),
        (&two, (12, 2), "lines", (11, 2), "speeds"),
        (&one, (40, 5), "drawn", (40, 4), "lines"),
        (&one, (12, 5), "drawn", (12, 4), "lines"),
        (&one, (12, 5), "drawn", (11, 5), "speeds"),
        // Room for the fans' drawings with their words beside them.
        (&two, (96, 6), "drawn beside a graph", (95, 6), "beside a graph"),
        (&two, (96, 4), "drawn beside a graph", (95, 4), "beside a graph"),
        (&two, (200, 4), "drawn beside a graph", (200, 3), "beside a graph"),
    ] {
        assert_eq!(kind(app, cols, height), here, "{cols}x{height}\n{}", draw(app, cols, height));
        let less = draw(app, less_cols, less_height);
        assert_eq!(kind(app, less_cols, less_height), before, "{less_cols}x{less_height}\n{less}");
    }
}

#[test]
fn a_narrow_and_low_pane_has_the_fans_turning_before_the_temperatures() {
    let (state, foot) = (" ▸1,349 rpm Fixed     1,495 rpm Curve", "CPU 88° · GPU 63° · SSD 38°  j/k space ?");
    // How many rows the drawings have, and those below them.
    for (cols, height, drawn, below) in [
        (40, 5, 4, vec![state]),
        (40, 6, 4, vec![state, foot]),
        (40, 7, 5, vec![state, foot]),
        (40, 10, 8, vec![state, foot]),
        // How the fans run comes before the temperatures, and `rpm` goes before it does.
        (30, 5, 4, vec![" ▸1,349 Fixed    1,495 Curve"]),
        (20, 6, 4, vec!["▸1,349 rpm 1,495 rpm", "  Fixed     Curve"]),
        (30, 7, 4, vec!["  ▸1,349 rpm      1,495 rpm", "     Fixed          Curve", "CPU 88° · GPU 63° · SSD 38°"]),
    ] {
        let screen = draw(&both(), cols, height);
        let lines = rows(&screen);
        let dots = |line: &str| line.chars().filter(|c| ('\u{2801}'..='\u{28FF}').contains(c)).count() > 7;
        assert!(lines[..drawn].iter().all(|l| dots(l)), "{cols}x{height}\n{screen}");
        assert_eq!(lines[drawn..], below, "{cols}x{height}\n{screen}");
    }
    let screen = draw(&one(), 40, 7);
    let below = ["        ▸Fan 0 1,349 rpm Fixed", "CPU 88° · GPU 63° · SSD 38°    space · ?"];
    assert_eq!(rows(&screen)[5..], below, "{screen}");
    // Beside the fans from 56 columns on.
    let screen = draw(&both(), 60, 7);
    assert_shows(
        &screen,
        &["▸1,349 rpm Fixed  1,495 rpm Curve", "● CPU · P cores   87.8°", "· Other", "j/k · space · ?"],
    );
}

#[test]
fn all_fans_picked_say_so_wherever_a_pick_shows() {
    for (cols, height, line) in [
        (40, 7, "All▸1,349 rpm Fixed All▸1,495 rpm Curve"),
        (30, 7, " All▸1,349 rpm  All▸1,495 rpm"),
        (18, 5, "All▸1.3k All▸1.5k"),
        (28, 2, "All▸⣷ F1  1,495 rpm  Curve"),
        (12, 2, "All▸⣷ 1,495"),
    ] {
        let screen = draw(&all_picked(both()), cols, height);
        assert!(rows(&screen).contains(&line), "{cols}x{height}\n{screen}");
    }
    assert_shows(&draw(&all_picked(both()), 200, 6), &["All▸Fan 0", "All▸Fan 1"]);
    let (single, all) = (both(), all_picked(both()));
    for (cols, height) in (12..78).flat_map(|c| (1..14).map(move |h| (c, h))) {
        let (before, after) = (draw(&single, cols, height), draw(&all, cols, height));
        assert!(!before.contains("All"), "{cols}x{height}\n{before}");
        let picks = after.matches('▸').count();
        assert_eq!(after.matches("All▸").count(), picks, "{cols}x{height}\n{after}");
        assert_eq!(picks, if before.contains('▸') { 2 } else { 0 }, "{cols}x{height}\n{after}");
        // The drawings stay where they are. (From 74 columns on the words stand beside them.)
        assert_eq!(is_drawn(&before), is_drawn(&after), "{cols}x{height}\n{after}");
        if is_drawn(&before) && cols < 74 {
            assert_eq!(rows(&before)[..4], rows(&after)[..4], "{cols}x{height}");
        }
    }
}

#[test]
fn a_view_names_no_key_that_sets_a_fan_and_says_what_it_is() {
    for (cols, height, last) in
        [(40, 7, "CPU 88° · GPU 63° · SSD 38°    view only"), (40, 4, "● CPU · E cores   71.6°   2/2  view only")]
    {
        let screen = draw(&view(), cols, height);
        assert_eq!(rows(&screen).last(), Some(&last), "{cols}x{height}\n{screen}");
    }
    assert_shows(&draw(&view(), 60, 7), &["view only · ? keys"]);
    let (views, controls) = (view(), both());
    let mut waits = view();
    waits.set_control(Err(ReadOnly::OtherAnemo), false);
    for (cols, height) in (1..100).step_by(3).flat_map(|c| (1..24).map(move |h| (c, h))) {
        if is_full(Rect::new(0, 0, cols, height)) {
            continue;
        }
        for app in [&views, &waits] {
            assert_hides(&draw(app, cols, height), &["space", "j/k", "+/-"]);
        }
        let screen = draw(&controls, cols, height);
        assert_hides(&screen, &["view only"]);
        // Nor are they named where they do nothing.
        assert!(screen.contains('▸') || !screen.contains("space"), "{cols}x{height}\n{screen}");
    }
}

#[test]
fn what_is_wrong_comes_before_the_drawings_and_they_before_the_temperatures() {
    for (what, app) in troubles() {
        // A row for the words, and the fans still drawn; no more than the drawings give way first.
        let screen = draw(&app, 40, 6);
        assert!(is_drawn(&screen), "{what}\n{screen}");
        assert_hides(&screen, &["GPU"]);
        let low = draw(&app, 40, 5);
        assert!(!is_drawn(&low), "{what}\n{low}");
        for screen in [screen, low, draw(&app, 40, 7)] {
            let last = *rows(&screen).last().unwrap();
            let words = ["fan", "too hot", "no CPU", "Ftst"];
            assert!(words.iter().any(|w| last.contains(w)), "{what}\n{screen}");
        }
    }
    let refused = first_held(HELD, FanControl::NotBack);
    assert_shows(&draw(&refused, 40, 7), &["1,495 rpm NOT BACK", "CPU 88°"]);
}

#[test]
fn every_small_size_draws_with_no_speed_cut() {
    let wrong = || first_held(FanControl::Failed(ControlError::Timeout), FanControl::NotBack);
    let apps = [one(), both(), view(), all_picked(both()), wrong(), all_picked(wrong())];
    for (cols, height) in (1..FULL_COLS).flat_map(|c| (1..=15).map(move |h| (c, h))) {
        for app in &apps {
            let screen = draw(app, cols, height);
            if cols >= 9 {
                assert!(screen.contains("1,349") || screen.contains("1.3k"), "{cols}x{height}\n{screen}");
                let second = screen.contains("1,495") || screen.contains("1.5k");
                assert_eq!(second, app.snapshot().unwrap().fans.len() == 2, "{cols}x{height}\n{screen}");
            }
        }
    }
}

#[test]
fn the_other_pages_say_what_they_need_and_the_way_back() {
    let mut app = both();
    press(&mut app, KeyCode::Char('3'));
    for cols in [44, 59, 60] {
        assert_shows(&draw(&app, cols, 14), &["Fan 0 curve", "   4    102    100%"]);
    }
    for (cols, rows) in [(43, 14), (44, 13), (100, 6)] {
        assert_shows(&draw(&app, cols, rows), &["the curve page needs 44 × 14", "1 goes back"]);
    }
    press(&mut app, KeyCode::Char('2'));
    assert_shows(&draw(&app, 56, 14), &["╭ Sensors · "]);
    assert_shows(&draw(&app, 56, 16), &["╭ Sensors · ", "⣷ Fan 0"]);
    for (cols, rows) in [(55, 14), (56, 13), (200, 6), (13, 3)] {
        let screen = draw(&app, cols, rows);
        assert!(!screen.contains('╭') && screen.contains("CPU"), "{cols}x{rows}\n{screen}");
    }
    assert_shows(&draw(&app, 60, 6), &["Tp0c ▇  87.8°", "j/k scroll · 1 goes back"]);
    assert_shows(&draw(&app, 40, 2), &["13 × 3 · 1 back"]);
    // The list scrolls as on the full page, to its end.
    press(&mut app, KeyCode::Char('G'));
    assert_shows(&draw(&app, 60, 6), &["TaLP"]);
}

/// One of everything that can be wrong, each with what a line says of it.
fn troubles() -> Vec<(&'static str, App)> {
    let held = |status: ControlStatus| {
        let mut app = first_held(HELD, ALONG);
        app.set_control(Ok(status), false);
        app
    };
    let status =
        |fan0, fan1| ControlStatus { fans: vec![(0, fan0), (1, fan1)], unlocked: true, ..ControlStatus::default() };
    let view = |other: Option<Other>, manual: bool, unlocked: bool| {
        let smc = FakeSmc::m3_pro();
        smc.set_u8("F1Md", u8::from(manual));
        smc.set_u8("Ftst", u8::from(unlocked));
        let mut app = app_from(smc, &[Duration::ZERO]);
        app.other_anemo = other;
        app
    };
    let daemon = |follows: &[u8], stuck: &[u8], hot| {
        Some(Other::Daemon(Daemons { follows: follows.into(), stuck: stuck.into(), hot }))
    };
    let refused = FanControl::Failed(ControlError::Timeout);
    let mut lingers = held(ControlStatus { unlock_not_back: true, ..status(FanControl::System, FanControl::System) });
    lingers.watch_unlock(Instant::now());
    lingers.watch_unlock(Instant::now() + UNLOCK_SAID_AFTER);
    let mut troubles = vec![
        ("not back", first_held(HELD, FanControl::NotBack)),
        ("refused", first_held(HELD, refused)),
        ("nobody's", first_held(HELD, FanControl::System)),
        ("the unlock stays", lingers),
        ("hot", held(ControlStatus { guard: Some(Guard::Hot(96.5)), ..status(HELD, HELD) })),
        ("blind", held(ControlStatus { guard: Some(Guard::Blind), ..status(HELD, HELD) })),
        ("another app's", view(Some(Other::Nobody), true, false)),
        ("nobody's, in a view", view(None, false, true)),
        ("the daemon's, not back", view(daemon(&[], &[1], false), true, false)),
        ("the daemon's, hot", view(daemon(&[1], &[], true), true, false)),
    ];
    // Refused where no unlock was needed: that fan is the Mac's.
    let mut own = first_held(HELD, refused);
    own.set_control(Ok(ControlStatus { unlocked: false, ..status(HELD, refused) }), false);
    troubles.push(("refused, and the Mac's", own));
    for (_, app) in &mut troubles {
        app.advance_spin(Instant::now());
    }
    troubles
}

/// Whether `screen` has anything in the colour of what is wrong, or says so of a fan in the full
/// view's words.
fn tells(buffer: &Buffer) -> bool {
    let theme = Theme::new(Depth::TrueColor);
    let red = theme.error().fg;
    let cells = buffer.content.iter();
    let coloured = cells.clone().any(|c| Some(c.fg) == red && c.symbol() != " ");
    let words: String = cells.map(|c| c.symbol()).collect();
    coloured || ["held elsewhere", "at its minimum", "at minimum"].iter().any(|w| words.contains(w))
}

/// Both sides of every threshold, and some between.
const WIDTHS: [u16; 24] = [1, 3, 5, 6, 8, 11, 12, 13, 17, 18, 23, 29, 30, 40, 43, 44, 55, 56, 59, 60, 77, 78, 82, 200];
const HEIGHTS: [u16; 15] = [1, 2, 3, 4, 5, 6, 7, 8, 11, 12, 13, 14, 16, 22, 45];

#[test]
fn nothing_that_is_wrong_is_silent_at_any_size_on_any_page() {
    let mut untold = Vec::new();
    let (plain, nerd) = (crate::icons::Icons::NONE, crate::icons::Icons::NERD);
    // A notice, such as that of a key pressed there, and the help take its place nowhere.
    for (icons, notice, help) in
        [(plain, None, false), (nerd, None, false), (plain, Some(TOO_SMALL), false), (plain, None, true)]
    {
        for (what, mut app) in troubles() {
            (app.icons, app.notice, app.help) = (icons, notice.map(str::to_owned), help);
            for page in Page::ALL {
                app.page = page;
                for (cols, rows) in WIDTHS.iter().flat_map(|w| HEIGHTS.map(|h| (*w, h))) {
                    if !tells(&draw_buffer(&app, cols, rows)) {
                        untold.push(format!("{what}, {page:?}, {cols}x{rows}, notice {notice:?}, help {help}"));
                    }
                }
            }
        }
    }
    assert!(untold.is_empty(), "{} untold, such as {:#?}", untold.len(), &untold[..untold.len().min(30)]);
}

#[test]
fn what_is_as_it_should_be_does_not_look_wrong_at_any_size() {
    let daemons = |hot| Some(Other::Daemon(Daemons { follows: vec![0, 1], hot, ..Daemons::default() }));
    let smc = FakeSmc::m3_pro();
    for key in ["F0Md", "F1Md", "Ftst"] {
        smc.set_u8(key, 1);
    }
    let mut beside_the_daemon = app_from(smc, &[Duration::ZERO]);
    beside_the_daemon.other_anemo = daemons(false);
    for (what, mut app) in [("held", both()), ("beside the daemon", beside_the_daemon)] {
        app.advance_spin(Instant::now());
        for page in Page::ALL {
            app.page = page;
            for (cols, rows) in WIDTHS.iter().flat_map(|w| HEIGHTS.map(|h| (*w, h))) {
                let buffer = draw_buffer(&app, cols, rows);
                assert!(!tells(&buffer), "{what}, {page:?}, {cols}x{rows}\n{}", draw(&app, cols, rows));
            }
        }
        app.page = Page::Overview;
        let line = draw(&app, 60, 1);
        assert!(line.contains("Curve"), "{what}: {line}");
        assert_shows(&draw(&app, 40, 7), &["1,495 rpm Curve"]);
    }
}

#[test]
fn what_is_wrong_is_said_in_words_where_there_is_a_row_for_them() {
    let refused = first_held(HELD, FanControl::Failed(ControlError::Timeout));
    for (cols, height, words) in [
        (200, 6, "fan 1 not held: the firmware kept it"),
        (60, 4, "fan 1 not held: the firmware kept it"),
        (30, 16, "fan 1 not held"),
        (30, 3, "fan 1 not held"),
        (12, 3, "not held"),
        (8, 3, "not held"),
        (40, 1, "fan 1 not held"),
        (80, 1, "fan 1 not held"),
    ] {
        let screen = draw(&refused, cols, height);
        assert!(rows(&screen).last().unwrap().ends_with(words), "{cols}x{height}\n{screen}");
    }
    // With no room for words the fan has the mark, in place of its small drawing.
    for (cols, height, line) in [(12, 2, " ! 1,495 rpm"), (11, 2, "! 1,495"), (19, 2, " ! Fan 1  1,495 rpm")] {
        assert_eq!(rows(&draw(&refused, cols, height))[1], line, "{cols}x{height}");
    }
    assert_eq!(rows(&draw(&refused, 13, 1)), ["1,349  !1,495"]);
}

#[test]
fn what_is_wrong_with_no_one_fan_is_said_even_in_as_many_rows_as_fans() {
    let (_, hot) = troubles().into_iter().find(|(what, _)| *what == "hot").unwrap();
    assert_eq!(rows(&draw(&hot, 30, 2)), ["⣷ 1,349 rpm  ⣷ 1,495 rpm", "too hot"]);
    // Alone in a row the mark goes before the fans, and each small drawing turns where it is.
    assert_eq!(rows(&draw(&hot, 17, 1)), ["!⣷ 1,349  ⣷ 1,495"]);
    assert_eq!(hot.spinners(), [(0, Position::new(1, 0)), (1, Position::new(10, 0))]);
}

#[test]
fn no_speed_is_cut_to_another_number() {
    let refused = FanControl::Failed(ControlError::Timeout);
    let both_wrong = first_held(refused, refused);
    assert_eq!(rows(&draw(&both_wrong, 13, 1)), ["!1,349 !1,495"]);
    assert_eq!(rows(&draw(&both_wrong, 12, 1)), ["1.3k 1.5k"]);
    assert_eq!(rows(&draw(&both(), 4, 2)), ["1.3k", "1.5k"]);
}

#[test]
fn the_help_leaves_what_is_wrong_in_view_and_the_way_back() {
    let mut app = first_held(HELD, FanControl::NotBack);
    app.help = true;
    for (cols, height) in [(200, 50), (200, 6), (30, 3)] {
        let screen = draw(&app, cols, height);
        assert!(rows(&screen).last().unwrap().contains("fan 1"), "{cols}x{height}\n{screen}");
    }
    assert_shows(&draw(&app, 30, 3), &["? back", "fan 1 NOT BACK"]);
    let line = draw(&app, 40, 1);
    assert!(line.starts_with("? back") && line.trim_end().ends_with('!'), "{line}");
}

#[test]
fn the_temperatures_there_is_no_room_for_are_the_coolest() {
    let smc = FakeSmc::m3_pro();
    for key in ["Tg0U", "Tg0V"] {
        smc.set_flt(key, 99.0);
    }
    let app = app_from(smc, &[Duration::ZERO]);
    let screen = draw(&app, 60, 3);
    let order = ["GPU             99.0°", "CPU · P cores   87.8°", "CPU · E cores   71.6°"];
    for (row, words) in rows(&screen).iter().zip(order) {
        assert!(row.contains(words), "{screen}");
    }
    assert!(rows(&draw(&app, 80, 1))[0].contains("GPU 99.0°"));
    // The full page too, when it is low; with room for all they keep their places.
    let full = draw(&app, 80, 15);
    assert!(full.find("GPU  ").unwrap() < full.find("CPU · P cores").unwrap(), "{full}");
    let full = draw(&app, 80, 24);
    assert!(full.find("CPU · P cores").unwrap() < full.find("GPU  ").unwrap(), "{full}");
}

#[test]
fn a_pane_resized_back_and_forth_is_drawn_as_if_it_were_new() {
    let sizes = [(200, 50), (200, 6), (40, 1), (30, 16), (80, 24), (11, 3), (60, 4), (78, 14), (77, 14), (200, 50)];
    let mut app = both();
    app.on_key(KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE));
    for (cols, rows) in sizes.into_iter().chain(sizes.into_iter().rev()) {
        let mut anew = both();
        anew.on_key(KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE));
        assert_eq!(draw_buffer(&app, cols, rows), draw_buffer(&anew, cols, rows), "{cols}x{rows}");
        let full = is_full(Rect::new(0, 0, cols, rows));
        assert_eq!((app.sliders().is_empty(), app.choices().is_empty()), (!full, !full), "{cols}x{rows}");
        assert_eq!((app.page, app.selected), (Page::Overview, 1));
    }
}

#[test]
fn a_key_sets_a_fan_only_where_that_fan_is_seen_to_be_picked() {
    let key = |app: &mut App, code| app.on_key(KeyEvent::new(code, KeyModifiers::NONE));
    for (cols, rows) in [(200, 50), (200, 6), (60, 4), (30, 16), (30, 2), (12, 2)] {
        let mut app = both();
        assert!(draw(&app, cols, rows).contains('▸'), "{cols}x{rows}");
        let max = Some(Request::Hold { fan: 0, rpm: 5349.0 });
        assert_eq!(key(&mut app, KeyCode::Char('x')), max, "{cols}x{rows}");
    }
    for (cols, rows) in [(200, 1), (60, 2), (40, 1), (11, 3), (5, 1)] {
        for code in [KeyCode::Char('x'), KeyCode::Char('A'), KeyCode::Char(' '), KeyCode::Char('+'), KeyCode::Down] {
            let mut app = both();
            assert!(!draw(&app, cols, rows).contains('▸'), "{cols}x{rows}");
            assert_eq!(key(&mut app, code), None, "{code:?} at {cols}x{rows}");
            assert_eq!((app.notice.as_deref(), app.selected), (Some(TOO_SMALL), 0));
        }
    }
    // It says so where there is room, until the next key; the others go on working.
    let mut app = both();
    draw(&app, 40, 1);
    key(&mut app, KeyCode::Char('x'));
    assert_shows(&draw(&app, 40, 1), &["⣷ 1,349  ⣷ 1,495", TOO_SMALL]);
    key(&mut app, KeyCode::Char('w'));
    assert_hides(&draw(&app, 40, 1), &[TOO_SMALL]);
    assert_eq!(app.window(), Duration::from_secs(600));
    key(&mut app, KeyCode::Char('?'));
    assert_shows(&draw(&app, 40, 1), &["? back · q quit"]);
    key(&mut app, KeyCode::Char('?'));
    // Nor does a curve that is not to be seen change.
    key(&mut app, KeyCode::Char('3'));
    let before = app.curves.clone();
    draw(&app, 40, 6);
    for code in [KeyCode::Char('p'), KeyCode::Char('k'), KeyCode::Enter, KeyCode::Char('a')] {
        assert_eq!(key(&mut app, code), None);
    }
    assert_eq!(app.curves, before);
    key(&mut app, KeyCode::Char('1'));
    assert_eq!(app.page, Page::Overview);
    key(&mut app, KeyCode::Char('q'));
    assert!(app.quit);
}

#[test]
fn a_bar_dragged_as_the_pane_shrinks_sets_no_fan_any_more() {
    let mut app = both();
    draw(&app, 140, 45);
    let b = bar(&app, FAN0);
    app.on_mouse(down(b.x + 2, b.y));
    assert!(app.on_mouse(drag(b.x + 9, b.y)).is_some());
    draw(&app, 140, 6);
    assert_eq!(app.on_mouse(drag(b.x + 20, b.y)), None);
    assert_eq!(app.thumb(FAN0), Some(2000.0), "the handle is where the fan is held");
}

#[test]
fn a_mode_word_let_go_after_the_pane_shrank_picks_nothing() {
    for (cols, rows, picks) in [(140, 45, true), (140, 6, false), (60, 20, false)] {
        let mut app = both();
        draw(&app, 140, 45);
        let word = app.choices().into_iter().find(|c| c.slides == FAN0 && c.mode == Mode::Mac).unwrap().area;
        app.on_mouse(down(word.x, word.y));
        draw(&app, cols, rows);
        assert_eq!(app.on_mouse(up(word.x, word.y)).is_some(), picks, "{cols}x{rows}");
    }
}

#[test]
fn every_key_of_the_help_is_reached_where_its_list_does_not_fit() {
    let names = [
        "quit",
        "pick a fan",
        "every fan Mac",
        "add, delete, preset",
        "curve: the other fan",
        "first, last",
        "held for 30s",
    ];
    for (cols, height) in [(78, 14), (200, 21), (80, 18), (60, 5), (200, 6)] {
        let mut app = both();
        press(&mut app, KeyCode::Char('?'));
        let mut seen = draw(&app, cols, height);
        assert_shows(&seen, &["Keys · j/k scroll", "quit"]);
        for _ in 0..30 {
            press(&mut app, KeyCode::Char('j'));
            seen += &draw(&app, cols, height);
        }
        assert_shows(&seen, &names);
        let last = app.help_scroll;
        press(&mut app, KeyCode::Char('k'));
        assert_eq!((app.help_scroll, app.selected), (last - 1, 0), "it stops at its end, {cols}x{height}");
        press(&mut app, KeyCode::Char('?'));
        press(&mut app, KeyCode::Char('?'));
        assert_eq!(app.help_scroll, 0);
    }
    let mut app = both();
    app.help = true;
    assert_hides(&draw(&app, 78, 24), &["j/k scroll"]);
}

/// Whether `buffer` has a fan drawn anywhere, of any size, that is turned this far.
fn has_drawing(buffer: &Buffer, turn: f64) -> bool {
    let sizes = (usize::from(fan_art::MIN_ROWS)..20).flat_map(|rows| [(rows * 2 - 1, rows), (rows * 2, rows)]);
    sizes.into_iter().any(|(cols, rows)| {
        let art = fan_art::art(cols, rows, turn);
        let area = buffer.area;
        let is_at = |x: u16, y: u16| {
            let mut cells =
                art.iter().zip(y..).flat_map(|(row, y)| row.iter().zip(x..).map(move |(dots, x)| (dots, x, y)));
            cells.all(|(dots, x, y)| buffer[(x, y)].symbol().starts_with(dots.symbol()))
        };
        (0..(area.height + 1).saturating_sub(rows as u16))
            .any(|y| (0..(area.width + 1).saturating_sub(cols as u16)).any(|x| is_at(x, y)))
    })
}

#[test]
fn a_small_drawing_is_turned_as_far_as_the_full_size_one() {
    let mut app = both();
    let mut now = Instant::now();
    app.advance_spin(now);
    for _ in 0..12 {
        now += FRAME;
        app.advance_spin(now);
        for (cols, rows) in
            [(140, 45), (40, 5), (40, 7), (40, 11), (40, 12), (18, 5), (12, 10), (60, 7), (78, 8), (200, 6)]
        {
            let buffer = draw_buffer(&app, cols, rows);
            for fan in [0, 1] {
                assert!(
                    has_drawing(&buffer, app.spin.turn(fan)),
                    "fan {fan} at {cols}x{rows}\n{}",
                    draw(&app, cols, rows)
                );
            }
        }
    }
}

/// How many of ten seconds of ticks a pane of this size is drawn anew at, and the shapes that the
/// one-cell drawing of fan 0 goes through.
fn drawn_anew(app: &mut App, cols: u16, rows: u16) -> (usize, Vec<usize>) {
    let mut now = Instant::now();
    app.advance_spin(now);
    draw(app, cols, rows);
    let (mut frames, mut shapes) = (0, vec![app.spin.shape(0)]);
    for _ in 0..TICKS {
        now += FRAME;
        app.advance_spin(now);
        if app.spin_drawn() && app.spins_anew() {
            frames += 1;
            draw(app, cols, rows);
        }
        if shapes.last() != Some(&app.spin.shape(0)) {
            shapes.push(app.spin.shape(0));
        }
    }
    (frames, shapes)
}

const TICKS: usize = 143;

#[test]
fn a_one_cell_drawing_asks_for_a_frame_only_when_its_shape_changes() {
    for (cols, rows) in [(60, 4), (40, 4), (40, 1), (17, 5), (11, 2), (78, 7)] {
        let mut app = both();
        let (frames, shapes) = drawn_anew(&mut app, cols, rows);
        assert_eq!(app.spinners().len(), 2, "{cols}x{rows}");
        // At 0.2 turns a second each fan shows 16 shapes in that time.
        assert!((16..=36).contains(&frames), "{frames} frames of {TICKS} at {cols}x{rows}");
        assert!(shapes.windows(2).all(|s| s[1] == (s[0] + 1) % 8), "none is skipped: {shapes:?}");
    }
}

#[test]
fn a_large_drawing_asks_for_every_frame_while_a_fan_turns_and_for_none_at_rest() {
    let fans = |speeds: [f32; 2]| {
        let smc = FakeSmc::m3_pro();
        smc.set_flt("F0Ac", speeds[0]);
        smc.set_flt("F1Ac", speeds[1]);
        app_from(smc, &[Duration::ZERO])
    };
    for (cols, rows) in [(40, 5), (40, 7), (40, 11), (40, 12), (18, 5), (12, 10), (60, 7), (78, 8), (200, 6)] {
        for (speeds, wanted) in [([1349.0, 1495.0], TICKS), ([0.0, 1495.0], TICKS), ([0.0, 0.0], 0)] {
            let mut app = fans(speeds);
            assert_eq!(drawn_anew(&mut app, cols, rows).0, wanted, "{speeds:?} at {cols}x{rows}");
        }
    }
    for (cols, rows) in [(60, 4), (40, 1)] {
        assert_eq!(drawn_anew(&mut fans([0.0, 0.0]), cols, rows).0, 0, "{cols}x{rows}");
    }
}

#[test]
fn a_view_says_why_it_only_reads_only_when_that_is_not_what_was_asked_for() {
    let mut app = app_from(FakeSmc::m3_pro(), &[Duration::ZERO]);
    assert_hides(&draw(&app, 200, 6), &["read-only"]);
    app.set_control(Err(ReadOnly::OtherAnemo), false);
    assert_shows(&draw(&app, 200, 6), &["another anemo controls the fans"]);
    app.set_control(Ok(ControlStatus::default()), true);
    assert_shows(&draw(&app, 200, 6), &["Macs Fan Control runs and may fight anemo"]);
}

const P_CORES: [&str; 3] = ["Tp0a", "Tp0b", "Tp0c"];
const E_CORES: [&str; 2] = ["Te05", "Te0H"];

/// Fans in each hands there are, each app with these sensors read as nothing: the Mac's in a view, the
/// daemon's in a view, the Mac's in an anemo that controls.
fn without(keys: &[&str]) -> [(&'static str, App); 3] {
    ["a view", "the daemon's", "the Mac's"].map(|whose| {
        let smc = FakeSmc::m3_pro();
        for key in keys {
            smc.set_flt(key, 0.0);
        }
        for key in ["F0Md", "F1Md", "Ftst"] {
            smc.set_u8(key, u8::from(whose == "the daemon's"));
        }
        let mut app = app_from(smc, &[Duration::ZERO]);
        match whose {
            "the daemon's" => {
                app.other_anemo = Some(Other::Daemon(Daemons { follows: vec![0, 1], ..Daemons::default() }));
            }
            "the Mac's" => {
                let fans = vec![(0, FanControl::System), (1, FanControl::System)];
                app.set_control(Ok(ControlStatus { fans, ..ControlStatus::default() }), false);
            }
            _ => {}
        }
        app.advance_spin(Instant::now());
        (whose, app)
    })
}

#[test]
fn a_cpu_that_does_not_read_is_said_at_every_size() {
    let lost = [&P_CORES[..], &E_CORES[..]].concat();
    for (whose, mut app) in without(&lost) {
        for (cols, height) in (1..FULL_COLS + 10).flat_map(|c| (1..FULL_ROWS + 4).map(move |h| (c, h))) {
            if is_full(Rect::new(0, 0, cols, height)) {
                continue;
            }
            // Not even what a key says takes its place.
            for notice in [None, Some(TOO_SMALL)] {
                app.notice = notice.map(str::to_owned);
                let buffer = draw_buffer(&app, cols, height);
                assert!(tells(&buffer), "{whose}, {cols}x{height}\n{}", draw(&app, cols, height));
            }
        }
        app.notice = None;
        let screen = draw(&app, 40, 7);
        assert!(is_drawn(&screen), "{screen}");
        let last = ["CPU — · GPU 63° · SSD 38° · Battery 34°", "no CPU temperature reads"];
        assert_eq!(rows(&screen)[5..], last, "{whose}\n{screen}");
        assert_eq!(rows(&draw(&app, 12, 2))[1], "no CPU °C", "{whose}");
    }
}

#[test]
fn one_kind_of_core_does_not_pose_as_the_cpu_when_the_other_does_not_read() {
    for (keys, lost, reads) in [(&P_CORES[..], "CPU P", "CPU E 72°"), (&E_CORES[..], "CPU E", "CPU P 88°")] {
        for (whose, app) in without(keys) {
            let screen = draw(&app, 40, 7);
            let foot = format!("{lost} — · {reads} · GPU 63° · SSD 38°");
            assert_eq!(*rows(&screen).last().unwrap(), foot, "{whose}\n{screen}");
            for (cols, height) in (1..FULL_COLS + 10).flat_map(|c| (1..FULL_ROWS + 4).map(move |h| (c, h))) {
                if is_full(Rect::new(0, 0, cols, height)) {
                    continue;
                }
                let screen = draw(&app, cols, height);
                let kind = if lost == "CPU P" { "CPU · P cores       —" } else { "CPU · E cores       —" };
                let says = screen.contains(&format!("{lost} —")) || screen.contains(kind);
                let figures = ["CPU", "GPU", "SSD", "Battery"].iter().map(|w| screen.matches(w).count()).sum::<usize>();
                // Where only one fits, it is the hottest.
                let hottest = [reads, &reads[..5].replace(' ', " · ")].iter().any(|w| screen.contains(w))
                    || screen.contains(if lost == "CPU P" { "CPU E 71.6°" } else { "CPU P 87.8°" });
                assert!(says || figures == 0 || figures == 1 && hottest, "{whose}, {cols}x{height}\n{screen}");
                // Nor is it left out for what does not read, but in a line with room for no reading.
                assert!(hottest || figures == 0 || height == 1, "{whose}, {cols}x{height}\n{screen}");
                assert_hides(&screen, &["CPU 7", "CPU 8"]);
            }
        }
    }
}

#[test]
fn the_hottest_is_shown_where_there_is_room_for_only_one_temperature() {
    let [(_, app), ..] = without(&P_CORES);
    for (cols, height, last) in [
        (12, 3, "CPU E 72°"),
        (18, 3, "CPU E 72°"),
        (12, 11, "CPU E 72°"),
        (18, 7, "CPU E 72°"),
        (19, 3, "CPU P — · CPU E 72°"),
    ] {
        assert_eq!(*rows(&draw(&app, cols, height)).last().unwrap(), last, "{cols}x{height}");
    }
    assert_shows(&draw(&app, 60, 1), &["CPU E 71.6°"]);
    assert_shows(&draw(&app, 72, 1), &["CPU P —  CPU E 71.6°"]);
}

#[test]
fn cores_that_come_to_rest_leave_the_temperatures_in_their_form() {
    // The names of the lines, one to a group.
    let lines = |screen: &str| -> Vec<String> {
        let names = screen.lines().filter_map(|l| l.split_once('●'));
        names.map(|(_, rest)| rest.chars().take(15).collect()).collect()
    };
    let [(_, app), ..] = without(&P_CORES);
    for (cols, height) in [(40, 16), (78, 5), (60, 5), (60, 4), (40, 4), (30, 4)] {
        let (awake, rest) = (draw(&view(), cols, height), draw(&app, cols, height));
        assert!(lines(&awake).len() > 1, "{cols}x{height}\n{awake}");
        assert_eq!(lines(&rest), lines(&awake), "{cols}x{height}\n{rest}");
        assert_shows(&rest, &["CPU · P cores       —", "CPU · E cores   71.6°"]);
    }
    // With no line for the hottest and each that does not read, all of it in short.
    assert_shows(&draw(&app, 40, 3), &["CPU P — · CPU E 72° · GPU 63°"]);
    let [(_, app), ..] = without(&[&P_CORES[..], &["Tg0U", "Tg0V"]].concat());
    assert_shows(&draw(&app, 40, 4), &["CPU P — · CPU E 72° · GPU —"]);
}

#[test]
fn a_gpu_that_does_not_read_comes_before_the_cooler_temperatures() {
    let [(_, app), ..] = without(&["Tg0U", "Tg0V"]);
    assert_shows(&draw(&app, 40, 7), &["CPU 88° · GPU — · SSD 38°"]);
    assert_shows(&draw(&app, 30, 3), &["CPU 88° · GPU —"]);
}

/// Three fans that anemo holds.
fn three() -> App {
    let smc = FakeSmc::m3_pro();
    for (key, rpm) in [("F2Ac", 1500.0), ("F2Tg", 1500.0), ("F2Mn", 1350.0), ("F2Mx", 5349.0)] {
        smc.set_flt(key, rpm);
    }
    smc.set_u8("FNum", 3);
    for key in ["Ftst", "F0Md", "F1Md", "F2Md"] {
        smc.set_u8(key, 1);
    }
    let mut app = app_from(smc, &[Duration::ZERO]);
    let fans = vec![(0, HELD), (1, HELD), (2, HELD)];
    app.set_control(Ok(ControlStatus { fans, unlocked: true, ..ControlStatus::default() }), false);
    app
}

/// Both fans refused, and so at their minimum.
fn both_refused() -> App {
    let refused = FanControl::Failed(ControlError::Timeout);
    let smc = FakeSmc::m3_pro();
    smc.set_u8("Ftst", 1);
    let mut app = app_from(smc, &[Duration::ZERO]);
    let fans = vec![(0, refused), (1, refused)];
    app.set_control(Ok(ControlStatus { fans, unlocked: true, ..ControlStatus::default() }), false);
    app
}

#[test]
fn all_fans_picked_costs_a_wide_pane_no_words() {
    let count = |screen: &str, word: &str| screen.matches(word).count();
    for (what, new) in [("held", both as fn() -> App), ("refused", both_refused), ("three", three)] {
        let (one, mut all) = (new(), new());
        all.together = true;
        for (cols, height) in (FULL_COLS..=130).flat_map(|c| (3..FULL_ROWS).map(move |h| (c, h))) {
            let (before, after) = (draw(&one, cols, height), draw(&all, cols, height));
            assert_shows(&after, &["All"]);
            for word in ["rpm", "at minimum", "Fixed", "Curve", "with fan 0", "1,349", "1,495"] {
                assert_eq!(count(&after, word), count(&before, word), "{word}, {what}, {cols}x{height}\n{after}");
            }
        }
    }
    assert_shows(&draw(&both_refused(), 80, 6), &["fans 0, 1 not held: the firmware kept it"]);
    assert_shows(&draw(&both_refused(), 30, 7), &["fans 0, 1 not held"]);
}

#[test]
fn several_refused_fans_keep_their_numbers_in_a_very_narrow_pane() {
    let mut app = both_refused();
    for (cols, words) in [(18, "fans 0, 1 not held"), (17, "0, 1 not held"), (13, "0, 1 not held"), (12, "not held")] {
        assert_eq!(rows(&draw(&app, cols, 3))[2], words, "{cols}");
    }
    app.page = Page::Curve;
    assert_eq!(rows(&draw(&app, 14, 1))[0], "0, 1 not held");
}

#[test]
fn a_fan_on_its_way_says_so_below_its_drawing() {
    let taking = FanControl::Taking { target: 2000.0 };
    for picked in [false, true] {
        let mut app = first_held(taking, taking);
        app.together = picked;
        for (cols, height) in [(40, 7), (40, 6), (34, 7), (30, 5), (30, 7), (60, 7)] {
            let screen = draw(&app, cols, height);
            assert!(is_drawn(&screen), "{cols}x{height}\n{screen}");
            let words = screen.matches('…').count();
            // Nothing cut, and nothing that looks wrong.
            assert!(words == 2 || picked && cols == 30, "{cols}x{height}\n{screen}");
            assert_hides(&screen, &["!", "…All"]);
        }
    }
}

#[test]
fn both_refused_and_picked_keep_apart_in_the_narrowest_drawing() {
    let mut app = both_refused();
    app.together = true;
    for cols in 18..40 {
        let screen = draw(&app, cols, 6);
        assert_hides(&screen, &["kAll", "0All", "9All", "mAll", "k▸", "9▸"]);
        assert_shows(&screen, &["All▸"]);
    }
    assert_eq!(rows(&draw(&app, 18, 6))[4], "All▸!1.3k ▸!1,495");
}

#[test]
fn the_hint_takes_no_room_a_temperature_needs() {
    // Without a hint, as another anemo controls, against with one.
    let mut waits = view();
    waits.set_control(Err(ReadOnly::NoFans), false);
    for (cols, height) in (12..FULL_COLS + 10).flat_map(|c| (2..FULL_ROWS + 6).map(move |h| (c, h))) {
        if is_full(Rect::new(0, 0, cols, height)) {
            continue;
        }
        let (without, with) = (draw(&waits, cols, height), draw(&view(), cols, height));
        for (bare, hinted) in rows(&without).iter().zip(rows(&with)) {
            assert!(hinted.starts_with(bare), "{cols}x{height}\n{with}");
        }
    }
    for (cols, height, last) in
        [(40, 4, "● CPU · E cores   71.6°   2/2     ? keys"), (40, 16, "● SSD             38.0°   1/1     ? keys")]
    {
        assert_eq!(*rows(&draw(&both(), cols, height)).last().unwrap(), last, "{cols}x{height}");
    }
}

#[test]
fn a_drawing_whose_blades_the_help_hides_asks_for_no_frame() {
    for (cols, height) in (56..74).flat_map(|c| (5..FULL_ROWS).map(move |h| (c, h))) {
        let mut app = both();
        app.help = true;
        let first = draw_buffer(&app, cols, height);
        let asks = app.spin_drawn();
        let mut now = Instant::now();
        let mut moves = false;
        for _ in 0..30 {
            now += Duration::from_millis(70);
            app.advance_spin(now);
            moves |= draw_buffer(&app, cols, height) != first;
        }
        assert_eq!(asks, moves, "{cols}x{height}");
    }
}
