use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anemo_core::curve::Preset;
use anemo_core::smc::fake::FakeSmc;
use crossterm::event::KeyCode;
use ratatui::buffer::Buffer;
use ratatui::style::Color;

use super::super::tests::{app_from, assert_hides, assert_shows, draw, draw_buffer, press};
use super::*;
use crate::app::Page;
use crate::app::remote::NONE_AFTER;
use crate::daemon::remote::client::{Apart, News};
use crate::daemon::remote::wire::{Fan, Hello, State};
use crate::icons::Icons;
use crate::mode::Mode;
use crate::settings::{Rpm, Setting};
use crate::theme::{Depth, Theme};

const DAY: u64 = 86_400;

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs()
}

fn fixed(rpm: f64) -> Setting {
    Setting::Fixed(Rpm::new(rpm).unwrap())
}

/// A fan the daemon has as it is set, for three days.
fn fan(index: u8, setting: Setting) -> Fan {
    let now_it = if setting == Setting::Mac { Now::Mac } else { Now::Held };
    let curve = Preset::Balanced.curve();
    let since = Some(now() - 3 * DAY - 60);
    Fan { index, setting: Some(setting), curve, since, now: now_it, along: None, again: None }
}

fn state(fans: [Fan; 2]) -> State {
    State { revision: 1, fans: fans.into(), overruled: None, until: None }
}

fn both_fixed() -> State {
    state([fan(0, fixed(2500.0)), fan(1, fixed(2600.0))])
}

/// A Mac whose hottest sensor is at this many °C.
fn mac(celsius: f32) -> FakeSmc {
    let smc = FakeSmc::m3_pro();
    for key in ["Tp0a", "Tp0b", "Tp0c", "Te05", "Te0H", "Tg0U", "Tg0V"] {
        smc.set_flt(key, celsius);
    }
    smc
}

fn apart(smc: FakeSmc, why: ReadOnly) -> App {
    let mut app = app_from(smc, &[Duration::ZERO]);
    app.set_control(Err(why), false);
    app.follow_daemon();
    app.advance_spin(Instant::now());
    app
}

fn hears(app: &mut App, state: State) {
    app.on_news(News::Connected(Hello::own()), Instant::now());
    app.on_news(News::State(state), Instant::now());
}

/// A window that heard this from the daemon, its first notice gone.
fn window(smc: FakeSmc, state: State) -> App {
    let mut app = apart(smc, ReadOnly::Connecting);
    hears(&mut app, state);
    app.notice = None;
    app
}

fn view(state: State) -> App {
    let mut app = apart(mac(60.0), ReadOnly::View);
    hears(&mut app, state);
    app.notice = None;
    app
}

/// One that no daemon answers, or that it does not serve.
fn unserved(why: Apart) -> App {
    let mut app = apart(mac(60.0), ReadOnly::Connecting);
    app.can_install = true;
    app.on_news(News::Apart(why), Instant::now());
    app.watch_remote(Instant::now() + Duration::from_secs(5), || false);
    app
}

fn overruled(why: Overruled, until: Option<u64>) -> State {
    let mut state = both_fixed();
    (state.overruled, state.until) = (Some(why), until);
    if why != Overruled::HotAgain {
        state.fans.iter_mut().for_each(|fan| fan.now = Now::Mac);
    }
    state
}

/// Every size of a small pane, and wider ones about the thresholds.
fn sizes() -> impl Iterator<Item = (u16, u16)> {
    let cols = (1..=60).chain([66, 73, 74, 77, 78, 80, 95, 96, 100, 120]);
    cols.flat_map(|c| (1..=14).chain([16, 24]).map(move |r| (c, r)))
}

fn last(screen: &str) -> &str {
    screen.lines().last().unwrap().trim_end()
}

fn accent() -> Option<Color> {
    Theme::new(Depth::TrueColor).manual().fg
}

/// How many `F`, alone or of `Fixed`, are in the colour of a fan that stays so.
fn signs(buffer: &Buffer) -> usize {
    buffer.content.iter().filter(|c| c.symbol() == "F" && [Some(c.fg), Some(c.bg)].contains(&accent())).count()
}

#[test]
fn a_fixed_fan_says_so_at_every_size() {
    let mac_and = |setting| state([fan(0, setting), fan(1, Setting::Custom)]);
    let second = state([fan(0, Setting::Mac), fan(1, fixed(2600.0))]);
    let mut going = both_fixed();
    going.fans[1].now = Now::Taking;
    let mut unsigned = Vec::new();
    for (state, count) in [(mac_and(fixed(2500.0)), 1), (second, 1), (both_fixed(), 2), (going, 2)] {
        let mut together = window(mac(60.0), state.clone());
        together.together = true;
        for mut app in [window(mac(60.0), state.clone()), view(state.clone()), together] {
            // With icons where the most is to be fitted in.
            for icons in if app.together { vec![Icons::NONE, Icons::NERD] } else { vec![Icons::NONE] } {
                app.icons = icons;
                for (cols, rows) in sizes() {
                    let buffer = draw_buffer(&app, cols, rows);
                    if super::super::compact::is_full(buffer.area) {
                        // By the words to pick from: the panel's own words have the colour too.
                        let words = app.choices();
                        let lit = words.iter().filter(|w| w.mode == Mode::Fixed).filter(|w| {
                            let cell = &buffer[(w.area.x + 1, w.area.y)];
                            [Some(cell.fg), Some(cell.bg)].contains(&accent())
                        });
                        // All of them together have a line too.
                        if lit.count() < count {
                            unsigned.push(format!("full {cols}x{rows}"));
                        }
                        continue;
                    }
                    // No room for a letter: the speed has the colour. In one row, for two of them.
                    let coloured = cols <= 4 || rows == 1 && cols < 9 + count as u16;
                    let any = || buffer.content.iter().any(|c| c.symbol() != " " && Some(c.fg) == accent());
                    let seen = signs(&buffer);
                    // Cut off, the second fan has no speed either.
                    if !(seen == count || coloured && (any() || count == 1 && cols < 9)) {
                        unsigned
                            .push(format!("{count} of them, {seen} signs, {cols}x{rows}\n{}", draw(&app, cols, rows)));
                    }
                }
            }
        }
    }
    assert!(
        unsigned.is_empty(),
        "{} without, such as {}",
        unsigned.len(),
        unsigned[..unsigned.len().min(8)].join("\n")
    );
}

#[test]
fn the_small_signs_are_where_the_word_has_no_room() {
    let app = window(mac(60.0), both_fixed());
    for (cols, rows, line) in [
        (40, 7, " ▸1,349 rpm Fixed     1,495 rpm Fixed"),
        (18, 5, "▸1,349 F  1,495 F"),
        (40, 2, "▸⣷ Fan 0  1,349 rpm  Fixed  · 3 days"),
        (22, 2, "▸⣷ Fan 0  1,349 rpm F"),
        (12, 2, "▸⣷ 1,349F"),
        (11, 2, "⣷ 1,349 F"),
        (6, 2, "1,349F"),
        (5, 2, "1.3kF"),
        (4, 2, "1.3k"),
        (3, 2, "F"),
        (11, 1, "1.3kF 1.5kF"),
        (9, 1, "1.3k 1.5k"),
    ] {
        let screen = draw(&app, cols, rows);
        assert!(screen.lines().any(|l| l.trim_end() == line), "{cols}x{rows}\n{screen}");
    }
}

#[test]
fn no_number_is_cut_in_a_window_nor_in_what_it_is_told_first() {
    let mut greeted = apart(mac(60.0), ReadOnly::Connecting);
    hears(&mut greeted, both_fixed());
    assert!(greeted.notice.as_ref().unwrap().contains("1 is set to 2,600 rpm"));
    let known =
        ["1,349", "1,495", "1.3k", "1.5k", "2,500", "2,600", "0", "1", "3", "60", "34", "38", "60.0", "38.0", "33.6"];
    let mut together = window(mac(60.0), both_fixed());
    together.together = true;
    for app in [&greeted, &together, &view(both_fixed())] {
        for (cols, rows) in (4..56).flat_map(|c| (1..14).map(move |r| (c, r))) {
            let screen = draw(app, cols, rows);
            // Decimals and counts of the temperatures' own lines aside.
            for line in screen.lines().filter(|l| !l.contains(['●', '/']) && !l.contains("Other")) {
                let cut = cols < 9 && rows == 1;
                for word in line.split(|c: char| !(c.is_ascii_digit() || ",.k".contains(c))) {
                    let word = word.trim_matches([',', '.', 'k'].as_slice());
                    let whole = known.iter().any(|k| k.trim_end_matches('k') == word);
                    assert!(cut || word.is_empty() || whole, "{word:?} at {cols}x{rows}\n{screen}");
                }
            }
        }
    }
    assert_eq!(last(&draw(&greeted, 40, 7)), "fan 0 is set to 2,500 rpm for 3 days…");
    assert_eq!(last(&draw(&greeted, 22, 7)), "fan 0 is set to 2,500…");
}

#[test]
fn a_full_page_says_since_when_a_fan_is_fixed_and_that_it_stays() {
    let mut app = window(mac(60.0), both_fixed());
    assert_shows(&draw(&app, 120, 40), &["Fixed  Curve  → 2,500 · 3 days", " Fixed stays with no window open "]);
    for (cols, icons) in [(78, Icons::NONE), (80, Icons::NONE), (80, Icons::NERD)] {
        app.icons = icons;
        assert_shows(&draw(&app, cols, 24), &["2,500 3d", "2,600 3d", "stays with no window open"]);
    }
    app.icons = Icons::NONE;
    app.page = Page::Curve;
    assert_shows(&draw(&app, 120, 40), &["⣷ Fan 0  1,349 rpm   Fixed  · 3 days", "Fixed at 2,500 rpm · 3 days"]);
    assert_shows(&draw(&app, 120, 40), &["stays with no window open"]);
    app.page = Page::Overview;
    assert_shows(&draw(&app, 100, 6), &["→ 2,500 · 3d"]);
    let mut fresh = both_fixed();
    fresh.fans[0].since = Some(now());
    assert_shows(&draw(&window(mac(60.0), fresh), 120, 40), &["→ 2,500 · now", "→ 2,600 · 3 days"]);
    let curves = window(mac(60.0), state([fan(0, Setting::Custom), fan(1, Setting::Mac)]));
    assert_hides(&draw(&curves, 120, 40), &["no window open", "days"]);
}

#[test]
fn a_fan_left_low_on_a_hot_mac_is_warned_of() {
    let low = || state([fan(0, fixed(1500.0)), fan(1, Setting::Mac)]);
    let hot = window(mac(88.0), low());
    assert_eq!(last(&draw(&hot, 40, 7)), "fan 0 Fixed low, Mac over 85°");
    assert_shows(&draw(&hot, 80, 24), &["fan 0 is Fixed low while the Mac is over 85° · raise it or give it back"]);
    assert_eq!(
        last(&draw(&window(mac(88.0), state([fan(0, fixed(1500.0)), fan(1, fixed(1500.0))])), 40, 7)),
        "fans 0, 1 Fixed low, Mac over 85°"
    );
    // Where there is no row for that the sign is red.
    let red = Theme::new(Depth::TrueColor).error().fg;
    for (cols, rows) in sizes() {
        let buffer = draw_buffer(&hot, cols, rows);
        let told = buffer.content.iter().any(|c| c.symbol() != " " && (Some(c.fg) == red || Some(c.bg) == red));
        assert!(told, "{cols}x{rows}");
    }
    // Neither low nor hot alone; nor on a curve; nor without the daemon.
    let mut own = window(mac(88.0), low());
    own.remote = None;
    for app in [
        window(mac(84.0), low()),
        window(mac(88.0), state([fan(0, fixed(2400.0)), fan(1, Setting::Mac)])),
        window(mac(88.0), state([fan(0, Setting::Custom), fan(1, Setting::Mac)])),
        own,
    ] {
        assert_hides(&draw(&app, 40, 7), &["low"]);
    }
}

#[test]
fn what_is_wrong_with_a_fan_comes_before_what_the_daemon_has_to_say() {
    let low = |now| {
        let mut state = state([fan(0, fixed(1500.0)), fan(1, fixed(1500.0))]);
        state.fans[1].now = now;
        state
    };
    for (now, words) in [(Now::NotBack, "NOT BACK"), (Now::Elsewhere, "elsewhere"), (Now::Refused, "not held")] {
        let mut app = window(mac(88.0), low(now));
        app.notice = None;
        for (cols, rows) in [(40, 7), (40, 4), (30, 5)] {
            let screen = draw(&app, cols, rows);
            assert!(last(&screen).contains(words), "{cols}x{rows}\n{screen}");
        }
    }
    let smc = mac(88.0);
    for key in ["Tp0a", "Tp0b", "Tp0c", "Te05", "Te0H"] {
        smc.set_flt(key, 0.0);
    }
    let blind = window(smc, low(Now::Held));
    assert!(blind.snapshot().unwrap().cpu_lost);
    assert_eq!(last(&draw(&blind, 40, 7)), "no CPU temperature reads");
}

#[test]
fn why_the_fans_are_with_the_mac_and_until_when_is_said_whole() {
    let soon = Some(now() + 8 * 60 - 5);
    for (why, until, full, small) in [
        (
            Overruled::TakenTooOften,
            soon,
            "the Mac runs the fans · tried again in about 8 min",
            "switched too often · again in 8 min",
        ),
        (
            Overruled::NoTemperature,
            soon,
            "no CPU temperature reads: the Mac runs the fans",
            "no CPU °C · again in 8 min",
        ),
        (Overruled::Crashed, None, "install it again: the Mac runs the fans", "daemon failed · Mac runs the fans"),
        (Overruled::HotAgain, None, "fans at max until under 75° for 5 min", "fans at max until under 75° for 5 min"),
    ] {
        let mut app = apart(mac(60.0), ReadOnly::Connecting);
        hears(&mut app, overruled(why, until));
        // The notice of it does not stand before it.
        assert!(app.notice.is_some());
        assert_shows(&draw(&app, 80, 24), &[full]);
        assert_eq!(last(&draw(&app, 40, 7)), small);
        for (cols, rows) in sizes().filter(|(cols, rows)| *cols >= 23 && *rows >= 3) {
            let screen = draw(&app, cols, rows);
            assert!(!last(&screen).contains('…'), "{cols}x{rows}\n{screen}");
        }
        if why != Overruled::HotAgain {
            assert_shows(&draw(&app, 120, 40), &["set to Fixed"]);
        }
    }
    let mut refused = both_fixed();
    (refused.fans[1].now, refused.fans[1].again) = (Now::NotLetGo, Some(now() + 115));
    for app in [window(mac(60.0), refused.clone()), view(refused)] {
        assert_shows(&draw(&app, 80, 24), &["fan 1 not held: the firmware kept it · tried again in about 2 min"]);
        assert_eq!(last(&draw(&app, 40, 7)), "fan 1 not held · again in 2 min");
    }
    assert_eq!((until(now(), ""), until(now().saturating_sub(9), "about ")), ("soon".into(), "soon".into()));
}

#[test]
fn a_window_without_control_says_why_and_names_no_key_for_a_fan() {
    let newer = Hello { protocol: 99, version: "9.0.0".into() };
    let older = Hello { protocol: 0, version: "0.1.0".into() };
    for (why, small) in [
        (Apart::NoDaemon, "view only: install the daemon to control"),
        (Apart::NotAllowed, "view only: the daemon is another user's"),
        (Apart::OtherProtocol(newer), "view only: update anemo to control"),
        (Apart::OtherProtocol(older), "view only: update the daemon to control"),
        (Apart::TooMany, "view only: too many windows are open"),
        (Apart::Unusable("no".into()), "view only: anemo daemon status tells why"),
    ] {
        let mut app = unserved(why);
        app.notice = None;
        assert_eq!(last(&draw(&app, 40, 7)), small);
        for (cols, rows) in sizes().filter(|(cols, rows)| *cols >= 12 && *rows >= 3) {
            let screen = draw(&app, cols, rows);
            assert_hides(&screen, &["space", "j/k", "+/-", "x max", "a Mac"]);
            assert!(!last(&screen).contains('…'), "{cols}x{rows}\n{screen}");
        }
    }
    // A fan the daemon had reads held: not by another app, as far as is known.
    let smc = mac(60.0);
    smc.set_u8("F0Md", 1);
    let mut lost = window(smc, both_fixed());
    lost.on_news(News::Apart(Apart::Lost), Instant::now());
    lost.notice = None;
    assert_eq!(last(&draw(&lost, 40, 7)), "view only: no answer from the daemon");
    assert_shows(&draw(&lost, 80, 24), &["no answer from the anemo daemon yet", "still held"]);
    assert_hides(&draw(&lost, 80, 24), &["elsewhere"]);
}

#[test]
fn a_daemon_that_is_started_anew_is_not_taken_for_another_anemo() {
    for why in [ReadOnly::Connecting, ReadOnly::View] {
        let smc = mac(60.0);
        smc.set_u8("F0Md", 1);
        let mut app = apart(smc, why);
        hears(&mut app, both_fixed());
        let now = Instant::now();
        app.on_news(News::Apart(Apart::Lost), now);
        app.notice = None;
        // It runs already, and has not said what it is.
        app.other_anemo = Some(Other::Anemo);
        app.watch_remote(now + NONE_AFTER - Duration::from_millis(1), || true);
        for (cols, rows) in sizes().chain([(140, 40)]) {
            assert_hides(&draw(&app, cols, rows), &["another anemo", "by another app"]);
        }
        // It has had its time: whoever runs is no daemon.
        app.watch_remote(now + NONE_AFTER, || true);
        assert_shows(&draw(&app, 140, 40), &["another anemo runs and may hold it"]);
    }
}

#[test]
fn the_offer_is_whole_at_every_size_that_makes_it() {
    let mut app = unserved(Apart::NoDaemon);
    let mut made = 0;
    let whole = |app: &App| {
        let said = offered(app).unwrap();
        [vec![said.long], said.short].concat()
    };
    for page in [Page::Overview, Page::Curve] {
        for (cols, rows) in sizes() {
            app.page = page;
            draw(&app, cols, rows);
            press(&mut app, KeyCode::Char(if page == Page::Curve { 'f' } else { 'x' }));
            if app.offer {
                let screen = draw(&app, cols, rows);
                assert!(whole(&app).iter().any(|w| last(&screen).trim() == w), "{cols}x{rows}\n{screen}");
                made += 1;
                press(&mut app, KeyCode::Char('n'));
                assert!(!app.offer && !app.install);
            }
        }
    }
    assert!(made > 700, "{made}");
    draw(&app, 40, 7);
    app.page = Page::Overview;
    draw(&app, 40, 7);
    press(&mut app, KeyCode::Char('x'));
    // Made there, it stays whole as the pane gets smaller.
    for (cols, rows) in sizes().filter(|(cols, _)| *cols >= 4) {
        let screen = draw(&app, cols, rows);
        assert!(whole(&app).iter().any(|w| last(&screen).trim() == w), "{cols}x{rows}\n{screen}");
    }
    assert_eq!(last(&draw(&app, 40, 7)), "install the daemon? y yes · n no");
    // It covers no fan where there are as many rows as fans.
    assert_shows(&draw(&app, 40, 2), &["1,349", "1,495", "install the daemon? y yes · n no"]);
    assert_shows(
        &draw(&app, 80, 24),
        &["install the anemo daemon to control the fans? y yes, with your password · n no"],
    );
    press(&mut app, KeyCode::Char('y'));
    assert!(app.install);
}

#[test]
fn the_help_and_the_header_tell_of_the_daemon() {
    let mut app = window(mac(60.0), both_fixed());
    app.help = true;
    let screen = draw(&app, 80, 40);
    assert_shows(&screen, &["stays with no window open and after a restart", "no faster with heat until 95°"]);
    assert_hides(&screen, &["--restore", "the daemon is anemo"]);
    app.on_news(News::Connected(Hello { version: "9.9.9".into(), ..Hello::own() }), Instant::now());
    app.on_news(News::State(both_fixed()), Instant::now());
    assert_shows(&draw(&app, 80, 40), &["the daemon is anemo 9.9.9", "anemo daemon install"]);
    app.help = false;
    assert_shows(&draw(&app, 120, 40), &["daemon 9.9.9 · every 1s", "? help"]);
    let mut none = unserved(Apart::NoDaemon);
    none.help = true;
    assert_shows(&draw(&none, 80, 40), &["a key for a fan offers to install the daemon"]);
}

#[test]
fn since_when_it_is_so_asks_for_no_frames() {
    let smc = mac(60.0);
    for key in ["F0Ac", "F1Ac"] {
        smc.set_flt(key, 0.0);
    }
    let app = window(smc, both_fixed());
    for (cols, rows) in [(40, 7), (12, 2), (100, 6), (120, 40)] {
        draw(&app, cols, rows);
        assert!(!app.spin_drawn() && !app.spins_anew(), "{cols}x{rows}");
    }
}

#[test]
fn a_fan_switched_too_often_waits_and_is_no_failure() {
    let mut state = both_fixed();
    (state.fans[1].now, state.fans[1].again) = (Now::TakenTooOften, Some(now() + 8 * 60 - 5));
    let mut told = apart(mac(60.0), ReadOnly::Connecting);
    hears(&mut told, state.clone());
    assert!(told.notice.as_ref().unwrap().contains("waits"));
    let mut answered = window(mac(60.0), state.clone());
    answered.notice = Some(refused_words(Refusal::NotYet).into());
    for app in [told, answered, view(state)] {
        assert_shows(&draw(&app, 80, 24), &["fan 1 waits: switched too often · held in about 8 min", "set Fixed"]);
        assert_eq!(last(&draw(&app, 40, 7)), "fan 1 waits · held in 8 min");
        let red = Theme::new(Depth::TrueColor).error().fg;
        for (cols, rows) in sizes() {
            let buffer = draw_buffer(&app, cols, rows);
            assert!(!buffer.content.iter().any(|c| Some(c.fg) == red && c.symbol() != " "), "{cols}x{rows}");
            if cols >= 12 && rows >= 3 {
                let screen = draw(&app, cols, rows);
                assert!(last(&screen).contains("waits"), "{cols}x{rows}\n{screen}");
            }
        }
    }
}

#[test]
fn that_the_other_fans_were_not_read_is_not_lost_where_there_is_little_room() {
    let mut app = window(mac(60.0), state([fan(0, fixed(2500.0)), fan(1, Setting::Mac)]));
    app.notice = Some(refused_words(Refusal::OthersUnread).into());
    for (cols, rows) in sizes().filter(|(cols, rows)| *cols >= 12 && *rows >= 3) {
        let screen = draw(&app, cols, rows);
        assert!(last(&screen).contains("other") && last(&screen).contains("Mac"), "{cols}x{rows}\n{screen}");
        assert!(!last(&screen).contains('…'), "{cols}x{rows}\n{screen}");
    }
}

#[test]
fn before_the_daemons_first_word_nothing_looks_wrong() {
    let smc = || {
        let smc = mac(60.0);
        ["F0Md", "F1Md", "Ftst"].iter().for_each(|key| smc.set_u8(key, 1));
        smc
    };
    for why in [ReadOnly::Connecting, ReadOnly::View] {
        let mut app = apart(smc(), why);
        for page in Page::ALL {
            app.page = page;
            for (cols, rows) in sizes() {
                let screen = draw(&app, cols, rows);
                assert_hides(&screen, &["elsewhere", "held", "no answer", "view only: "]);
                assert!(!screen.contains('!'), "{cols}x{rows}\n{screen}");
            }
        }
        // A key is answered all the same.
        app.page = Page::Overview;
        draw(&app, 40, 7);
        press(&mut app, KeyCode::Char('x'));
        assert!(last(&draw(&app, 40, 7)).contains("only"), "{}", draw(&app, 40, 7));
        // Once it is known that none answers it is said.
        app.notice = None;
        app.on_news(News::Apart(Apart::Lost), Instant::now());
        assert_shows(&draw(&app, 80, 24), &[if why == ReadOnly::View { "elsewhere" } else { "still held" }]);
    }
}

#[test]
fn the_help_names_the_key_for_the_install_only_where_that_is_offered() {
    let note = "a key for a fan offers to install the daemon";
    let mut barred = unserved(Apart::NotAllowed);
    barred.on_news(News::Apart(Apart::Lost), Instant::now());
    barred.watch_remote(Instant::now() + Duration::from_secs(5), || false);
    assert_eq!(barred.read_only(), Some(ReadOnly::NoDaemon), "its daemon is gone");
    let mut no_terminal = unserved(Apart::NoDaemon);
    no_terminal.can_install = false;
    let cases = [
        (unserved(Apart::NoDaemon), true),
        (barred, false),
        (no_terminal, false),
        (unserved(Apart::TooMany), false),
        (window(mac(60.0), both_fixed()), false),
    ];
    for (mut app, offers) in cases {
        app.help = true;
        assert_eq!(draw(&app, 80, 40).contains(note), offers);
        // As the key itself has it.
        app.help = false;
        draw(&app, 80, 40);
        press(&mut app, KeyCode::Char('x'));
        assert_eq!(app.offer, offers);
    }
}

#[test]
fn a_key_that_does_nothing_says_why_on_every_page_that_takes_it() {
    let newer = Hello { protocol: 99, version: "9.0.0".into() };
    for why in [Apart::Lost, Apart::NotAllowed, Apart::OtherProtocol(newer), Apart::TooMany] {
        let mut app = window(mac(60.0), both_fixed());
        app.on_news(News::Apart(why), Instant::now());
        for (page, keys) in [(Page::Overview, "x+aA"), (Page::Curve, "kfp")] {
            app.page = page;
            for (cols, rows) in sizes().filter(|(cols, rows)| *cols >= 12 && *rows >= 3) {
                for key in keys.chars() {
                    app.notice = None;
                    draw(&app, cols, rows);
                    press(&mut app, KeyCode::Char(key));
                    let said = app.notice.clone().unwrap();
                    if said == crate::app::TOO_SMALL {
                        continue;
                    }
                    let screen = draw(&app, cols, rows);
                    let words = read_only(&app, app.read_only().unwrap());
                    let forms = [vec![words.long], words.short].concat();
                    assert!(forms.iter().any(|w| last(&screen).trim() == w), "{key} {cols}x{rows}\n{screen}");
                }
            }
        }
    }
}

#[test]
fn an_answer_to_the_key_a_warning_asks_for_comes_before_it() {
    let warned = || window(mac(88.0), state([fan(0, fixed(1500.0)), fan(1, Setting::Mac)]));
    let mut unasked = warned();
    unasked.notice = Some("fan 0 is set to 1,500 rpm for 3 days, with or without a window".into());
    assert!(last(&draw(&unasked, 40, 7)).contains("Fixed low"), "what nobody asked for does not hide it");
    for (answer, small) in [
        (Refusal::NotSaved, "the daemon could not save that"),
        (Refusal::HandedBackNotSaved, "handed back, not saved"),
        (Refusal::Busy, "the daemon is busy: nothing was changed"),
        (Refusal::Changed, "another window changed it meanwhile"),
    ] {
        let mut app = warned();
        draw(&app, 40, 7);
        app.on_key(crossterm::event::KeyEvent::new(KeyCode::Char('+'), crossterm::event::KeyModifiers::NONE))
            .into_iter()
            .for_each(|asked| app.ask(asked));
        assert!(app.next_request().is_some());
        app.on_news(News::Answer(Err(answer)), Instant::now());
        assert_eq!(last(&draw(&app, 40, 7)), small);
        for page in [Page::Overview, Page::Curve] {
            app.page = page;
            assert_shows(&draw(&app, 100, 24), &[refused_words(answer)]);
        }
        app.page = Page::Overview;
        // Until the next key.
        press(&mut app, KeyCode::Char('w'));
        assert!(last(&draw(&app, 40, 7)).contains("Fixed low"));
    }
    let mut unsent = warned();
    unsent.not_sent(crate::daemon::remote::client::NotSent::Waiting);
    assert_eq!(last(&draw(&unsent, 40, 7)), "the daemon did not take that");
}

#[test]
fn a_moments_heat_is_no_warning() {
    let mut app = window(mac(60.0), state([fan(0, fixed(1500.0)), fan(1, Setting::Mac)]));
    let hot = || anemo_core::sample::Sampler::discover(mac(94.0)).unwrap().sample(Instant::now());
    app.on_snapshot(hot(), 0);
    assert_hides(&draw(&app, 40, 7), &["low"]);
    (0..30).for_each(|_| app.on_snapshot(hot(), 0));
    assert_shows(&draw(&app, 40, 7), &["fan 0 Fixed low"]);
}

#[test]
fn the_offer_leaves_what_did_not_go_back_in_view() {
    let mut app = unserved(Apart::NoDaemon);
    app.other_anemo = Some(Other::Daemon(crate::app::Daemons { stuck: vec![0], ..Default::default() }));
    draw(&app, 40, 7);
    press(&mut app, KeyCode::Char('x'));
    assert!(app.offer);
    for (cols, rows) in sizes().filter(|(cols, rows)| *cols >= 12 && *rows >= 3) {
        let screen = draw(&app, cols, rows);
        assert!(last(&screen).contains("go back") || last(&screen).contains("NOT BACK"), "{cols}x{rows}\n{screen}");
        assert!(rows < 4 || screen.contains("y/n") || screen.contains("y yes"), "{cols}x{rows}\n{screen}");
    }
}

#[test]
fn a_fan_that_heat_has_at_its_maximum_was_not_set_so_days_ago() {
    let app = window(mac(88.0), overruled(Overruled::HotAgain, None));
    for (cols, rows) in [(120, 40), (100, 6), (80, 24)] {
        assert_hides(&draw(&app, cols, rows), &["3 days", "3d"]);
    }
    let cause = window(mac(60.0), overruled(Overruled::NoTemperature, Some(now() + 400)));
    assert_eq!(last(&draw(&cause, 24, 7)), "no CPU °C");
}

#[test]
fn the_sign_alone_has_nothing_that_turns_beside_it() {
    let app = window(mac(60.0), both_fixed());
    draw(&app, 3, 2);
    assert!(!app.spin_drawn());
    draw(&app, 12, 2);
    assert!(app.spin_drawn());
}
