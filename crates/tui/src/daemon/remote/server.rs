//! The daemon's end of the socket.
//!
//! It takes what a user's process sends, as root, so nothing that process does costs more than a
//! fixed amount: there are at most [`MAX_WINDOWS`] connections with two threads each, each holds
//! one line and has one request on its way, every wait for it to say or take something has an end,
//! and its requests are paced.
//!
//! None of this is on the daemon's own thread. That takes requests when it gets to it
//! ([`Asks::next`]), and [`Server::publish`] only puts the state where the connections find it:
//! the newest alone, so a window that does not read holds up nothing and nothing piles up for it.

#[cfg(test)]
mod tests;

use std::fs::{self, Permissions};
use std::io;
use std::net::Shutdown;
use std::os::unix::fs::{PermissionsExt as _, lchown};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc as std_mpsc;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::Duration;

use anemo_core::system;
use tokio::sync::mpsc;

use super::wire::{Answer, Ask, FromDaemon, FromWindow, Hello, MAX_FROM_WINDOW, PROTOCOL, Refusal, Request, State};
use super::{LINE_WITHIN, Lines, SOCKET, send};
use crate::lease;

/// How many windows may be connected at once.
const MAX_WINDOWS: usize = 16;
/// How long the daemon has to take a request, and then again to answer it.
const ANSWER_WITHIN: Duration = Duration::from_secs(5);
/// How long after a line of a window's the next one is read, and after a connection that was turned
/// away the next one is taken.
const PACE: Duration = Duration::from_millis(20);

/// Who may control the fans.
#[derive(Clone, Copy, Debug)]
pub struct Who {
    /// Root, whose folder the socket is in.
    pub owner: u32,
    /// The user who installed the daemon. `None`: root alone.
    pub user: Option<u32>,
}

impl Who {
    fn may(self, uid: u32) -> bool {
        uid == self.owner || self.user == Some(uid)
    }
}

/// The daemon's end. Dropping it closes every connection and removes the socket, and waits for
/// nothing.
pub struct Server {
    path: PathBuf,
    board: Arc<Board>,
}

/// The requests of all windows, for the daemon to take one by one.
pub struct Asks(mpsc::Receiver<Slot>);

/// A request until the daemon takes it. Its window may take it back before.
type Slot = Arc<Mutex<Option<Ask>>>;

impl Asks {
    /// The next request, whose window waits for the answer. One that was told [`Refusal::Busy`] in
    /// the meantime does not come any more. `None` once the server is gone. Nothing is lost when
    /// this is dropped before it is done.
    pub async fn next(&mut self) -> Option<Ask> {
        loop {
            let slot = self.0.recv().await?;
            let ask = locked(&slot).take();
            if ask.is_some() {
                return ask;
            }
        }
    }
}

impl Server {
    /// Listens in the lease's folder. A socket a killed daemon left is replaced; one that another
    /// daemon listens on is [`io::ErrorKind::AddrInUse`].
    pub fn start(dir: &Path, who: Who) -> io::Result<(Server, Asks)> {
        Server::start_with(dir, who, ANSWER_WITHIN)
    }

    fn start_with(dir: &Path, who: Who, answer_within: Duration) -> io::Result<(Server, Asks)> {
        lease::folder(dir, who.owner)?;
        let path = dir.join(SOCKET);
        if UnixStream::connect(&path).is_ok() {
            return Err(io::ErrorKind::AddrInUse.into());
        }
        match fs::remove_file(&path) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
            _ => {}
        }
        let listener = UnixListener::bind(&path)?;
        let board = Arc::new(Board::default());
        // From here on the socket goes when this fails.
        let server = Server { path, board: board.clone() };
        // Until here others could have connected, had they got the right: they are turned away.
        fs::set_permissions(&server.path, Permissions::from_mode(0o600))?;
        if let Some(user) = who.user.filter(|user| *user != who.owner) {
            lchown(&server.path, Some(user), None)?;
        }
        let (tell, asks) = mpsc::channel(MAX_WINDOWS);
        let windows = Windows { who, board, tell, answer_within, connected: AtomicUsize::new(0) };
        thread::Builder::new().name("remote".into()).spawn(move || accept(&listener, &Arc::new(windows)))?;
        Ok((server, Asks(asks)))
    }

    /// Has every window told how things stand, unless they were told just that. It does not wait
    /// for them. A window reads the state before the answer to a request, when it is published
    /// before that is answered.
    pub fn publish(&self, state: &State) {
        // It fits, with no more fans than there can be.
        let Some(line) = FromDaemon::State(state.clone()).to_line() else { return };
        let mut news = self.board.news();
        if news.line.as_deref() != Some(line.as_str()) {
            news.line = Some(line.into());
            news.number += 1;
            self.board.changed.notify_all();
        }
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.board.news().ended = true;
        self.board.changed.notify_all();
        // Wakes the thread that listens, which then ends.
        let _ = UnixStream::connect(&self.path);
        let _ = fs::remove_file(&self.path);
    }
}

/// Where the connections find the newest state. Its lock is never held over a wait for a window.
#[derive(Default)]
struct Board {
    news: Mutex<News>,
    changed: Condvar,
}

#[derive(Default)]
struct News {
    /// Goes up with each new line.
    number: u64,
    line: Option<Arc<str>>,
    ended: bool,
}

impl Board {
    fn news(&self) -> MutexGuard<'_, News> {
        locked(&self.news)
    }
}

/// What all connections share.
struct Windows {
    who: Who,
    board: Arc<Board>,
    tell: mpsc::Sender<Slot>,
    answer_within: Duration,
    connected: AtomicUsize,
}

/// A place among the [`MAX_WINDOWS`], free again once this is dropped.
struct Seat(Arc<Windows>);

impl Seat {
    fn take(windows: &Arc<Windows>) -> Option<Seat> {
        let seat = Seat(windows.clone());
        (windows.connected.fetch_add(1, Ordering::SeqCst) < MAX_WINDOWS).then_some(seat)
    }
}

impl Drop for Seat {
    fn drop(&mut self) {
        self.0.connected.fetch_sub(1, Ordering::SeqCst);
    }
}

fn accept(listener: &UnixListener, windows: &Arc<Windows>) {
    loop {
        let stream = listener.accept();
        if windows.board.news().ended {
            return;
        }
        let Ok((stream, _)) = stream else {
            // Out of files, say: not to be tried in a spin.
            thread::sleep(Duration::from_millis(200));
            continue;
        };
        // Asked before anything else, so others cannot take the places either.
        if !system::peer_uid(&stream).is_ok_and(|uid| windows.who.may(uid)) {
            turn_away(&stream, Refusal::NotAllowed);
            thread::sleep(PACE);
            continue;
        }
        let Some(seat) = Seat::take(windows) else {
            turn_away(&stream, Refusal::TooMany);
            thread::sleep(PACE);
            continue;
        };
        let serving = move || {
            serve(&stream, &seat.0);
            drop(stream);
            // Its place stays taken a moment, so nobody has threads made without pause.
            thread::sleep(PACE);
        };
        // When there is no thread to be had, the connection closes.
        let _ = thread::Builder::new().name("window".into()).spawn(serving);
    }
}

/// Says why, if that can be done at once, before the connection closes.
fn turn_away(stream: &UnixStream, why: Refusal) {
    if stream.set_nonblocking(true).is_ok() {
        let hello = FromDaemon::Hello(Hello::own()).to_line();
        let why = FromDaemon::Answer(Err(why)).to_line();
        if let (Some(hello), Some(why)) = (hello, why) {
            let _ = io::Write::write(&mut &*stream, format!("{hello}\n{why}\n").as_bytes());
        }
    }
}

/// One window, until it is gone or says what it should not.
fn serve(stream: &UnixStream, windows: &Windows) {
    let Ok(reads) = stream.try_clone() else { return };
    let mut lines = Lines::new(reads, MAX_FROM_WINDOW);
    let out = Out { stream, board: &windows.board, told: Mutex::new(0) };
    if out.say(&FromDaemon::Hello(Hello::own())).is_err() {
        return;
    }
    let refused = match lines.next(Some(LINE_WITHIN)) {
        Ok(Some(line)) => match FromWindow::from_line(&line) {
            Ok(FromWindow::Hello(hello)) if hello.protocol == PROTOCOL => None,
            Ok(FromWindow::Hello(_)) => Some(Refusal::OtherProtocol),
            _ => Some(Refusal::NotUnderstood),
        },
        Err(e) if e.kind() == io::ErrorKind::InvalidData => Some(Refusal::NotUnderstood),
        _ => return,
    };
    if let Some(why) = refused {
        let _ = out.say(&FromDaemon::Answer(Err(why)));
        return;
    }
    let gone = AtomicBool::new(false);
    thread::scope(|scope| {
        let telling = || {
            out.keep_told(&gone);
            // Ends the reading below, when it is this that failed or the server that ended.
            let _ = stream.shutdown(Shutdown::Both);
        };
        if thread::Builder::new().name("window state".into()).spawn_scoped(scope, telling).is_ok() {
            take_requests(&mut lines, &out, windows);
        }
        // Under the lock, so the other thread is either waiting or has yet to look.
        let news = windows.board.news();
        gone.store(true, Ordering::SeqCst);
        drop(news);
        windows.board.changed.notify_all();
        let _ = stream.shutdown(Shutdown::Both);
    });
}

fn take_requests(lines: &mut Lines, out: &Out<'_>, windows: &Windows) {
    loop {
        let (answer, over) = match lines.next(None) {
            Ok(Some(line)) => match FromWindow::from_line(&line) {
                Ok(FromWindow::Request(request)) => match windows.ask(request) {
                    Some(answer) => (answer, false),
                    None => return,
                },
                Ok(FromWindow::Hello(_)) => (Err(Refusal::NotUnderstood), false),
                Err(why) => (Err(why), false),
            },
            // Where the next line would begin is not known.
            Err(e) if e.kind() == io::ErrorKind::InvalidData => (Err(Refusal::NotUnderstood), true),
            _ => return,
        };
        if out.answer(answer).is_err() || over {
            return;
        }
        thread::sleep(PACE);
    }
}

impl Windows {
    /// Has the daemon do it. `None` when it took the request and what came of it is not known, or
    /// it ends: then the connection is closed, and the window sees how things stand once it is back.
    fn ask(&self, request: Request) -> Option<Answer> {
        let (answer, answered) = std_mpsc::channel();
        let slot: Slot = Arc::new(Mutex::new(Some(Ask { request, answer })));
        // Not held on to here: when it is dropped with the server, no answer is waited for.
        let waiting = Arc::downgrade(&slot);
        match self.tell.try_send(slot) {
            Ok(()) => {}
            Err(mpsc::error::TrySendError::Full(_)) => return Some(Err(Refusal::Busy)),
            Err(mpsc::error::TrySendError::Closed(_)) => return None,
        }
        match answered.recv_timeout(self.answer_within) {
            Ok(answer) => return Some(answer),
            Err(std_mpsc::RecvTimeoutError::Disconnected) => return None,
            Err(std_mpsc::RecvTimeoutError::Timeout) => {}
        }
        // Taken back, so it is not done later, when nobody expects it any more.
        if waiting.upgrade().is_some_and(|slot| locked(&slot).take().is_some()) {
            return Some(Err(Refusal::Busy));
        }
        answered.recv_timeout(self.answer_within).ok()
    }
}

/// What goes to one window, from the thread that takes its requests and the one that keeps it told.
struct Out<'a> {
    stream: &'a UnixStream,
    board: &'a Board,
    /// The number of the state it was told last. Locked while a line is on its way.
    told: Mutex<u64>,
}

impl Out<'_> {
    /// Tells it this, before it is told any state.
    fn say(&self, message: &FromDaemon) -> io::Result<()> {
        let line = message.to_line().ok_or(io::ErrorKind::InvalidData)?;
        send(self.stream, &line, LINE_WITHIN)
    }

    /// Answers a request, after the state when there is a newer one.
    fn answer(&self, answer: Answer) -> io::Result<()> {
        let mut told = locked(&self.told);
        self.catch_up(&mut told)?;
        self.say(&FromDaemon::Answer(answer))
    }

    fn catch_up(&self, told: &mut u64) -> io::Result<()> {
        let newest = {
            let news = self.board.news();
            news.line.clone().filter(|_| news.number > *told).map(|line| (news.number, line))
        };
        if let Some((number, line)) = newest {
            send(self.stream, &line, LINE_WITHIN)?;
            *told = number;
        }
        Ok(())
    }

    /// Tells it each newer state, until it is `gone`, does not take one, or the server ends.
    fn keep_told(&self, gone: &AtomicBool) {
        let mut seen = 0;
        loop {
            {
                let idle = |news: &mut News| news.number == seen && !news.ended && !gone.load(Ordering::SeqCst);
                let news = self.board.changed.wait_while(self.board.news(), idle);
                let news = news.unwrap_or_else(PoisonError::into_inner);
                if news.ended || gone.load(Ordering::SeqCst) {
                    return;
                }
                seen = news.number;
            }
            if self.catch_up(&mut locked(&self.told)).is_err() {
                return;
            }
        }
    }
}

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}
