use std::os::unix::fs::{MetadataExt as _, symlink};

use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};

use super::*;
use crate::tests::Folder;

/// A folder for the socket, which goes when this is dropped. Its name is short: so must the
/// socket's path be.
struct Dir(Folder, u32);

impl Dir {
    fn new() -> Dir {
        let dir = Folder::new();
        let owner = fs::metadata(&dir).unwrap().uid();
        Dir(dir, owner)
    }

    fn socket(&self) -> PathBuf {
        self.0.join(SOCKET)
    }

    fn start(&self) -> (Server, UnboundedReceiver<Ask>) {
        let (tell, asks) = unbounded_channel();
        (Server::start(&self.0, self.1, tell).unwrap(), asks)
    }

    fn ask(&self, within: Duration) -> Asked {
        ask(&self.0, self.1, within, || {})
    }

    /// What `ask` makes of a daemon that says this, and closes.
    fn answered(&self, answer: &'static [u8]) -> Asked {
        let _ = fs::remove_file(self.socket());
        let listener = UnixListener::bind(self.socket()).unwrap();
        fs::set_permissions(self.socket(), Permissions::from_mode(0o600)).unwrap();
        let daemon = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            assert_eq!(read_line(&mut stream, LONG).unwrap().as_deref(), Some(REQUEST));
            let _ = stream.write_all(answer);
        });
        let asked = self.ask(LONG);
        daemon.join().unwrap();
        asked
    }
}

/// Only what never comes takes so long, however slow the machine.
const LONG: Duration = Duration::from_secs(60);
const SHORT: Duration = Duration::from_millis(100);

/// The next that is asked, when anything is before long.
fn next(asks: &mut UnboundedReceiver<Ask>, within: Duration) -> Option<Ask> {
    let until = Instant::now() + within;
    loop {
        match asks.try_recv() {
            Ok(ask) => return Some(ask),
            Err(_) if Instant::now() >= until => return None,
            Err(_) => thread::sleep(Duration::from_millis(2)),
        }
    }
}

fn why(asked: Asked) -> String {
    match asked {
        Asked::Not { why, held: None } => why,
        other => panic!("{other:?}"),
    }
}

#[test]
fn it_is_aside_from_the_answer_until_the_connection_ends() {
    let d = Dir::new();
    let (_server, mut asks) = d.start();
    let daemon = thread::spawn(move || {
        let Some(Ask::Aside { client, done }) = next(&mut asks, LONG) else { panic!("nothing was asked") };
        thread::sleep(SHORT);
        done.send(()).unwrap();
        (client, asks)
    });
    let began = Instant::now();
    let Asked::Aside(held) = d.ask(LONG) else { panic!("it does not step aside") };
    assert!(began.elapsed() >= SHORT, "not before the daemon says so");
    let (client, mut asks) = daemon.join().unwrap();
    assert!(next(&mut asks, SHORT).is_none(), "it is held");
    drop(held);
    assert!(matches!(next(&mut asks, LONG), Some(Ask::Gone { client: gone }) if gone == client));
}

#[test]
fn without_a_daemon_there_is_nothing_to_ask() {
    let d = Dir::new();
    assert!(matches!(d.ask(LONG), Asked::NoDaemon));
    assert!(matches!(ask(&d.0.join("missing"), d.1, LONG, || panic!("there is nothing to wait for")), Asked::NoDaemon));
    assert!(!d.0.join("missing").exists(), "nor is anything made for it");
    // A killed one left its socket: nobody listens. The next takes its place.
    let killed = UnixListener::bind(d.socket()).unwrap();
    fs::set_permissions(d.socket(), Permissions::from_mode(0o600)).unwrap();
    // As with a lock, a process that is just being started has it open too, for a moment longer: any
    // test beside this one may start one.
    let copy = killed.try_clone().unwrap();
    drop(killed);
    let started = thread::spawn(move || {
        thread::sleep(SHORT);
        drop(copy);
    });
    let until = Instant::now() + LONG;
    while runs(&d.0, d.1) {
        assert!(Instant::now() < until, "somebody listens still");
        thread::sleep(Duration::from_millis(2));
    }
    assert!(matches!(d.ask(LONG), Asked::NoDaemon));
    started.join().unwrap();
    assert!(!runs(&d.0, d.1));
    let (server, _asks) = d.start();
    assert!(runs(&d.0, d.1));
    let (tell, _) = unbounded_channel();
    assert_eq!(Server::start(&d.0, d.1, tell).err().unwrap().kind(), io::ErrorKind::AddrInUse);
    assert!(runs(&d.0, d.1), "the first is left as it is");
    drop(server);
    assert!(!d.socket().exists());
}

#[test]
fn only_its_owner_gets_at_the_socket_and_only_the_owners_is_trusted() {
    let d = Dir::new();
    let (_server, _asks) = d.start();
    assert_eq!(fs::metadata(d.socket()).unwrap().mode() & 0o777, 0o600);
    assert!(why(ask(&d.0, d.1 + 1, LONG, || {})).contains("belongs to another user"));
    fs::set_permissions(d.socket(), Permissions::from_mode(0o666)).unwrap();
    assert!(why(d.ask(LONG)).contains("can be written by other users"));
    fs::set_permissions(d.socket(), Permissions::from_mode(0o600)).unwrap();
    let moved = d.0.join("moved");
    fs::rename(d.socket(), &moved).unwrap();
    symlink(&moved, d.socket()).unwrap();
    assert!(why(d.ask(LONG)).contains("is not what anemo made"));
    fs::set_permissions(&d.0, Permissions::from_mode(0o777)).unwrap();
    fs::remove_file(d.socket()).unwrap();
    fs::rename(&moved, d.socket()).unwrap();
    assert!(why(d.ask(LONG)).contains("can be written by other users"), "the folder");
    fs::set_permissions(&d.0, Permissions::from_mode(0o755)).unwrap();
}

#[test]
fn another_user_at_the_other_end_is_not_served() {
    let owner = Dir::new().1;
    for (serves, asked) in [(owner, true), (owner + 1, false)] {
        let (mut ours, theirs) = UnixStream::pair().unwrap();
        let (tell, mut asks) = unbounded_channel();
        writeln!(ours, "{REQUEST}").unwrap();
        let serving = thread::spawn(move || serve(theirs, 0, serves, &tell));
        // Its answer is not waited for: the daemon ends.
        assert_eq!(next(&mut asks, if asked { LONG } else { SHORT }).is_some(), asked);
        drop(asks);
        serving.join().unwrap().unwrap();
        assert_eq!(read_line(&mut ours, LONG).unwrap(), None);
    }
}

#[test]
fn what_is_not_the_request_is_refused_and_keeps_nobody_waiting() {
    let d = Dir::new();
    let (_server, mut asks) = d.start();
    let send = |bytes: &[u8]| {
        let mut stream = UnixStream::connect(d.socket()).unwrap();
        stream.write_all(bytes).unwrap();
        stream
    };
    // Of a protocol to come: told which it knows.
    let mut newer = send(b"aside 2\n");
    let refusal = read_line(&mut newer, LONG).unwrap().unwrap();
    assert!(refusal.starts_with(REFUSAL) && refusal.contains(REQUEST), "{refusal}");
    // Not text, and too long: closed without a word.
    assert!(!matches!(read_line(&mut send(b"\xff\xfe\n"), LONG), Ok(Some(_))));
    let mut long = UnixStream::connect(d.socket()).unwrap();
    let _ = long.write_all(&[b'a'; MAX_LINE * 4]);
    assert!(!matches!(read_line(&mut long, LONG), Ok(Some(_))));
    // Closed halfway.
    drop(send(b"asi"));
    // Those that say nothing are closed after a while, and others are served meanwhile: not after
    // each in turn.
    let mut silent: Vec<UnixStream> = (0..5).map(|_| send(b"")).collect();
    let began = Instant::now();
    assert!(matches!(d.ask(SHORT), Asked::Not { held: Some(_), .. }));
    assert!(matches!(next(&mut asks, LONG), Some(Ask::Aside { .. })), "only that one asked");
    assert!(began.elapsed() < LINE_WITHIN * 4);
    for silent in &mut silent {
        assert_eq!(read_line(silent, LONG).unwrap(), None);
    }
}

#[test]
fn a_daemon_that_does_not_answer_is_held_to_it_all_the_same() {
    let d = Dir::new();
    let (_server, mut asks) = d.start();
    let Asked::Not { why, held: Some(held) } = d.ask(SHORT) else { panic!("nobody answered") };
    assert_eq!(why, "it does not answer");
    // It gets to it later: the anemo is there still, and then gone.
    let Some(Ask::Aside { done, .. }) = next(&mut asks, LONG) else { panic!("nothing was asked") };
    done.send(()).unwrap();
    assert!(next(&mut asks, SHORT).is_none());
    drop(held);
    assert!(matches!(next(&mut asks, LONG), Some(Ask::Gone { .. })));
}

#[test]
fn an_answer_that_is_none_is_put_in_words_without_what_could_harm_a_terminal() {
    let d = Dir::new();
    assert!(matches!(d.answered(b"aside\n"), Asked::Aside(_)));
    assert_eq!(why(d.answered(b"no: \x1b[31mbusy\x07\n")), "[31mbusy");
    assert_eq!(why(d.answered(b"huh\n")), "its answer is not understood");
    assert_eq!(why(d.answered(b"asi")), "it ended");
    why(d.answered(&[b'a'; MAX_LINE * 2]));
}

#[test]
fn so_many_at_once_and_no_more() {
    let d = Dir::new();
    let (_server, mut asks) = d.start();
    let mut all: Vec<UnixStream> = (0..=MAX_CLIENTS)
        .map(|_| {
            let mut stream = UnixStream::connect(d.socket()).unwrap();
            let _ = writeln!(stream, "{REQUEST}");
            stream
        })
        .collect();
    let mut waiting = Vec::new();
    for _ in 0..MAX_CLIENTS {
        let Some(Ask::Aside { done, .. }) = next(&mut asks, LONG) else { panic!("one was turned away") };
        waiting.push(done);
    }
    assert!(next(&mut asks, SHORT).is_none(), "one more than there is room for");
    assert_eq!(read_line(all.last_mut().unwrap(), LONG).ok().flatten(), None, "turned away at once");
    // With one gone there is room again.
    drop(waiting);
    all.clear();
    let until = Instant::now() + LONG;
    while !matches!(d.ask(SHORT), Asked::Not { held: Some(_), .. }) {
        assert!(Instant::now() < until, "there is no room");
    }
}

#[test]
fn a_daemon_started_anew_is_asked_anew_and_one_that_is_aside_is_not() {
    let d = Dir::new();
    let link = Link::new(&d.0, d.1);
    assert_eq!(link.ask(LONG, || panic!("there is nothing to wait for")), None, "there is none");
    let (server, mut asks) = d.start();
    let mut told = false;
    assert!(link.ask(SHORT, || told = true).is_some_and(|why| why.contains("does not answer")));
    assert!(told, "what it waits for is said, before it does");
    let Some(Ask::Aside { done, .. }) = next(&mut asks, LONG) else { panic!("nothing was asked") };
    assert_eq!(link.ask(SHORT, || {}), None, "it is asked already");
    done.send(()).unwrap();
    thread::sleep(SHORT);
    for _ in 0..3 {
        assert_eq!(link.ask(SHORT, || {}), None, "its late answer changes nothing");
    }
    assert!(next(&mut asks, SHORT).is_none());
    // It is killed: the connection breaks.
    let stale = d.0.join("stale");
    fs::rename(d.socket(), &stale).unwrap();
    let mut held = link.held();
    let (broken, other) = UnixStream::pair().unwrap();
    drop(other);
    *held = Some(Held(broken));
    drop(held);
    assert_eq!(link.ask(SHORT, || {}), None);
    // The next one is asked.
    drop(server);
    let (_server, mut asks) = d.start();
    link.ask(SHORT, || {});
    assert!(matches!(next(&mut asks, LONG), Some(Ask::Aside { .. })));
    link.end();
    assert!(link.held().is_none());
}

#[test]
fn a_line_has_an_end_in_length_and_in_time() {
    let (mut ours, mut theirs) = UnixStream::pair().unwrap();
    ours.write_all(&[b'a'; MAX_LINE + 1]).unwrap();
    let began = Instant::now();
    assert_eq!(read_line(&mut theirs, LONG).unwrap_err().kind(), io::ErrorKind::InvalidData);
    assert!(began.elapsed() < LONG / 2, "as soon as it is too long");
    // One that comes byte by byte, each in time.
    let (mut ours, mut theirs) = UnixStream::pair().unwrap();
    let slowly = thread::spawn(move || {
        while ours.write_all(b"a").is_ok() {
            thread::sleep(SHORT / 10);
        }
    });
    // Were the time counted from each byte, the line would get too long first.
    assert_eq!(read_line(&mut theirs, SHORT).unwrap_err().kind(), io::ErrorKind::TimedOut);
    drop(theirs);
    slowly.join().unwrap();
}
