//! A window's end of the socket.
//!
//! A [`Client`] keeps a window connected for as long as it runs, on a thread of its own: a daemon
//! that ends, or is started anew, is found again. What is asked for while there is no connection
//! is not kept for later, when nobody would expect it any more. [`request`] is for a command that
//! asks for one thing and ends.

#[cfg(test)]
mod tests;

use std::collections::VecDeque;
use std::fs;
use std::io;
use std::net::Shutdown;
use std::os::unix::fs::FileTypeExt as _;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use anemo_core::system;

use super::wire::{
    Answer, FromDaemon, FromWindow, Hello, MAX_FROM_DAEMON, MAX_FROM_WINDOW, PROTOCOL, Refusal, Request, State,
};
use super::{LINE_WITHIN, Lines, SOCKET, send};
use crate::lease;

/// How long before it connects again: at first, and at most.
const AGAIN_FIRST: Duration = Duration::from_millis(250);
const AGAIN_LONGEST: Duration = Duration::from_secs(4);

/// Why there is no connection.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Apart {
    /// No daemon listens: there is none, it is an older one, or it is just being started.
    NoDaemon,
    /// Only the user who installed the daemon, and root, may.
    NotAllowed,
    /// The daemon speaks another protocol. This is how it said hello.
    OtherProtocol(Hello),
    /// Too many windows are connected already.
    TooMany,
    /// It was there, and the connection broke. Whatever was not answered may have been done or not.
    Lost,
    /// What is there cannot be trusted or understood, in words.
    Unusable(String),
}

/// What a [`Client`] tells its window.
#[derive(Clone, Debug, PartialEq)]
pub enum News {
    /// It is connected to this daemon. Its state comes next.
    Connected(Hello),
    State(State),
    /// To the oldest request that has none yet.
    Answer(Answer),
    /// It is not connected, and tries again. Said once for each reason in a row.
    Apart(Apart),
}

/// Why a request was not sent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NotSent {
    /// There is no connection.
    Apart,
    /// The daemon has yet to answer so much that it might not take this at once.
    Waiting,
    /// It has curves for more fans than there can be.
    TooLong,
}

/// A connection on which both have said hello.
struct Connection {
    lines: Lines,
    hello: Hello,
}

impl Connection {
    /// Connects to the daemon, once it is sure that it is `owner`'s, which is root.
    fn open(dir: &Path, owner: u32) -> Result<Connection, Apart> {
        let unusable = |e: io::Error| match e.kind() {
            io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused => Apart::NoDaemon,
            io::ErrorKind::PermissionDenied => Apart::NotAllowed,
            _ => Apart::Unusable(e.to_string()),
        };
        let path = dir.join(SOCKET);
        let meta = fs::symlink_metadata(&path).map_err(unusable)?;
        let folder = fs::symlink_metadata(dir).map_err(unusable)?;
        lease::check(dir, folder.is_dir(), &folder, owner).map_err(unusable)?;
        // Whose it is does not matter: only `owner` could have put it there.
        if !meta.file_type().is_socket() {
            return Err(Apart::Unusable(format!("{} is not what anemo made", path.display())));
        }
        Connection::over(UnixStream::connect(&path).map_err(unusable)?, owner)
    }

    /// The same, over a socket that is connected already.
    fn over(stream: UnixStream, owner: u32) -> Result<Connection, Apart> {
        let broken = |e: io::Error| match e.kind() {
            io::ErrorKind::TimedOut => Apart::Unusable("the daemon does not answer".into()),
            io::ErrorKind::InvalidData => not_understood(),
            _ => Apart::Lost,
        };
        if system::peer_uid(&stream).map_err(broken)? != owner {
            return Err(Apart::Unusable("another user's process listens on the daemon's socket".into()));
        }
        let own = FromWindow::Hello(Hello::own()).to_line().ok_or_else(not_understood)?;
        // One that turns this window away may have closed already, and its reason is there to read.
        let _ = send(&stream, &own, LINE_WITHIN);
        let mut lines = Lines::new(stream, MAX_FROM_DAEMON);
        let line = lines.next(Some(LINE_WITHIN)).map_err(broken)?.ok_or(Apart::Lost)?;
        match FromDaemon::from_line(&line) {
            Some(FromDaemon::Hello(hello)) if hello.protocol == PROTOCOL => Ok(Connection { lines, hello }),
            Some(FromDaemon::Hello(hello)) => Err(Apart::OtherProtocol(hello)),
            _ => Err(not_understood()),
        }
    }

    /// The next message that this version knows. Without `within` it is waited for without end.
    fn next(&mut self, within: Option<Duration>) -> Result<FromDaemon, Apart> {
        let until = within.map(|within| Instant::now() + within);
        loop {
            let left = until.map(|until| until.saturating_duration_since(Instant::now()));
            let line = match self.lines.next(left) {
                Ok(Some(line)) => line,
                Err(e) if e.kind() == io::ErrorKind::InvalidData => return Err(not_understood()),
                _ => return Err(Apart::Lost),
            };
            return match FromDaemon::from_line(&line) {
                Some(FromDaemon::Unknown) => continue,
                // These are about the window, not about a request of its.
                Some(FromDaemon::Answer(Err(Refusal::NotAllowed))) => Err(Apart::NotAllowed),
                Some(FromDaemon::Answer(Err(Refusal::TooMany))) => Err(Apart::TooMany),
                Some(FromDaemon::Answer(Err(Refusal::OtherProtocol))) => Err(Apart::OtherProtocol(self.hello.clone())),
                Some(FromDaemon::Hello(_)) | None => Err(not_understood()),
                Some(message) => Ok(message),
            };
        }
    }
}

fn not_understood() -> Apart {
    Apart::Unusable("what the daemon says is not understood".into())
}

/// Asks the daemon for one thing and waits `within` that time for its answer. [`Apart::Lost`] when
/// that does not come: it may have been done or not.
pub fn request(dir: &Path, owner: u32, request: Request, within: Duration) -> Result<Answer, Apart> {
    let mut connection = Connection::open(dir, owner)?;
    let Some(line) = FromWindow::Request(request).to_line() else { return Ok(Err(Refusal::NotUnderstood)) };
    // Turned away meanwhile: the reason is there to read.
    let _ = send(&connection.lines.stream, &line, LINE_WITHIN);
    let until = Instant::now() + within;
    loop {
        if let FromDaemon::Answer(answer) = connection.next(Some(until.saturating_duration_since(Instant::now())))? {
            return Ok(answer);
        }
    }
}

/// Keeps a window connected until it is dropped, which waits for nothing.
pub struct Client(Arc<Shared>);

#[derive(Default)]
struct Shared {
    link: Mutex<Link>,
    /// Wakes the thread from its pause when the client is dropped.
    ended: Condvar,
}

#[derive(Default)]
struct Link {
    /// The connection to write to, while there is one.
    stream: Option<UnixStream>,
    /// How long each request is that has no answer yet.
    unanswered: VecDeque<usize>,
    ended: bool,
}

impl Shared {
    fn link(&self) -> MutexGuard<'_, Link> {
        self.link.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Client {
    /// Connects to the daemon in this folder, which must be `owner`'s, and has `tell` called with
    /// all news, on a thread of its own.
    pub fn start(dir: &Path, owner: u32, tell: impl FnMut(News) + Send + 'static) -> io::Result<Client> {
        let client = Client(Arc::default());
        let (shared, dir) = (client.0.clone(), dir.to_owned());
        thread::Builder::new().name("remote".into()).spawn(move || keep_connected(&shared, &dir, owner, tell))?;
        Ok(client)
    }

    /// Sends a request now or not at all. It does not wait: what has no answer yet is never more
    /// than one line of the longest, which the kernel takes at once.
    pub fn send(&self, request: Request) -> Result<(), NotSent> {
        let mut link = self.0.link();
        let Link { stream: Some(stream), unanswered, .. } = &mut *link else { return Err(NotSent::Apart) };
        let Some(line) = FromWindow::Request(request).to_line() else { return Err(NotSent::TooLong) };
        let bytes = line.len() + 1;
        if unanswered.iter().sum::<usize>() + bytes > MAX_FROM_WINDOW + 1 {
            return Err(NotSent::Waiting);
        }
        if send(stream, &line, LINE_WITHIN).is_err() {
            // The thread finds it broken, and says so.
            let _ = stream.shutdown(Shutdown::Both);
            link.stream = None;
            return Err(NotSent::Apart);
        }
        unanswered.push_back(bytes);
        Ok(())
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        let mut link = self.0.link();
        link.ended = true;
        if let Some(stream) = link.stream.take() {
            let _ = stream.shutdown(Shutdown::Both);
        }
        self.0.ended.notify_all();
    }
}

fn keep_connected(shared: &Shared, dir: &Path, owner: u32, mut tell: impl FnMut(News)) {
    let mut pause = AGAIN_FIRST;
    let mut said = None;
    loop {
        let why = match Connection::open(dir, owner) {
            Ok(connection) => stay(shared, connection, |news| {
                // It is only well connected once it is told the state.
                if matches!(news, News::State(_)) {
                    (pause, said) = (AGAIN_FIRST, None);
                }
                tell(news);
            }),
            Err(why) => why,
        };
        let link = shared.link();
        if link.ended {
            return;
        }
        drop(link);
        if said.as_ref() != Some(&why) {
            tell(News::Apart(why.clone()));
            said = Some(why);
        }
        let waited = shared.ended.wait_timeout_while(shared.link(), pause, |link| !link.ended);
        if waited.unwrap_or_else(PoisonError::into_inner).0.ended {
            return;
        }
        pause = (pause * 2).min(AGAIN_LONGEST);
    }
}

/// Passes on what the daemon says until the connection ends, and why it did.
fn stay(shared: &Shared, mut connection: Connection, mut tell: impl FnMut(News)) -> Apart {
    let Ok(writes) = connection.lines.stream.try_clone() else { return Apart::Lost };
    let mut link = shared.link();
    if link.ended {
        return Apart::Lost;
    }
    link.stream = Some(writes);
    drop(link);
    let mut hello = Some(connection.hello.clone());
    let why = loop {
        let message = match connection.next(None) {
            Ok(message) => message,
            Err(why) => break why,
        };
        // Not before it says more than that: it may turn this window away.
        if let Some(hello) = hello.take() {
            tell(News::Connected(hello));
        }
        match message {
            FromDaemon::State(state) => tell(News::State(state)),
            FromDaemon::Answer(answer) => {
                shared.link().unanswered.pop_front();
                tell(News::Answer(answer));
            }
            FromDaemon::Hello(_) | FromDaemon::Unknown => {}
        }
    };
    let mut link = shared.link();
    link.stream = None;
    link.unanswered.clear();
    why
}
