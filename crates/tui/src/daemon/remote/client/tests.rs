use std::fs::Permissions;
use std::os::unix::fs::PermissionsExt as _;
use std::os::unix::net::UnixListener;
use std::sync::mpsc as std_mpsc;
use std::thread::JoinHandle;

use super::super::tests::{LONG, fixed, me, state};
use super::*;
use crate::config::{Curves, FanCurve};
use crate::settings::Settings;
use crate::tests::Folder;

const HELLO: &str = "{\"hello\":{\"protocol\":1,\"version\":\"0.5.0\"}}\n";

/// A daemon that says this to the first that connects, and closes once that one does or, `at_once`,
/// by itself. What it was sent.
fn says(dir: &Path, words: String, at_once: bool) -> JoinHandle<Vec<Vec<u8>>> {
    let _ = fs::remove_file(dir.join(SOCKET));
    let listener = UnixListener::bind(dir.join(SOCKET)).unwrap();
    thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        let _ = io::Write::write_all(&mut &stream, words.as_bytes());
        let mut sent = Vec::new();
        if !at_once {
            let mut lines = Lines::new(stream, MAX_FROM_WINDOW);
            while let Ok(Some(line)) = lines.next(Some(LONG)) {
                sent.push(line);
            }
        }
        sent
    })
}

fn asked(dir: &Path, words: &str) -> Result<Answer, Apart> {
    let daemon = says(dir, words.into(), false);
    let answer = request(dir, me(dir), Request::AllMac, Duration::from_millis(200));
    daemon.join().unwrap();
    answer
}

#[test]
fn a_command_gets_the_answer_or_why_there_is_none() {
    let dir = Folder::new();
    assert_eq!(request(&dir, me(&dir), Request::AllMac, LONG), Err(Apart::NoDaemon));
    let missing = dir.join("missing");
    assert_eq!(request(&missing, me(&dir), Request::AllMac, LONG), Err(Apart::NoDaemon));
    assert!(!missing.exists(), "nor is anything made for it");

    let state = FromDaemon::State(state(&Settings::default())).to_line().unwrap();
    assert_eq!(asked(&dir, &format!("{HELLO}{state}\n{{\"later\":1}}\n{{\"done\":4}}\n")), Ok(Ok(4)));
    assert_eq!(asked(&dir, &format!("{HELLO}{{\"refused\":\"busy\"}}\n")), Ok(Err(Refusal::Busy)));
    assert_eq!(asked(&dir, &format!("{HELLO}{state}\n")), Err(Apart::Lost), "no answer in time");
    for (why, apart) in [("not_allowed", Apart::NotAllowed), ("too_many", Apart::TooMany)] {
        assert_eq!(asked(&dir, &format!("{HELLO}{{\"refused\":\"{why}\"}}\n")), Err(apart));
    }
    let newer = Hello { protocol: 2, version: "9.0.0".into() };
    let line = FromDaemon::Hello(newer.clone()).to_line().unwrap();
    assert_eq!(asked(&dir, &format!("{line}\n")), Err(Apart::OtherProtocol(newer)));
    for words in ["aside\n", "{\"done\":1}\n", "\n", &format!("{HELLO}{HELLO}"), &"a".repeat(MAX_FROM_DAEMON + 1)] {
        assert_eq!(asked(&dir, words), Err(not_understood()), "{words}");
    }
    // Turned away at once: the reason is heard also when the other end is closed by then.
    let daemon = says(&dir, format!("{HELLO}{{\"refused\":\"too_many\"}}\n"), true);
    let answer = request(&dir, me(&dir), Request::AllMac, LONG);
    daemon.join().unwrap();
    assert_eq!(answer, Err(Apart::TooMany));
}

#[test]
fn only_roots_daemon_is_talked_to() {
    let dir = Folder::new();
    let unusable = |owner| match Connection::open(&dir, owner) {
        Err(Apart::Unusable(why)) => why,
        Err(other) => panic!("{other:?}"),
        Ok(_) => panic!("it is trusted"),
    };
    let listener = UnixListener::bind(dir.join(SOCKET)).unwrap();
    assert!(unusable(me(&dir) + 1).contains("belongs to another user"));
    fs::set_permissions(&dir, Permissions::from_mode(0o777)).unwrap();
    assert!(unusable(me(&dir)).contains("can be written by other users"));
    fs::set_permissions(&dir, Permissions::from_mode(0o755)).unwrap();
    listener.set_nonblocking(true).unwrap();
    assert!(listener.accept().is_err(), "not even connected to");
    fs::set_permissions(dir.join(SOCKET), Permissions::from_mode(0o000)).unwrap();
    if me(&dir) != 0 {
        assert_eq!(Connection::open(&dir, me(&dir)).err(), Some(Apart::NotAllowed), "another user's socket");
    }
    fs::remove_file(dir.join(SOCKET)).unwrap();
    fs::write(dir.join(SOCKET), "").unwrap();
    assert!(unusable(me(&dir)).contains("is not what anemo made"));

    // Somebody else listens on it: he is told nothing.
    let (ours, theirs) = UnixStream::pair().unwrap();
    let Err(Apart::Unusable(why)) = Connection::over(ours, me(&dir) + 1) else { panic!("it is trusted") };
    assert!(why.contains("another user's process"));
    assert_eq!(Lines::new(theirs, MAX_FROM_WINDOW).next(Some(LONG)).unwrap(), None);
}

#[test]
fn no_more_is_sent_than_goes_at_once() {
    let dir = Folder::new();
    let state = FromDaemon::State(state(&Settings::default())).to_line().unwrap();
    // It takes what is sent, and never answers.
    let daemon = says(&dir, format!("{HELLO}{state}\n"), false);
    let (tell, news) = std_mpsc::channel();
    let client = Client::start(&dir, me(&dir), move |new| drop(tell.send(new))).unwrap();
    assert!(matches!(news.recv_timeout(LONG), Ok(News::Connected(_))));
    assert!(matches!(news.recv_timeout(LONG), Ok(News::State(_))));
    let many = Request::Import(Curves { fans: (0..200).map(|fan| (fan, FanCurve::default())).collect() });
    assert_eq!(client.send(many), Err(NotSent::TooLong));
    let mut sent = 0;
    while client.send(fixed(0, 1350.0)).is_ok() {
        sent += 1;
        assert!(sent < MAX_FROM_WINDOW, "there is no end to it");
    }
    assert!(sent > 10, "{sent}");
    assert_eq!(client.send(fixed(0, 1350.0)), Err(NotSent::Waiting));
    drop(client);
    assert_eq!(daemon.join().unwrap().len(), 1 + sent, "its hello, and what it was said to have sent");
    // The thread ends too, and with it what it tells.
    while news.recv_timeout(LONG) != Err(std_mpsc::RecvTimeoutError::Disconnected) {}
}
