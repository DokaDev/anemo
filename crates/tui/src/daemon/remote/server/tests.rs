use std::io::{Read as _, Write as _};
use std::os::fd::AsFd as _;
use std::os::unix::fs::MetadataExt as _;

use super::super::tests::{LONG, fixed, me, state};
use super::super::wire::MAX_FROM_DAEMON;
use super::*;
use crate::settings::Settings;
use crate::tests::Folder;

const SHORT: Duration = Duration::from_millis(100);

/// A window that says just what it is told to.
struct Raw(Lines);

impl Raw {
    fn connect(dir: &Path) -> Raw {
        Raw(Lines::new(UnixStream::connect(dir.join(SOCKET)).unwrap(), MAX_FROM_DAEMON))
    }

    /// One that has said hello, and was told the state.
    fn open(dir: &Path) -> Raw {
        let mut raw = Raw::connect(dir);
        raw.write(own_hello().as_bytes());
        assert!(matches!(raw.next(), Some(FromDaemon::Hello(_))));
        assert!(matches!(raw.next(), Some(FromDaemon::State(_))));
        raw
    }

    fn write(&self, bytes: &[u8]) {
        // It may be closed already.
        let _ = (&self.0.stream).write_all(bytes);
    }

    fn ask(&self, request: Request) {
        self.write(format!("{}\n", FromWindow::Request(request).to_line().unwrap()).as_bytes());
    }

    /// What it is told next, `None` once it is closed.
    fn next(&mut self) -> Option<FromDaemon> {
        let line = match self.0.next(Some(LONG)) {
            Ok(line) => line?,
            Err(e) if e.kind() == io::ErrorKind::TimedOut => panic!("neither told nor closed"),
            Err(_) => return None,
        };
        Some(FromDaemon::from_line(&line).expect("a message"))
    }

    /// Says hello first, whatever it was sent, then this, and closes.
    fn refused(mut self) -> Option<Refusal> {
        assert_eq!(self.next(), Some(FromDaemon::Hello(Hello::own())));
        let why = match self.next() {
            None => return None,
            Some(FromDaemon::Answer(Err(why))) => why,
            other => panic!("{other:?}"),
        };
        assert_eq!(self.next(), None);
        Some(why)
    }
}

fn own_hello() -> String {
    format!("{}\n", FromWindow::Hello(Hello::own()).to_line().unwrap())
}

/// A server that has a state to tell.
fn start(dir: &Path) -> (Server, Asks) {
    start_with(dir, LONG)
}

fn start_with(dir: &Path, answer_within: Duration) -> (Server, Asks) {
    let (server, asks) = Server::start_with(dir, Who { owner: me(dir), user: Some(me(dir)) }, answer_within).unwrap();
    server.publish(&state(&Settings::default()));
    (server, asks)
}

/// The next request, when there is any before long.
fn next(asks: &mut Asks, within: Duration) -> Option<Ask> {
    let runtime = tokio::runtime::Builder::new_current_thread().enable_time().build().unwrap();
    runtime.block_on(async { tokio::time::timeout(within, asks.next()).await.ok().flatten() })
}

fn numbered(revision: u64) -> State {
    State { revision, ..state(&Settings::default()) }
}

#[test]
fn the_socket_is_the_users_alone_and_goes_with_the_server() {
    let dir = Folder::new();
    let (server, _asks) = start(&dir);
    let meta = fs::symlink_metadata(dir.join(SOCKET)).unwrap();
    assert_eq!((meta.mode() & 0o777, meta.uid()), (0o600, me(&dir)));
    let again = Server::start(&dir, Who { owner: me(&dir), user: None });
    assert_eq!(again.err().unwrap().kind(), io::ErrorKind::AddrInUse);
    Raw::open(&dir);
    drop(server);
    assert!(!dir.join(SOCKET).exists());
    // Nobody can be given a socket whose user it cannot be made: then there is none.
    if me(&dir) != 0 {
        assert!(Server::start(&dir, Who { owner: me(&dir), user: Some(me(&dir) + 1) }).is_err());
        assert!(!dir.join(SOCKET).exists());
    }
    fs::set_permissions(&dir, Permissions::from_mode(0o777)).unwrap();
    assert!(Server::start(&dir, Who { owner: me(&dir), user: None }).is_err(), "a folder others can write");
    fs::set_permissions(&dir, Permissions::from_mode(0o755)).unwrap();
}

#[test]
fn what_a_killed_daemon_left_is_replaced() {
    let dir = Folder::new();
    drop(UnixListener::bind(dir.join(SOCKET)).unwrap());
    let until = Instant::now() + LONG;
    // A process that is just being started may have the old one open a moment longer.
    let (_server, _asks) = loop {
        match Server::start(&dir, Who { owner: me(&dir), user: None }) {
            Err(e) if e.kind() == io::ErrorKind::AddrInUse && Instant::now() < until => thread::sleep(PACE),
            started => break started.unwrap(),
        }
    };
    assert!(matches!(Raw::connect(&dir).next(), Some(FromDaemon::Hello(_))));
}

#[test]
fn only_root_and_the_user_who_installed_it_are_served() {
    let may = |user, uid| Who { owner: 0, user }.may(uid);
    assert!(may(Some(501), 501) && may(Some(501), 0) && may(None, 0));
    assert!(!may(Some(501), 502) && !may(None, 501));

    let dir = Folder::new();
    let other = me(&dir) + 1;
    for (user, served) in [(None, false), (Some(other + 1), false), (Some(me(&dir)), true)] {
        let listener = UnixListener::bind(dir.join(SOCKET)).unwrap();
        let (tell, mut asks) = mpsc::channel(1);
        let board = Arc::new(Board::default());
        let who = Who { owner: other, user };
        let windows = Arc::new(Windows::new(who, board.clone(), tell, SHORT));
        let listening = {
            let windows = windows.clone();
            thread::spawn(move || accept(&listener, &windows))
        };
        let mut raw = Raw::connect(&dir);
        raw.write(own_hello().as_bytes());
        raw.ask(Request::AllMac);
        if served {
            assert_eq!(raw.next(), Some(FromDaemon::Hello(Hello::own())));
            assert_eq!(raw.next(), Some(FromDaemon::Answer(Err(Refusal::Busy))), "nobody takes it");
        } else {
            assert_eq!(raw.refused(), Some(Refusal::NotAllowed));
            assert_eq!(windows.connected.load(Ordering::SeqCst), 0);
        }
        assert_eq!(asks.try_recv().is_ok(), served);
        board.news().ended = true;
        board.changed.notify_all();
        let _ = UnixStream::connect(dir.join(SOCKET));
        listening.join().unwrap();
        fs::remove_file(dir.join(SOCKET)).unwrap();
    }
}

#[test]
fn a_window_that_does_not_begin_as_it_should_is_closed() {
    let dir = Folder::new();
    let (_server, mut asks) = start(&dir);
    let sent = |bytes: &[u8]| {
        let raw = Raw::connect(&dir);
        raw.write(bytes);
        raw.refused()
    };
    let other = r#"{"hello":{"protocol":2,"version":"9.0.0"}}"#;
    assert_eq!(sent(format!("{other}\n\"all_mac\"\n").as_bytes()), Some(Refusal::OtherProtocol));
    assert_eq!(sent(b"\"all_mac\"\n"), Some(Refusal::NotUnderstood), "no hello");
    assert_eq!(sent(b"aside 1\n"), Some(Refusal::NotUnderstood));
    assert_eq!(sent(b"\xff\xfe\n"), Some(Refusal::NotUnderstood));
    sent(&[b'a'; MAX_FROM_WINDOW * 2]);
    // Nothing, and half of one: after a while.
    let began = Instant::now();
    let (silent, half) = (Raw::connect(&dir), Raw::connect(&dir));
    half.write(b"{\"hello\"");
    assert_eq!((silent.refused(), half.refused()), (None, None));
    assert!((LINE_WITHIN..LINE_WITHIN * 10).contains(&began.elapsed()));
    assert!(next(&mut asks, SHORT).is_none(), "none of it was asked");
}

#[test]
fn each_line_gets_one_answer_in_order() {
    let dir = Folder::new();
    let (_server, mut asks) = start(&dir);
    let mut raw = Raw::open(&dir);
    raw.ask(fixed(0, 1350.0));
    raw.write(b"\xff\n\n");
    raw.write(own_hello().as_bytes());
    raw.write(b"{\"set\":{\"fan\":0,\"mode\":\"auto\"}}\n");
    raw.ask(Request::AllMac);
    let first = next(&mut asks, LONG).unwrap();
    assert_eq!(first.request, fixed(0, 1350.0));
    assert!(next(&mut asks, SHORT).is_none(), "one at a time");
    first.answer.send(Err(Refusal::NotSaved)).unwrap();
    let second = next(&mut asks, LONG).unwrap();
    assert_eq!(second.request, Request::AllMac);
    second.answer.send(Ok(4)).unwrap();
    let not = Err(Refusal::NotUnderstood);
    for answer in [Err(Refusal::NotSaved), not, not, not, Err(Refusal::UnknownMode), Ok(4)] {
        assert_eq!(raw.next(), Some(FromDaemon::Answer(answer)));
    }
    // One too long: after it there is no telling where the next begins.
    raw.write(&[b'a'; MAX_FROM_WINDOW + 1]);
    assert_eq!(raw.next(), Some(FromDaemon::Answer(not)));
    assert_eq!(raw.next(), None);
    // Half a line, after which nothing comes.
    let mut half = Raw::open(&dir);
    half.write(b"\"all");
    assert_eq!(half.next(), None);
    assert!(next(&mut asks, SHORT).is_none());
}

#[test]
fn requests_are_paced() {
    let dir = Folder::new();
    let (_server, _asks) = start(&dir);
    let mut raw = Raw::open(&dir);
    let began = Instant::now();
    raw.write(&b"x\n".repeat(20));
    for _ in 0..20 {
        raw.next().unwrap();
    }
    assert!(began.elapsed() >= PACE * 19);
}

#[test]
fn a_daemon_that_is_stuck_leaves_the_others_served_and_does_nothing_late() {
    let dir = Folder::new();
    let (server, mut asks) = start_with(&dir, SHORT);
    let mut raw = Raw::open(&dir);
    // More than there is room for, one after another: nothing piles up.
    for _ in 0..MAX_WINDOWS + ROOT_MORE + 3 {
        raw.ask(fixed(0, 1350.0));
        assert_eq!(raw.next(), Some(FromDaemon::Answer(Err(Refusal::Busy))));
    }
    server.publish(&numbered(5));
    assert_eq!(raw.next(), Some(FromDaemon::State(numbered(5))), "told all the same");
    let mut other = Raw::open(&dir);
    assert!(next(&mut asks, SHORT).is_none(), "what was called off is not done later");
    other.ask(Request::AllMac);
    let ask = next(&mut asks, LONG).unwrap();
    assert_eq!(ask.request, Request::AllMac);
    // Taken, and never answered: it cannot be said whether it was done.
    assert_eq!(other.next(), None);
    drop(ask);
    raw.ask(Request::AllMac);
    next(&mut asks, LONG).unwrap().answer.send(Ok(6)).unwrap();
    assert_eq!(raw.next(), Some(FromDaemon::Answer(Ok(6))));
}

#[test]
fn a_window_that_does_not_read_holds_up_nobody_and_gets_the_newest_only() {
    let dir = Folder::new();
    let (server, mut asks) = start(&dir);
    let (deaf, mut reads) = (Raw::open(&dir), Raw::open(&dir));
    let mut last = 0;
    let mut slowest = Duration::ZERO;
    for revision in 1..=3000 {
        let began = Instant::now();
        server.publish(&numbered(revision));
        slowest = slowest.max(began.elapsed());
    }
    // Were the deaf one waited for, one would take that long.
    assert!(slowest < LINE_WITHIN * 9 / 10, "{slowest:?}");
    let mut told = 0;
    while last < 3000 {
        let Some(FromDaemon::State(state)) = reads.next() else { panic!("not told") };
        assert!(state.revision > last);
        (last, told) = (state.revision, told + 1);
    }
    assert!(told <= 3000);
    reads.ask(Request::AllMac);
    next(&mut asks, LONG).unwrap().answer.send(Ok(1)).unwrap();
    assert_eq!(reads.next(), Some(FromDaemon::Answer(Ok(1))));
    // The same again is no news.
    server.publish(&numbered(3000));
    server.publish(&numbered(3001));
    assert_eq!(reads.next(), Some(FromDaemon::State(numbered(3001))));

    // The other is given up after a while: what it reads then ends, and before the newest.
    thread::sleep(LINE_WITHIN + SHORT * 5);
    let mut deaf = deaf;
    let mut heard = 0;
    while let Ok(Some(line)) = deaf.0.next(Some(LONG)) {
        let Some(FromDaemon::State(state)) = FromDaemon::from_line(&line) else { panic!("not a state") };
        heard = state.revision;
    }
    assert!(heard < 3001, "{heard}");
}

#[test]
fn so_many_at_once_and_no_more() {
    let dir = Folder::new();
    let (_server, mut asks) = start(&dir);
    // Who runs the test owns the folder, and is root to it.
    const PLACES: usize = MAX_WINDOWS + ROOT_MORE;
    let mut all: Vec<Raw> = (0..PLACES).map(|_| Raw::open(&dir)).collect();
    assert_eq!(Raw::connect(&dir).refused(), Some(Refusal::TooMany));
    // The others are served still.
    all[0].ask(Request::AllMac);
    next(&mut asks, LONG).unwrap().answer.send(Ok(1)).unwrap();
    assert_eq!(all[0].next(), Some(FromDaemon::Answer(Ok(1))));
    // Gone without a word, one with a request on its way, one in the middle of a line.
    all[1].ask(Request::AllMac);
    all[2].write(b"\"all");
    all.clear();
    let ask = next(&mut asks, LONG).unwrap();
    let _ = ask.answer.send(Ok(1));
    let until = Instant::now() + LONG;
    let mut again: Vec<Raw> = Vec::new();
    while again.len() < PLACES {
        assert!(Instant::now() < until, "there is no room again");
        let mut raw = Raw::connect(&dir);
        raw.write(own_hello().as_bytes());
        raw.next();
        if matches!(raw.next(), Some(FromDaemon::State(_))) {
            again.push(raw);
        }
    }
}

#[test]
fn an_answer_goes_after_the_state_it_is_about() {
    let (ours, theirs) = UnixStream::pair().unwrap();
    let board = Board::default();
    let out = Out { stream: &ours, board: &board, told: Mutex::new(0) };
    let news = |number, revision| {
        let line = FromDaemon::State(numbered(revision)).to_line().unwrap();
        *board.news() = News { number, line: Some(line.into()), ended: false };
    };
    news(1, 4);
    out.answer(Ok(4)).unwrap();
    out.answer(Err(Refusal::Changed)).unwrap();
    news(2, 5);
    out.answer(Ok(5)).unwrap();
    let mut raw = Raw(Lines::new(theirs, MAX_FROM_DAEMON));
    for message in [
        FromDaemon::State(numbered(4)),
        FromDaemon::Answer(Ok(4)),
        FromDaemon::Answer(Err(Refusal::Changed)),
        FromDaemon::State(numbered(5)),
        FromDaemon::Answer(Ok(5)),
    ] {
        assert_eq!(raw.next(), Some(message));
    }
}

#[test]
fn every_connection_ends_with_the_server() {
    ends_with_the_server(false);
    ends_with_the_server(true);
}

/// With a request on its way, or with every window only looking on.
fn ends_with_the_server(asking: bool) {
    let dir = Folder::new();
    let (server, asks) = start(&dir);
    let board = Arc::downgrade(&server.board);
    let mut windows: Vec<Raw> = (0..3).map(|_| Raw::open(&dir)).collect();
    if asking {
        windows[0].ask(Request::AllMac);
    }
    let began = Instant::now();
    drop((server, asks));
    assert!(began.elapsed() < LINE_WITHIN, "it waits for none of them");
    for window in &mut windows {
        assert_eq!(window.next(), None);
    }
    // Nor is any thread left with it.
    let until = Instant::now() + LONG;
    while board.strong_count() > 0 {
        assert!(Instant::now() < until, "a thread goes on");
        thread::sleep(PACE);
    }
}

#[test]
fn files_sent_along_are_closed_and_so_is_the_connection() {
    let dir = Folder::new();
    let (_server, mut asks) = start(&dir);
    // With its hello, with a request, and with nothing else to read: one, and the most there can be.
    for (hello, words) in [(false, &b"{\"hello\""[..]), (true, b"\"all_mac\"\n"), (true, b"x")] {
        for count in [1, 2, 254] {
            let mut raw = if hello { Raw::open(&dir) } else { Raw::connect(&dir) };
            let (mut ours, theirs) = UnixStream::pair().unwrap();
            assert_eq!(system::send_along(&raw.0.stream, words, &vec![theirs.as_fd(); count]).unwrap(), words.len());
            drop(theirs);
            while let Some(told) = raw.next() {
                assert!(matches!(told, FromDaemon::Hello(_) | FromDaemon::Answer(Err(Refusal::NotUnderstood))));
            }
            // The other end only reads as closed once every copy of it is. On macOS the limit cannot
            // be set any more then.
            let _ = ours.set_read_timeout(Some(LONG));
            assert_eq!(ours.read(&mut [0]).unwrap(), 0, "{count}");
        }
    }
    assert!(next(&mut asks, SHORT).is_none(), "none of it was asked");
}

#[test]
fn many_messages_with_files_leave_none_open_whatever_is_read_at_once() {
    let (sends, reads) = UnixStream::pair().unwrap();
    let (mut ours, theirs) = UnixStream::pair().unwrap();
    for words in [&b"a"[..], b"", b"b", b"", b""] {
        // One without a byte may be refused: then nothing was sent.
        let _ = system::send_along(&sends, words, &[theirs.as_fd(); 100]);
    }
    drop((sends, theirs));
    let mut some = [0; 1024];
    while system::receive(&reads, &mut some).unwrap() != (0, false) {}
    let _ = ours.set_read_timeout(Some(LONG));
    assert_eq!(ours.read(&mut [0]).unwrap(), 0);
}

#[test]
fn a_user_cannot_keep_the_socket_from_being_replaced() {
    /// `UF_IMMUTABLE`: `chflags uchg`.
    const IMMUTABLE: u32 = 2;
    let dir = Folder::new();
    let path = dir.join(SOCKET);
    let lock = || {
        system::set_flags(&path, IMMUTABLE).unwrap();
        assert_eq!(fs::remove_file(&path).unwrap_err().kind(), io::ErrorKind::PermissionDenied);
    };
    // Unlocked in any case, or it would stay behind when this fails.
    let gone = || system::set_flags(&path, 0).is_err() && !path.exists();
    let (server, asks) = start(&dir);
    lock();
    drop((server, asks));
    assert!(gone(), "it goes with the server");
    // One that a killed daemon left.
    drop(UnixListener::bind(&path).unwrap());
    lock();
    let removed = remove(&path, me(&dir));
    assert!(gone(), "{removed:?}");
    remove(&path, me(&dir)).unwrap();
}

#[test]
fn root_gets_in_when_the_user_has_every_place() {
    let (tell, _asks) = mpsc::channel(1);
    let windows = Arc::new(Windows::new(Who { owner: 0, user: Some(501) }, Arc::default(), tell, SHORT));
    let users: Vec<Seat> = (0..MAX_WINDOWS).map(|_| Seat::take(&windows, false).unwrap()).collect();
    assert!(Seat::take(&windows, false).is_none());
    let roots: Vec<Seat> = (0..ROOT_MORE).map(|_| Seat::take(&windows, true).unwrap()).collect();
    assert!(Seat::take(&windows, true).is_none(), "that has an end too");
    drop(users);
    assert!(Seat::take(&windows, false).is_some());
    drop(roots);
    assert_eq!(windows.connected.load(Ordering::SeqCst), 0);
}

#[test]
fn the_requests_of_all_the_users_windows_are_paced_together() {
    let (tell, _asks) = mpsc::channel(1);
    let windows = Windows::new(Who { owner: 0, user: Some(501) }, Arc::default(), tell, SHORT);
    let began = Instant::now();
    thread::scope(|scope| {
        for _ in 0..MAX_WINDOWS {
            scope.spawn(|| (0..2).for_each(|_| windows.wait_its_turn()));
        }
    });
    assert!(began.elapsed() >= APART * (MAX_WINDOWS as u32 * 2 - 1));
}

#[test]
fn a_user_who_is_let_in_may_from_then_on() {
    let top = Folder::new();
    let dir = top.join("run");
    let owner = me(&top);
    let (server, _asks) = Server::start(&dir, Who { owner, user: None }).unwrap();
    assert!(!locked(&server.who).may(owner + 1));
    // Only root can give the socket away: here that fails, and the caller opens a new one.
    let _ = server.allow(owner + 1);
    let who = *locked(&server.who);
    assert!(who.may(owner + 1) && who.may(owner) && !who.may(owner + 2));
}
