//! Windows on a real socket, with a daemon that answers when the test has it.

use std::fs;
use std::os::unix::fs::MetadataExt as _;
use std::path::Path;
use std::sync::Arc;

use anemo_core::curve::Preset;
use anemo_core::sample::Sampler;
use anemo_core::smc::fake::FakeSmc;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use tokio::sync::mpsc;

use super::*;
use crate::config::{self, Curves};
use crate::daemon::remote::apply;
use crate::daemon::remote::client::Client;
use crate::daemon::remote::server::{Asks, Server, Who};
use crate::daemon::remote::wire::{Ask, PROTOCOL};
use crate::device::{Command, Device, Message};
use crate::edits::{CurveFiles, Edits};
use crate::settings::Settings;
use crate::system_curves::Place;
use crate::tests::Folder;
use crate::theme::{Depth, Theme};
use crate::{Inbox, Window, ui};

/// Only what never comes takes so long, however slow the machine.
const LONG: Duration = Duration::from_secs(60);
/// What is not to come has this long to do so all the same.
const SHORT: Duration = Duration::from_millis(100);

fn me(dir: &Path) -> u32 {
    fs::metadata(dir).unwrap().uid()
}

struct Daemon {
    server: Server,
    asks: Asks,
    settings: Settings,
    overruled: Option<Overruled>,
    now: Option<Now>,
    runtime: tokio::runtime::Runtime,
}

impl Daemon {
    fn start(dir: &Path, settings: Settings) -> Daemon {
        let (server, asks) = Server::start(dir, Who { owner: me(dir), user: None }).unwrap();
        let runtime = tokio::runtime::Builder::new_current_thread().enable_time().build().unwrap();
        let daemon = Daemon { server, asks, settings, overruled: None, now: None, runtime };
        daemon.publish();
        daemon
    }

    fn publish(&self) {
        let fan = |index| {
            let fan = self.settings.fan(index);
            let now = if fan.setting == Setting::Mac { Now::Mac } else { self.now.unwrap_or(Now::Held) };
            let (setting, since) = (Some(fan.setting), fan.since);
            wire::Fan { index, setting, curve: fan.curve, since, now, along: None, again: None }
        };
        let revision = self.settings.revision();
        self.server.publish(&State { revision, fans: vec![fan(0), fan(1)], overruled: self.overruled, until: None });
    }

    fn asked_within(&mut self, within: Duration) -> Option<Ask> {
        let asks = &mut self.asks;
        self.runtime.block_on(async { tokio::time::timeout(within, asks.next()).await.ok().flatten() })
    }

    fn asked(&mut self) -> Ask {
        self.asked_within(LONG).expect("a request")
    }

    fn quiet(&mut self) -> bool {
        self.asked_within(SHORT).is_none()
    }

    /// Does it as the real one: writes, publishes, answers.
    fn answer(&mut self, ask: Ask) -> Request {
        let answer = apply(&self.settings, &ask.request, 2, 7).map(|new| {
            self.settings = new;
            self.publish();
            self.settings.revision()
        });
        ask.answer.send(answer).unwrap();
        ask.request
    }

    /// Another window has this changed.
    fn change(&mut self, fan: u8, setting: Setting, curve: Option<Curve>) {
        self.settings = self.settings.with_fan(fan, setting, curve, 9).unwrap();
        self.publish();
    }
}

struct Pane {
    app: App,
    window: Window,
    news: mpsc::UnboundedReceiver<News>,
    runtime: tokio::runtime::Runtime,
}

impl Pane {
    fn open(dir: &Path, view: bool) -> Pane {
        let mut app = App::new(Default::default(), Duration::from_secs(1), Theme::new(Depth::TrueColor));
        app.set_control(Err(if view { ReadOnly::View } else { ReadOnly::Connecting }), false);
        app.follow_daemon();
        app.on_snapshot(Sampler::discover(FakeSmc::m3_pro()).unwrap().sample(Instant::now()), 0);
        let (tell, news) = mpsc::unbounded_channel();
        let client = Client::start(dir, me(dir), move |news| drop(tell.send(news))).unwrap();
        let window = Window { client, marker: dir.join("owned"), installed: || None };
        let runtime = tokio::runtime::Builder::new_current_thread().enable_time().build().unwrap();
        Pane { app, window, news, runtime }
    }

    /// One that has heard how things stand.
    fn connected(dir: &Path) -> Pane {
        let mut pane = Pane::open(dir, false);
        pane.until(|app| app.control().is_some());
        pane.app.notice = None;
        pane
    }

    fn hears(&mut self) {
        let news = &mut self.news;
        let news = self.runtime.block_on(async { tokio::time::timeout(LONG, news.recv()).await });
        self.app.on_news(news.expect("news").unwrap(), Instant::now());
        self.window.send(&mut self.app);
    }

    #[track_caller]
    fn until(&mut self, so: impl Fn(&App) -> bool) {
        while !so(&self.app) {
            self.hears();
        }
    }

    /// Until nothing it asked for is without an answer.
    fn settled(&mut self) {
        self.until(|app| !app.remote.as_ref().unwrap().wishes());
    }

    fn press(&mut self, code: KeyCode) {
        let asked = self.app.on_key(KeyEvent::new(code, KeyModifiers::NONE));
        self.act(asked);
    }

    fn act(&mut self, asked: Option<Asked>) {
        asked.into_iter().for_each(|asked| self.app.ask(asked));
        self.window.send(&mut self.app);
    }

    fn mouse(&mut self, kind: MouseEventKind, (column, row): (u16, u16)) {
        let asked = self.app.on_mouse(MouseEvent { kind, column, row, modifiers: KeyModifiers::NONE });
        self.act(asked);
    }

    fn shown(&self, fan: usize) -> Shown {
        self.app.shown(&self.app.snapshot().unwrap().fans[fan])
    }

    fn says(&self) -> &str {
        self.app.notice.as_deref().unwrap_or_default()
    }

    fn draw(&self, width: u16, height: u16) -> String {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal.draw(|frame| ui::render(frame, &self.app)).unwrap();
        terminal.backend().to_string()
    }
}

fn fixed(rpm: f64) -> Setting {
    Setting::Fixed(Rpm::new(rpm).unwrap())
}

fn set(fan: u8, setting: Setting) -> Request {
    Request::Set { fan, setting, edit: None }
}

fn with(fan: u8, setting: Setting) -> Settings {
    Settings::default().with_fan(fan, setting, None, 1).unwrap()
}

#[test]
fn a_key_is_a_request_and_the_screen_shows_what_the_daemon_says() {
    let dir = Folder::new();
    let mut daemon = Daemon::start(&dir, with(0, fixed(2000.0)));
    let (mut one, mut other) = (Pane::connected(&dir), Pane::connected(&dir));
    assert_eq!(one.shown(0), Shown::In(Mode::Fixed, Some(2000.0)));
    one.press(KeyCode::Char('+'));
    let ask = daemon.asked();
    assert_eq!(ask.request, set(0, fixed(2100.0)));
    assert_eq!(one.shown(0), Shown::In(Mode::Fixed, Some(2000.0)), "it is not so yet");
    // Every press counts, though none has its answer, and all but the newest are passed over.
    one.press(KeyCode::Char('+'));
    one.press(KeyCode::Char('+'));
    daemon.answer(ask);
    one.until(|app| app.fan_control(0) == Some(FanControl::Held { target: 2100.0 }));
    one.hears();
    let ask = daemon.asked();
    assert_eq!(daemon.answer(ask), set(0, fixed(2300.0)));
    for pane in [&mut one, &mut other] {
        pane.until(|app| app.fan_control(0) == Some(FanControl::Held { target: 2300.0 }));
    }
    one.settled();
    // The last one to ask has it.
    other.press(KeyCode::Char('a'));
    let ask = daemon.asked();
    assert_eq!(daemon.answer(ask), set(0, Setting::Mac));
    one.until(|app| app.fan_control(0) == Some(FanControl::System));
    assert_eq!(one.shown(0), Shown::In(Mode::Mac, None));
    assert!(!one.app.owns_any() && !other.app.owns_any(), "there is nothing for a window to hand back");
}

#[test]
fn every_kind_of_key_becomes_its_request() {
    let dir = Folder::new();
    let mut daemon = Daemon::start(&dir, with(1, Setting::Custom));
    let mut pane = Pane::connected(&dir);
    let fans = pane.app.snapshot().unwrap().fans.clone();
    let turns = hundreds(fans[0].actual.unwrap()).clamp(fans[0].min.unwrap(), fans[0].max.unwrap());
    let (_, high) = pane.app.shared_range().unwrap();
    let each = |setting| vec![set(0, setting), set(1, setting)];
    let cases: [(&[char], Vec<Request>); 6] = [
        (&[' '], vec![set(0, fixed(turns))]),
        (&['x'], vec![set(0, fixed(fans[0].max.unwrap()))]),
        (&[' '], vec![set(0, Setting::Custom)]),
        (&['j', 'j', 'x'], each(fixed(high))),
        (&['-'], each(fixed((high - 100.0).round()))),
        (&['A'], vec![Request::AllMac]),
    ];
    for (keys, requests) in cases {
        keys.iter().for_each(|key| pane.press(KeyCode::Char(*key)));
        for request in requests {
            let ask = daemon.asked();
            assert_eq!(daemon.answer(ask), request, "{keys:?}");
            pane.hears();
            pane.hears();
        }
        pane.settled();
        assert!(daemon.quiet(), "{keys:?}");
    }
    assert!(daemon.settings.fans().all(|(_, fan)| fan.setting == Setting::Mac));
}

#[test]
fn a_dragged_handle_is_at_the_pointer_and_only_the_newest_speed_goes() {
    let dir = Folder::new();
    let mut daemon = Daemon::start(&dir, with(0, fixed(2000.0)));
    let mut pane = Pane::connected(&dir);
    pane.draw(140, 40);
    let slider = pane.app.sliders()[0];
    let at = |column: u16| (slider.bar.x + column, slider.bar.y);
    pane.mouse(MouseEventKind::Down(MouseButton::Left), at(3));
    assert!(daemon.quiet(), "a press alone sets nothing");
    let mut last = 0.0;
    for column in 4..slider.bar.width {
        pane.mouse(MouseEventKind::Drag(MouseButton::Left), at(column));
        last = slider.rpm_at(slider.bar.x + column);
        assert_eq!(pane.app.thumb(slider.slides), Some(last));
    }
    pane.mouse(MouseEventKind::Up(MouseButton::Left), at(slider.bar.width - 1));
    assert_eq!(pane.app.thumb(slider.slides), Some(last), "let go before any answer");
    let ask = daemon.asked();
    assert_eq!(daemon.answer(ask), set(0, fixed(slider.rpm_at(slider.bar.x + 4))));
    pane.hears();
    pane.hears();
    assert_eq!(pane.app.thumb(slider.slides), Some(last));
    let ask = daemon.asked();
    assert_eq!(daemon.answer(ask), set(0, fixed(last)));
    pane.settled();
    assert!(daemon.quiet(), "what lay between is passed over");
    // Rounded to whole rpm on the way.
    assert!((pane.app.thumb(slider.slides).unwrap() - last).abs() < 1.0);
}

#[test]
fn what_is_asked_without_a_daemon_is_dropped_and_said_and_never_comes_later() {
    let dir = Folder::new();
    let mut daemon = Daemon::start(&dir, with(0, fixed(2000.0)));
    let mut pane = Pane::connected(&dir);
    pane.press(KeyCode::Char('+'));
    let _unanswered = daemon.asked();
    pane.press(KeyCode::Char('+'));
    drop(daemon);
    pane.until(|app| app.read_only() == Some(ReadOnly::Connecting));
    assert!(pane.says().contains("may be done or not"), "{}", pane.says());
    let curve = pane.app.curves.fan(0).curve;
    for (page, key) in [('1', 'x'), ('1', 'A'), ('3', 'k'), ('3', 'f')] {
        pane.press(KeyCode::Char(page));
        pane.press(KeyCode::Char(key));
        assert_eq!(pane.says(), ReadOnly::Connecting.words(), "{key}");
    }
    assert_eq!(pane.app.curves.fan(0).curve, curve, "nor does it look edited");
    let mut daemon = Daemon::start(&dir, with(0, fixed(2000.0)));
    pane.until(|app| app.control().is_some());
    assert_eq!(pane.says(), "", "that it is not connected is over");
    assert!(daemon.quiet());
    pane.press(KeyCode::Char('1'));
    pane.press(KeyCode::Char('+'));
    let ask = daemon.asked();
    assert_eq!(daemon.answer(ask), set(0, fixed(2100.0)));
}

#[test]
fn an_edit_does_not_write_over_another_windows_curve() {
    let dir = Folder::new();
    let mut daemon = Daemon::start(&dir, with(0, Setting::Custom));
    let mut pane = Pane::connected(&dir);
    pane.press(KeyCode::Char('3'));
    pane.press(KeyCode::Char('k'));
    pane.press(KeyCode::Char('k'));
    let edited = pane.app.curves.fan(0).curve;
    let first = daemon.asked();
    // Something else changed meanwhile: it is asked again, and neither edit is lost.
    daemon.change(1, fixed(2000.0), None);
    daemon.answer(first);
    let revision = daemon.settings.revision();
    pane.until(|app| matches!(app.remote.as_ref().unwrap().sent, Some(Sent::Set { seen, .. }) if seen == revision));
    let again = daemon.asked();
    let Request::Set { fan: 0, setting: Setting::Custom, edit: Some(edit) } = &again.request else {
        panic!("{:?}", again.request)
    };
    assert_eq!((&edit.curve, edit.seen), (&edited, daemon.settings.revision()));
    daemon.answer(again);
    pane.settled();
    assert_eq!((daemon.settings.fan(0).curve, pane.says()), (edited, ""));

    // This very curve: theirs stays, on the screen too, and that is said.
    pane.press(KeyCode::Char('j'));
    let mine = daemon.asked();
    pane.press(KeyCode::Char('j'));
    daemon.change(0, Setting::Custom, Some(Preset::Cool.curve()));
    daemon.answer(mine);
    pane.settled();
    assert!(daemon.quiet());
    assert_eq!(daemon.settings.fan(0).curve, Preset::Cool.curve());
    assert_eq!(pane.app.curves.fan(0).curve, Preset::Cool.curve());
    assert!(pane.says().contains("another window changed the curve of fan 0"), "{}", pane.says());
    // On from theirs, which is seen now.
    pane.press(KeyCode::Char('p'));
    let ask = daemon.asked();
    daemon.answer(ask);
    pane.settled();
    assert_ne!(daemon.settings.fan(0).curve, Preset::Cool.curve());
    // With nothing of its own on the way it is told all the same.
    pane.app.notice = None;
    daemon.change(0, Setting::Custom, Some(Preset::Cool.curve()));
    pane.until(|app| app.notice.is_some());
    assert_eq!(pane.app.curves.fan(0).curve, Preset::Cool.curve());
}

#[test]
fn an_edit_of_a_curve_that_is_not_followed_leaves_the_fan_as_it_is() {
    let dir = Folder::new();
    let mut daemon = Daemon::start(&dir, with(0, fixed(2000.0)));
    let mut pane = Pane::connected(&dir);
    pane.press(KeyCode::Char('3'));
    pane.press(KeyCode::Char('p'));
    // And one asked for all at once keeps the edit that waits behind another.
    pane.press(KeyCode::Char('p'));
    pane.press(KeyCode::Char('1'));
    pane.press(KeyCode::Char('A'));
    let edited = pane.app.curves.fan(0).curve;
    let ask = daemon.asked();
    let request = daemon.answer(ask);
    assert!(matches!(request, Request::Set { setting, edit: Some(_), .. } if setting == fixed(2000.0)));
    pane.until(|app| app.remote.as_ref().unwrap().sent == Some(Sent::AllMac));
    for _ in 0..2 {
        let ask = daemon.asked();
        daemon.answer(ask);
        pane.hears();
        pane.hears();
    }
    pane.settled();
    let fan = daemon.settings.fan(0);
    assert_eq!((fan.setting, fan.curve), (Setting::Mac, edited));
}

#[test]
fn a_view_never_asks_for_anything_and_shows_what_the_daemon_does() {
    let dir = Folder::new();
    let mut daemon = Daemon::start(&dir, with(0, fixed(2000.0)));
    let mut pane = Pane::open(&dir, true);
    pane.until(|app| app.remote.as_ref().unwrap().state().is_some());
    assert_eq!(pane.shown(0), Shown::In(Mode::Fixed, Some(2000.0)));
    assert!(pane.app.is_the_daemons(0) && !pane.app.is_the_daemons(1));
    for page in ['1', '3'] {
        for key in "+-xaA fkpndy".chars() {
            pane.press(KeyCode::Char(page));
            pane.press(KeyCode::Char(key));
        }
        assert_eq!(pane.says(), "", "the last one, y, means nothing");
        pane.press(KeyCode::Char('A'));
    }
    // Not even when it is asked for behind the keys.
    pane.app.ask(Asked::ReleaseAll);
    pane.window.send(&mut pane.app);
    assert!(daemon.quiet());
    assert_eq!((pane.app.read_only(), pane.app.install), (Some(ReadOnly::View), false));
}

#[test]
fn one_failed_connection_is_not_no_daemon_and_then_the_install_is_offered() {
    let dir = Folder::new();
    for (there, why) in [(false, ReadOnly::NoDaemon), (true, ReadOnly::DaemonDown)] {
        let mut pane = Pane::open(&dir, false);
        (pane.app.can_install, pane.app.daemon) = (true, there);
        let began = Instant::now();
        pane.hears();
        let none = || false;
        pane.app.watch_remote(began, none);
        pane.press(KeyCode::Char('x'));
        assert!(!pane.app.offer && pane.says() == ReadOnly::Connecting.words(), "{}", pane.says());
        let after = if there { DOWN_AFTER } else { NONE_AFTER };
        pane.app.watch_remote(began + after - Duration::from_millis(1), none);
        assert_eq!(pane.app.read_only(), Some(ReadOnly::Connecting));
        pane.app.watch_remote(Instant::now() + after, none);
        assert_eq!(pane.app.read_only(), Some(why));
        // Offered by a key for a fan; any key but one is a no, and does nothing else.
        for (key, installs) in [(KeyCode::Esc, false), (KeyCode::Char('x'), false), (KeyCode::Char('y'), true)] {
            pane.press(KeyCode::Char('x'));
            assert!(pane.app.offer && pane.says() == OFFER);
            pane.press(key);
            assert_eq!((pane.app.offer, pane.app.install, pane.app.quit), (false, installs, false), "{key:?}");
        }
        pane.app.install = false;
        // Without a terminal for the password it is only said.
        pane.app.can_install = false;
        pane.press(KeyCode::Char('x'));
        assert!(!pane.app.offer && pane.says() == why.words());
        // Where the pick cannot be seen a key for a fan is none.
        pane.app.can_install = true;
        pane.draw(6, 2);
        pane.press(KeyCode::Char('x'));
        assert!(!pane.app.offer && pane.says() == crate::app::TOO_SMALL);
        // The daemon is there after all.
        let daemon = Daemon::start(&dir, Settings::default());
        pane.app.refuse(why);
        pane.until(|app| app.control().is_some());
        assert!(!pane.app.offer, "there is nothing to install any more");
        drop(daemon);
    }
}

#[test]
fn why_there_is_no_control_is_told_and_a_daemon_that_left_a_fan_too() {
    let mut app = App::new(Default::default(), Duration::from_secs(1), Theme::new(Depth::TrueColor));
    app.set_control(Err(ReadOnly::Connecting), false);
    app.follow_daemon();
    let now = Instant::now();
    let of = |protocol, version: &str| Apart::OtherProtocol(Hello { protocol, version: version.into() });
    let cases = [
        (of(PROTOCOL - 1, "0.5.0"), ReadOnly::OtherProtocol, true),
        // It would put an older one in its place.
        (of(PROTOCOL + 1, "9.0.0"), ReadOnly::NewerDaemon, false),
        (Apart::NotAllowed, ReadOnly::NotAllowed, false),
        (Apart::TooMany, ReadOnly::TooMany, false),
        (Apart::Unusable("no".into()), ReadOnly::Unusable, false),
    ];
    app.can_install = true;
    for (apart, why, offers) in cases {
        app.on_news(News::Apart(apart), now);
        assert_eq!(app.read_only(), Some(why));
        app.refuse(why);
        assert_eq!(app.offer, offers, "{why:?}");
        app.watch_remote(now + LEFT_AFTER, || true);
        assert_eq!(app.read_only(), Some(why), "there is a daemon");
    }
    app.on_news(News::Apart(Apart::Lost), now);
    app.watch_remote(now + LEFT_AFTER - Duration::from_secs(1), || panic!("not looked for yet"));
    assert_eq!(app.read_only(), Some(ReadOnly::NoDaemon));
    app.watch_remote(now + LEFT_AFTER, || true);
    assert_eq!(app.read_only(), Some(ReadOnly::LeftHeld));
    app.watch_remote(now + LEFT_AFTER + LOOK_EVERY, || false);
    assert_eq!(app.read_only(), Some(ReadOnly::NoDaemon));
    app.refuse(ReadOnly::NoDaemon);
    assert!(!app.offer, "it was another user's daemon a moment ago");
}

#[test]
fn an_offer_ends_with_its_reason_and_each_failure_does_not_begin_the_wait_anew() {
    let now = Instant::now();
    for apart in [Apart::NotAllowed, Apart::TooMany, Apart::Unusable("no".into())] {
        let mut app = App::new(Default::default(), Duration::from_secs(1), Theme::new(Depth::TrueColor));
        app.set_control(Err(ReadOnly::Connecting), false);
        app.follow_daemon();
        app.can_install = true;
        app.on_news(News::Apart(Apart::Lost), now);
        app.on_news(News::Apart(Apart::NoDaemon), now + NONE_AFTER - Duration::from_secs(1));
        app.watch_remote(now + NONE_AFTER, || false);
        assert_eq!(app.read_only(), Some(ReadOnly::NoDaemon), "it is since the first");
        app.refuse(ReadOnly::NoDaemon);
        assert!(app.offer);
        app.on_news(News::Apart(apart), now);
        assert!(!app.offer && app.notice.as_deref() != Some(OFFER));
        app.on_key(KeyEvent::new(KeyCode::Char('y'), KeyModifiers::NONE));
        assert!(!app.install);
    }
    // Just installed: it has its time to start.
    let mut app = App::new(Default::default(), Duration::from_secs(1), Theme::new(Depth::TrueColor));
    app.set_control(Err(ReadOnly::Connecting), false);
    app.follow_daemon();
    (app.can_install, app.daemon) = (true, true);
    app.on_news(News::Apart(Apart::NoDaemon), now);
    app.watch_remote(now + DOWN_AFTER, || false);
    assert_eq!(app.read_only(), Some(ReadOnly::DaemonDown));
    app.expect_daemon(now + DOWN_AFTER);
    app.watch_remote(now + DOWN_AFTER, || false);
    assert_eq!(app.read_only(), Some(ReadOnly::Connecting));
}

#[test]
fn a_fan_is_handed_back_or_followed_whatever_becomes_of_the_edit_with_it() {
    for (key, setting) in [('a', Setting::Mac), ('f', Setting::Custom)] {
        for theirs in [true, false] {
            let dir = Folder::new();
            let mut daemon = Daemon::start(&dir, with(0, if key == 'a' { Setting::Custom } else { Setting::Mac }));
            let mut pane = Pane::connected(&dir);
            for key in ['3', 'k', 'k', key] {
                pane.press(KeyCode::Char(key));
            }
            let first = daemon.asked();
            let set = daemon.settings.fan(0).setting;
            // Of this curve, or of anything else.
            if theirs {
                daemon.change(0, set, Some(Preset::Cool.curve()));
            } else {
                daemon.change(1, fixed(2000.0), None);
            }
            daemon.answer(first);
            if key == 'a' {
                // It comes before all else, and with nothing that could have it refused.
                while pane.app.remote.as_ref().unwrap().wished(0) != Some(Setting::Mac)
                    || !matches!(&pane.app.remote.as_ref().unwrap().sent, Some(Sent::Set { want, .. }) if want.setting == Some(Setting::Mac))
                {
                    pane.hears();
                }
            }
            while pane.app.remote.as_ref().unwrap().wishes() {
                if let Some(ask) = daemon.asked_within(Duration::from_millis(20)) {
                    // Another edit while the follow is on its way.
                    if key == 'f' && !theirs && daemon.settings.fan(1).setting == fixed(2000.0) {
                        pane.press(KeyCode::Char('k'));
                        daemon.change(1, fixed(2100.0), None);
                    }
                    daemon.answer(ask);
                }
                while let Ok(news) = pane.news.try_recv() {
                    pane.app.on_news(news, Instant::now());
                    pane.window.send(&mut pane.app);
                }
            }
            assert_eq!(daemon.settings.fan(0).setting, setting, "{key} {theirs}");
            assert_eq!(daemon.settings.fan(0).curve == Preset::Cool.curve(), theirs);
            assert_eq!(pane.app.curves.fan(0).curve, daemon.settings.fan(0).curve);
            assert_eq!(pane.says().contains("yours is not taken"), theirs, "{}", pane.says());
        }
    }
}

#[test]
fn an_edit_right_after_a_conflict_does_not_write_over_theirs() {
    let dir = Folder::new();
    let mut daemon = Daemon::start(&dir, with(0, Setting::Custom));
    let mut pane = Pane::connected(&dir);
    pane.press(KeyCode::Char('3'));
    pane.press(KeyCode::Char('k'));
    let first = daemon.asked();
    daemon.change(0, Setting::Custom, Some(Preset::Cool.curve()));
    pane.until(|app| app.remote.as_ref().unwrap().last.as_ref().unwrap().revision == 2);
    // The answer is not there yet.
    pane.press(KeyCode::Char('k'));
    daemon.answer(first);
    pane.settled();
    assert!(daemon.quiet());
    assert_eq!(daemon.settings.fan(0).curve, Preset::Cool.curve());
}

#[test]
fn what_is_done_with_a_word_beside_it_is_no_refusal() {
    let dir = Folder::new();
    let mut daemon = Daemon::start(&dir, with(0, fixed(2000.0)));
    let mut pane = Pane::connected(&dir);
    for word in [Refusal::NotYet, Refusal::OthersUnread] {
        assert_eq!(done(Err(word)), Ok(Some(word)));
        // With an edit too, and one that waits behind it goes on from there.
        pane.press(KeyCode::Char('3'));
        pane.press(KeyCode::Char('k'));
        pane.press(KeyCode::Char('k'));
        let edited = pane.app.curves.fan(0).curve;
        let ask = daemon.asked();
        daemon.settings = apply(&daemon.settings, &ask.request, 2, 7).unwrap();
        daemon.publish();
        ask.answer.send(Err(word)).unwrap();
        pane.until(|app| app.notice.is_some());
        assert_eq!(pane.says(), refused_words(word));
        let ask = daemon.asked();
        daemon.answer(ask);
        pane.settled();
        assert_eq!(daemon.settings.fan(0).curve, edited);
    }
    let in_a_while = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs() + 290;
    let mut fan = pane.app.remote.as_ref().unwrap().fan(0).unwrap().clone();
    fan.again = Some(in_a_while);
    assert_eq!(waits_words(&fan), "fan 0 is set, and waits, about 5 min: fans were taken too often");
    daemon.now = Some(Now::TakenTooOften);
    daemon.publish();
    pane.until(|app| app.fan_control(0) == Some(FanControl::Failed(TOO_OFTEN)));
    assert!(pane.says().starts_with("fan 0 is set, and waits"), "{}", pane.says());
}

#[test]
fn a_drag_ends_with_the_connection_and_nothing_counts_before_the_state_is_there() {
    let dir = Folder::new();
    let daemon = Daemon::start(&dir, with(0, fixed(2000.0)));
    let mut pane = Pane::connected(&dir);
    pane.draw(140, 40);
    let slider = pane.app.sliders()[0];
    let at = |column: u16| (slider.bar.x + column, slider.bar.y);
    pane.mouse(MouseEventKind::Down(MouseButton::Left), at(3));
    drop(daemon);
    pane.until(|app| app.control().is_none());
    let mut daemon = Daemon::start(&dir, with(0, fixed(2000.0)));
    let connected = |app: &App| app.remote.as_ref().unwrap().coming.is_some();
    pane.until(connected);
    // A reading of the sensors comes in between.
    pane.app.on_snapshot(Sampler::discover(FakeSmc::m3_pro()).unwrap().sample(Instant::now()), 0);
    assert_eq!(pane.app.read_only(), Some(ReadOnly::Connecting), "what was so before is no word of this one");
    pane.until(|app| app.control().is_some());
    pane.mouse(MouseEventKind::Drag(MouseButton::Left), at(9));
    assert!(daemon.quiet());
    assert_eq!(pane.app.thumb(slider.slides), Some(2000.0));
}

#[test]
fn steps_of_all_fans_count_before_their_answers_and_what_waits_ends_with_another_anemo() {
    let dir = Folder::new();
    let both = with(0, fixed(2000.0)).with_fan(1, fixed(2000.0), None, 1).unwrap();
    let mut daemon = Daemon::start(&dir, both);
    let mut pane = Pane::connected(&dir);
    for key in ['j', 'j', '+', '+', '+'] {
        pane.press(KeyCode::Char(key));
    }
    let ask = daemon.asked();
    daemon.answer(ask);
    pane.until(|app| !matches!(&app.remote.as_ref().unwrap().sent, Some(Sent::Set { seen: 2, .. })));
    let mut speeds = Vec::new();
    while let Some(ask) = daemon.asked_within(SHORT) {
        speeds.push(daemon.answer(ask));
        pane.hears();
        pane.hears();
    }
    assert!(speeds.contains(&set(0, fixed(2300.0))) && speeds.contains(&set(1, fixed(2300.0))), "{speeds:?}");
    pane.settled();
    pane.press(KeyCode::Char('+'));
    let ask = daemon.asked();
    daemon.overruled = Some(Overruled::Aside);
    daemon.answer(ask);
    pane.settled();
    assert!(pane.says().contains("another anemo has the fans now"), "{}", pane.says());
    assert!(daemon.quiet());
}

#[test]
fn a_curve_is_not_edited_where_it_would_be_lost_and_a_drawn_one_is_told_of() {
    // A daemon is installed, and away.
    let dir = Folder::new();
    let mut pane = Pane::open(&dir, false);
    pane.app.daemon = true;
    let before = pane.app.curves.fan(0).curve;
    pane.press(KeyCode::Char('3'));
    pane.press(KeyCode::Char('p'));
    assert_eq!((pane.app.curves.fan(0).curve, pane.says()), (before, ReadOnly::Connecting.words()));
    // None was: it is drawn, and then there is one after all.
    pane.app.daemon = false;
    pane.press(KeyCode::Char('p'));
    pane.app.curves_problem = Some("the user's file does not read".into());
    let mut daemon = Daemon::start(&dir, with(0, fixed(2000.0)));
    pane.until(|app| app.control().is_some());
    assert_eq!((pane.says(), &pane.app.curves_problem), (DREW_UNSAVED, &None));
    // Fans the daemon has not read, or whose mode is of a later version.
    let state = pane.app.remote.as_ref().unwrap().last.clone().unwrap();
    for fans in [vec![], vec![wire::Fan { setting: None, ..state.fans[0].clone() }]] {
        pane.app.on_news(News::State(State { fans, ..state.clone() }), Instant::now());
        let before = pane.app.curves.fan(0).curve;
        pane.press(KeyCode::Char('p'));
        assert_eq!(pane.app.curves.fan(0).curve, before);
        assert!(pane.says().contains("its curve stays as it is"), "{}", pane.says());
    }
    assert!(daemon.quiet());
}

#[test]
fn the_daemon_says_what_it_could_not_do_and_what_goes_before() {
    let dir = Folder::new();
    let mut daemon = Daemon::start(&dir, with(0, fixed(2000.0)));
    let mut pane = Pane::connected(&dir);
    pane.press(KeyCode::Char('a'));
    let ask = daemon.asked();
    daemon.settings = daemon.settings.with_all_mac(7);
    daemon.publish();
    ask.answer.send(Err(Refusal::HandedBackNotSaved)).unwrap();
    pane.settled();
    assert!(pane.says().starts_with("handed back, not saved"), "{}", pane.says());
    assert_eq!(pane.shown(0), Shown::In(Mode::Mac, None));
    pane.press(KeyCode::Char('+'));
    daemon.asked().answer.send(Err(Refusal::NotSaved)).unwrap();
    pane.settled();
    assert_eq!(pane.says(), refused_words(Refusal::NotSaved));
    assert_eq!(
        (pane.shown(0), pane.app.thumb(Slides::Fan { position: 0, index: 0 })),
        (Shown::In(Mode::Mac, None), None)
    );

    // Too hot: at the maximum, on the way from the speed that is set.
    daemon.overruled = Some(Overruled::HotAgain);
    daemon.change(0, fixed(2000.0), None);
    pane.until(|app| app.control().is_some_and(|control| control.kept_at_max));
    assert_eq!(pane.app.fan_control(0), Some(FanControl::Held { target: 5349.0 }));
    assert!(
        matches!(pane.app.control().unwrap().guard, Some(Guard::Hot(_))) && pane.says().contains("again and again")
    );
    pane.press(KeyCode::Char('+'));
    let ask = daemon.asked();
    assert_eq!(daemon.answer(ask), set(0, fixed(2100.0)));
    pane.settled();

    // Not held, for a reason of its own.
    (daemon.overruled, daemon.now) = (None, Some(Now::Refused));
    daemon.publish();
    pane.until(|app| matches!(app.fan_control(0), Some(FanControl::Failed(_))));
    assert_eq!(pane.says(), "fan 0 not held: the SMC refused");
    assert_eq!(pane.shown(0), Shown::In(Mode::Mac, None));
    // Another program's: the daemon may be told to leave it.
    daemon.now = Some(Now::Elsewhere);
    daemon.publish();
    pane.until(|app| app.is_held_elsewhere(0));
    pane.press(KeyCode::Char('a'));
    let ask = daemon.asked();
    assert_eq!(daemon.answer(ask), set(0, Setting::Mac));
    pane.settled();

    // Another anemo has the fans: nothing waits for its end.
    pane.press(KeyCode::Char('+'));
    pane.press(KeyCode::Char('+'));
    let ask = daemon.asked();
    daemon.overruled = Some(Overruled::Aside);
    daemon.answer(ask);
    pane.settled();
    assert_eq!(pane.app.read_only(), Some(ReadOnly::OtherAnemo));
    daemon.overruled = None;
    daemon.publish();
    pane.until(|app| app.control().is_some());
    assert!(daemon.quiet());
}

#[test]
fn a_speed_set_before_is_told_of_once_as_a_window_opens() {
    let dir = Folder::new();
    let daemon = Daemon::start(&dir, with(0, fixed(1350.0)));
    let mut pane = Pane::open(&dir, false);
    pane.until(|app| app.control().is_some());
    assert!(pane.says().contains("fan 0 is set to 1,350 rpm for") && pane.says().contains("days"), "{}", pane.says());
    pane.press(KeyCode::Char('w'));
    drop(daemon);
    pane.until(|app| app.control().is_none());
    let _daemon = Daemon::start(&dir, with(0, fixed(1350.0)));
    pane.until(|app| app.control().is_some());
    assert_eq!(pane.says(), "");
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs();
    let spans = [(0, "less than a minute"), (60, "1 minute"), (7200, "2 hours"), (86_400 * 3 + 5, "3 days")];
    assert_eq!(spans.map(|(gone, _)| ago(now - gone)), spans.map(|(_, words)| words.to_owned()));
    assert_eq!(ago(now + 999), "less than a minute", "the clock was set back");
}

#[test]
fn a_remote_control_never_writes_to_the_smc() {
    let dir = Folder::new();
    let mut daemon = Daemon::start(&dir, Settings::default());
    let smc = Arc::new(FakeSmc::m3_pro());
    let mut sampler = Sampler::discover(smc.clone()).unwrap();
    let link = crate::Link::new(&dir, me(&dir));
    let (_, control, lease) =
        crate::start(&mut sampler, Err(ReadOnly::Connecting), &link, |_| panic!("a lease was asked for"));
    let device = Device::new(sampler, control.ok(), lease);
    let (commands, inbox) = std::sync::mpsc::channel();
    let (out, mut messages) = mpsc::channel(8);
    let thread = std::thread::spawn(move || device.run(Duration::from_millis(20), inbox, out));
    let mut pane = Pane::connected(&dir);
    for key in ['x', '+', ' ', 'a', 'A'] {
        pane.press(KeyCode::Char(key));
        while pane.app.remote.as_ref().unwrap().wishes() {
            if let Some(ask) = daemon.asked_within(SHORT) {
                daemon.answer(ask);
            }
            pane.hears();
        }
        let message = messages.blocking_recv().unwrap();
        assert!(matches!(message, Message::Sample { control: None, .. }));
        pane.app.on_message(message);
        assert!(pane.app.control().is_some(), "a reading does not end it");
    }
    commands.send(Command::Quit).unwrap();
    drop(messages);
    assert!(thread.join().unwrap());
    assert_eq!(smc.writes(), []);
    assert!(!dir.join(crate::lease::MARKER).exists());
}

#[test]
fn the_users_file_has_what_was_drawn_before_and_nothing_of_the_daemons() {
    let dir = Folder::new();
    let own = dir.join("curves.toml");
    let place = Place::below(&dir, me(&dir));
    let files = CurveFiles { own: Some(&own), daemon: &place };
    let mut pane = Pane::open(&dir, false);
    let mut edits = Edits::open(&mut pane.app, files);
    // No daemon was ever there: curves can be drawn for one.
    pane.press(KeyCode::Char('3'));
    pane.press(KeyCode::Char('p'));
    let drawn = pane.app.curves.fan(0).curve;
    edits.save(&mut pane.app, files);
    let saved = config::load(&own).unwrap();
    assert_eq!(saved.fan(0).curve, drawn);
    let _daemon =
        Daemon::start(&dir, Settings::default().with_fan(0, Setting::Custom, Some(Preset::Cool.curve()), 1).unwrap());
    pane.until(|app| app.control().is_some());
    assert_eq!(pane.app.curves.fan(0).curve, Preset::Cool.curve());
    edits.hand_on(&mut pane.app, files, Instant::now());
    assert!(!edits.unsaved(&pane.app, LONG));
    edits.save(&mut pane.app, files);
    edits.last(&pane.app, files).unwrap();
    assert_eq!(config::load(&own).unwrap(), saved);
    assert_eq!(place.read().unwrap(), None::<Curves>);
}

#[test]
fn a_ctrl_c_meant_for_sudo_is_forgotten_and_an_end_is_not() {
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    let (_, messages) = mpsc::channel(1);
    let (_, news) = mpsc::unbounded_channel();
    let signals = crate::signals::Signals::take(&runtime).unwrap();
    let mut inbox = Inbox { messages, news, signals };
    let send = |signal: &str| {
        let id = std::process::id().to_string();
        assert!(std::process::Command::new("/bin/kill").args([signal, &id]).status().unwrap().success());
    };
    runtime.block_on(async {
        send("-INT");
        tokio::time::sleep(SHORT).await;
        inbox.signals.forget_keys();
        assert!(tokio::time::timeout(SHORT, inbox.signals.next()).await.is_err());
        send("-HUP");
        tokio::time::sleep(SHORT).await;
        inbox.signals.forget_keys();
        assert_eq!(inbox.signals.next().await, crate::signals::Told::End);
    });
}

#[test]
fn an_edit_never_takes_a_fan_that_another_window_gave_back() {
    for curve in [None, Some(Preset::Cool.curve())] {
        let dir = Folder::new();
        let mut daemon = Daemon::start(&dir, with(0, Setting::Custom));
        let mut pane = Pane::connected(&dir);
        pane.press(KeyCode::Char('3'));
        pane.press(KeyCode::Char('k'));
        let mine = pane.app.curves.fan(0).curve;
        let ask = daemon.asked();
        daemon.change(0, Setting::Mac, curve.clone());
        daemon.answer(ask);
        // Neither side is waited for alone: a request that comes late would be told "busy" meanwhile.
        for _ in 0..500 {
            if let Some(ask) = daemon.asked_within(Duration::from_millis(20)) {
                daemon.answer(ask);
            }
            while let Ok(news) = pane.news.try_recv() {
                pane.app.on_news(news, Instant::now());
                pane.window.send(&mut pane.app);
            }
            if !pane.app.remote.as_ref().unwrap().wishes() {
                break;
            }
        }
        assert!(!pane.app.remote.as_ref().unwrap().wishes(), "not everything was answered");
        let fan = daemon.settings.fan(0);
        assert_eq!((fan.setting, fan.curve), (Setting::Mac, curve.unwrap_or(mine)));
    }
}

#[test]
fn an_edit_between_a_conflict_and_any_answer_does_not_write_over_theirs() {
    for answer in [Err(Refusal::Busy), Err(Refusal::NotSaved), Err(Refusal::Changed), Err(Refusal::NotYet), Ok(2)] {
        let dir = Folder::new();
        let mut daemon = Daemon::start(&dir, with(0, Setting::Custom));
        let mut pane = Pane::connected(&dir);
        pane.press(KeyCode::Char('3'));
        pane.press(KeyCode::Char('k'));
        let ask = daemon.asked();
        daemon.change(0, Setting::Custom, Some(Preset::Cool.curve()));
        pane.until(|app| app.remote.as_ref().unwrap().last.as_ref().unwrap().revision == 2);
        pane.press(KeyCode::Char('k'));
        ask.answer.send(answer).unwrap();
        pane.until(|app| app.remote.as_ref().unwrap().sent.is_none());
        assert!(daemon.quiet() && !pane.app.remote.as_ref().unwrap().wishes(), "{answer:?}");
        assert_eq!(pane.app.curves.fan(0).curve, Preset::Cool.curve());
        assert_eq!(pane.says(), overtaken_words(0), "{answer:?}");
    }
}

#[test]
fn a_drawn_curve_is_said_to_be_in_the_users_file_only_when_it_is() {
    let dir = Folder::new();
    let place = Place::below(&dir, me(&dir));
    let folder = dir.join("taken");
    fs::write(&folder, "a file, where the folder is to be").unwrap();
    let broken = dir.join("broken.toml");
    fs::write(&broken, "no curves").unwrap();
    for (own, saved) in [(dir.join("curves.toml"), true), (broken, false), (folder.join("curves.toml"), false)] {
        let mut app = App::new(Default::default(), Duration::from_secs(1), Theme::new(Depth::TrueColor));
        app.set_control(Err(ReadOnly::Connecting), false);
        app.follow_daemon();
        app.on_snapshot(Sampler::discover(FakeSmc::m3_pro()).unwrap().sample(Instant::now()), 0);
        let files = CurveFiles { own: Some(&own), daemon: &place };
        let mut edits = Edits::open(&mut app, files);
        for key in ['3', 'p'] {
            app.on_key(KeyEvent::new(KeyCode::Char(key), KeyModifiers::NONE));
        }
        edits.save(&mut app, files);
        assert_eq!(config::load_saved(&own).is_ok_and(|curves| curves.is_some()), saved);
        let curve = Preset::Balanced.curve();
        let (index, setting, now) = (0, Some(Setting::Mac), Now::Mac);
        let fan = wire::Fan { index, setting, curve, since: None, now, along: None, again: None };
        app.on_news(News::Connected(Hello::own()), Instant::now());
        app.on_news(News::State(State { revision: 0, fans: vec![fan], overruled: None, until: None }), Instant::now());
        assert_eq!(app.notice.as_deref(), Some(if saved { DREW } else { DREW_UNSAVED }), "{}", own.display());
    }
}

#[test]
fn how_long_a_fan_waits_is_still_said_once_the_answer_is_there() {
    let dir = Folder::new();
    let mut daemon = Daemon::start(&dir, with(0, fixed(2000.0)));
    let mut pane = Pane::connected(&dir);
    daemon.now = Some(Now::TakenTooOften);
    // The first time, and again while it waits already.
    for _ in 0..2 {
        pane.press(KeyCode::Char('+'));
        let ask = daemon.asked();
        daemon.settings = apply(&daemon.settings, &ask.request, 2, 7).unwrap();
        daemon.publish();
        ask.answer.send(Err(Refusal::NotYet)).unwrap();
        pane.settled();
        let its = pane.app.remote.as_ref().unwrap().fan(0).unwrap();
        assert_eq!(pane.says(), waits_words(its));
    }
}
