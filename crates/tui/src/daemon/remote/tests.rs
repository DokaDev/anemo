use std::fs;
use std::io::Read as _;
use std::os::unix::fs::MetadataExt as _;
use std::path::Path;
use std::sync::mpsc as std_mpsc;
use std::thread::{self, JoinHandle};

use anemo_core::curve::Preset;

use super::client::{Apart, Client, News, NotSent, request};
use super::server::{Asks, Server, Who};
use super::wire::{Answer, Edit, Fan, Now, State};
use super::*;
use crate::config::{Curves, FanCurve};
use crate::settings::{Rpm, Setting};
use crate::tests::Folder;

/// Only what never comes takes so long, however slow the machine.
pub const LONG: Duration = Duration::from_secs(60);

pub fn me(dir: &Path) -> u32 {
    fs::metadata(dir).unwrap().uid()
}

pub fn fixed(fan: u8, rpm: f64) -> Request {
    Request::Set { fan, setting: Setting::Fixed(Rpm::new(rpm).unwrap()), edit: None }
}

/// How things stand with these settings on a Mac with two fans.
pub fn state(settings: &Settings) -> State {
    let fan = |index| {
        let fan = settings.fan(index);
        let now = if fan.setting == Setting::Mac { Now::Mac } else { Now::Held };
        Fan { index, setting: Some(fan.setting), curve: fan.curve, since: fan.since, now, along: None, again: None }
    };
    State { revision: settings.revision(), fans: vec![fan(0), fan(1)], overruled: None, until: None }
}

/// Does what is asked, as the daemon will, until the server is gone.
fn daemon(server: Server, mut asks: Asks, settings: Settings) -> (std_mpsc::Sender<()>, JoinHandle<Settings>) {
    let (end, ended) = std_mpsc::channel::<()>();
    let serving = thread::spawn(move || {
        let mut settings = settings;
        server.publish(&state(&settings));
        let runtime = tokio::runtime::Builder::new_current_thread().enable_time().build().unwrap();
        runtime.block_on(async {
            while ended.try_recv() == Err(std_mpsc::TryRecvError::Empty) {
                let Ok(ask) = tokio::time::timeout(Duration::from_millis(10), asks.next()).await else { continue };
                let ask = ask.unwrap();
                let answer = apply(&settings, &ask.request, 2, 7).map(|new| {
                    settings = new;
                    server.publish(&state(&settings));
                    settings.revision()
                });
                let _ = ask.answer.send(answer);
            }
        });
        settings
    });
    (end, serving)
}

struct Window {
    client: Client,
    news: std_mpsc::Receiver<News>,
}

impl Window {
    fn open(dir: &Path) -> Window {
        let (tell, news) = std_mpsc::channel();
        let client = Client::start(dir, me(dir), move |new| drop(tell.send(new))).unwrap();
        Window { client, news }
    }

    fn next(&self) -> News {
        self.news.recv_timeout(LONG).expect("news")
    }

    /// The first state of this revision or a later one.
    fn sees(&self, revision: u64) -> State {
        loop {
            match self.next() {
                News::State(state) if state.revision >= revision => return state,
                _ => {}
            }
        }
    }

    fn answer(&self) -> Answer {
        loop {
            if let News::Answer(answer) = self.next() {
                return answer;
            }
        }
    }
}

fn start(dir: &Path) -> (std_mpsc::Sender<()>, JoinHandle<Settings>) {
    let (server, asks) = Server::start(dir, Who { owner: me(dir), user: None }).unwrap();
    daemon(server, asks, Settings::default())
}

#[test]
fn a_request_is_put_into_the_settings_or_refused() {
    let old = Settings::default().with_fan(1, Setting::Custom, None, 1).unwrap();
    let edit = |fan, seen| Request::Set {
        fan,
        setting: Setting::Custom,
        edit: Some(Edit { curve: Preset::Quiet.curve(), seen }),
    };
    assert_eq!(apply(&old, &fixed(0, 1350.0), 2, 7).unwrap().fan(0).since, Some(7));
    assert_eq!(apply(&old, &fixed(2, 1350.0), 2, 7), Err(Refusal::NoSuchFan), "a Mac with two");
    assert_eq!(apply(&old, &fixed(0, 1350.0), 0, 7), Err(Refusal::NoSuchFan), "a Mac with none");
    assert_eq!(apply(&old, &edit(1, 1), 2, 7).unwrap().fan(1).curve, Preset::Quiet.curve());
    for seen in [0, 2, u64::MAX] {
        assert_eq!(apply(&old, &edit(1, seen), 2, 7), Err(Refusal::Changed));
    }
    assert_eq!(apply(&old, &Request::AllMac, 2, 7).unwrap().fan(1).setting, Setting::Mac);
    let followed = FanCurve { curve: Preset::Cool.curve(), follow: true };
    let import = Request::Import(Curves { fans: [(0, followed)].into() });
    assert_eq!(apply(&old, &import, 2, 7).unwrap().fan(0).setting, Setting::Custom);
    let followed = FanCurve { follow: true, ..FanCurve::default() };
    let all = Curves { fans: (0..10).map(|fan| (fan, followed.clone())).collect() };
    let new = apply(&Settings::default(), &Request::Import(all), 2, 7).unwrap();
    assert_eq!(new.fans().map(|(index, _)| index).collect::<Vec<_>>(), [0, 1], "a Mac with two");
}

#[test]
fn every_window_sees_what_any_of_them_changes() {
    let dir = Folder::new();
    let (end, daemon) = start(&dir);
    let windows: Vec<Window> = (0..3).map(|_| Window::open(&dir)).collect();
    for window in &windows {
        assert!(matches!(window.next(), News::Connected(_)));
        assert!(matches!(window.next(), News::State(State { revision: 0, .. })));
    }
    windows[0].client.send(fixed(0, 1350.0)).unwrap();
    // The one that asked reads the state with it before the answer.
    assert!(matches!(windows[0].next(), News::State(State { revision: 1, .. })));
    assert_eq!(windows[0].next(), News::Answer(Ok(1)));
    let seen = windows[1].sees(1);
    assert_eq!(seen.fans[0].setting, Some(Setting::Fixed(Rpm::new(1350.0).unwrap())));
    assert_eq!(windows[2].sees(1), seen);

    // Two edit the same curve: the second is told, and writes over nothing.
    let edit = |preset: Preset| Request::Set {
        fan: 1,
        setting: Setting::Custom,
        edit: Some(Edit { curve: preset.curve(), seen: 1 }),
    };
    windows[1].client.send(edit(Preset::Quiet)).unwrap();
    assert_eq!(windows[1].answer(), Ok(2));
    windows[2].client.send(edit(Preset::Cool)).unwrap();
    assert_eq!(windows[2].sees(2).fans[1].curve, Preset::Quiet.curve());
    assert_eq!(windows[2].answer(), Err(Refusal::Changed));

    // Closed windows change nothing.
    drop(windows);
    let asked = request(&dir, me(&dir), fixed(0, 1350.0), LONG);
    assert_eq!(asked, Ok(Ok(2)), "it was so already");
    end.send(()).unwrap();
    assert_eq!(daemon.join().unwrap().fan(1).curve, Preset::Quiet.curve());
}

#[test]
fn a_window_finds_the_next_daemon_and_sends_it_nothing_from_before() {
    let dir = Folder::new();
    let window = Window::open(&dir);
    assert_eq!(window.next(), News::Apart(Apart::NoDaemon));
    assert_eq!(window.client.send(fixed(0, 1350.0)), Err(NotSent::Apart));
    let (end, daemon) = start(&dir);
    assert!(matches!(window.next(), News::Connected(_)), "said once that there is none");
    window.sees(0);
    end.send(()).unwrap();
    assert_eq!(daemon.join().unwrap(), Settings::default());
    assert_eq!(window.next(), News::Apart(Apart::Lost));
    assert_eq!(window.client.send(Request::AllMac), Err(NotSent::Apart));
    let (end, daemon) = start(&dir);
    while !matches!(window.next(), News::Connected(_)) {}
    window.sees(0);
    window.client.send(fixed(1, 2000.0)).unwrap();
    assert_eq!(window.answer(), Ok(1));
    end.send(()).unwrap();
    assert_eq!(daemon.join().unwrap().revision(), 1, "only what was asked of this one");
}

#[test]
fn a_line_has_an_end_in_length_and_in_time() {
    let pair = |max| {
        let (ours, theirs) = UnixStream::pair().unwrap();
        (ours, Lines::new(theirs, max))
    };
    let (mut ours, mut lines) = pair(4);
    ours.write_all(b"one\n\nfour\nfi").unwrap();
    for line in [&b"one"[..], b"", b"four"] {
        assert_eq!(lines.next(None).unwrap().unwrap(), line);
    }
    // Begun, and never whole: that has an end also when it is waited for without one.
    assert_eq!(lines.next(None).unwrap_err().kind(), io::ErrorKind::TimedOut);

    let (mut ours, mut lines) = pair(4);
    ours.write_all(b"fives\n").unwrap();
    assert_eq!(lines.next(None).unwrap_err().kind(), io::ErrorKind::InvalidData);
    let (mut ours, mut lines) = pair(4);
    ours.write_all(&[b'a'; 4000]).unwrap();
    assert_eq!(lines.next(None).unwrap_err().kind(), io::ErrorKind::InvalidData);
    assert!(lines.held.len() <= 4 + 1024, "no more is read than that");

    let (ours, mut lines) = pair(4);
    let within = Duration::from_millis(50);
    assert_eq!(lines.next(Some(within)).unwrap_err().kind(), io::ErrorKind::TimedOut);
    (&ours).write_all(b"ha").unwrap();
    drop(ours);
    assert_eq!(lines.next(None).unwrap(), None, "closed halfway");

    // One that comes byte by byte, each in time.
    let (mut ours, mut lines) = pair(4000);
    let slowly = thread::spawn(move || {
        while ours.write_all(b"a").is_ok() {
            thread::sleep(Duration::from_millis(20));
        }
    });
    let began = Instant::now();
    assert_eq!(lines.next(None).unwrap_err().kind(), io::ErrorKind::TimedOut);
    assert!(began.elapsed() >= LINE_WITHIN);
    drop(lines);
    slowly.join().unwrap();
}

#[test]
fn a_line_that_is_taken_slowly_is_given_up() {
    let (ours, mut theirs) = UnixStream::pair().unwrap();
    let slowly = thread::spawn(move || {
        // Often enough that no wait for it to take more ever runs out.
        let mut some = [0; 16];
        while theirs.read(&mut some).is_ok_and(|n| n > 0) {
            thread::sleep(Duration::from_millis(1));
        }
    });
    let within = Duration::from_millis(200);
    let began = Instant::now();
    assert_eq!(send(&ours, &"a".repeat(1 << 20), within).unwrap_err().kind(), io::ErrorKind::TimedOut);
    assert!((within..within + LINE_WITHIN).contains(&began.elapsed()), "{:?}", began.elapsed());
    drop(ours);
    slowly.join().unwrap();
}
