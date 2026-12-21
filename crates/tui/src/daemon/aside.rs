//! How an anemo with a screen has the daemon step aside, over a socket beside the lease.
//!
//! The anemo connects and sends `aside 1`, the number being the protocol's. The daemon hands its
//! fans back, lets the lease go and answers `aside`, or `no: ` and why. It stays aside until the
//! connection ends, however that comes about: the kernel closes it when the anemo is killed. So
//! there is nothing to say as it ends, and nothing left behind. Curves do not go over the socket:
//! the anemo writes them to the daemon's file (`system_curves`), which the daemon reads anew then.
//!
//! Only root can reach the socket: it is root's alone, in the lease's folder, which is checked. And
//! each side asks the kernel who the other is. Neither can be held up by the other: lines are
//! short, waits have an end, and the daemon serves the socket on threads of their own, so it
//! answers a connection even while it is busy, and is never kept from its fans by one.

#[cfg(test)]
mod tests;

use std::fs::{self, Permissions};
use std::io::{self, Read, Write};
use std::os::unix::fs::{FileTypeExt as _, PermissionsExt as _};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc as std_mpsc;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use anemo_core::system;
use tokio::sync::mpsc::UnboundedSender;

use crate::lease;

const SOCKET: &str = "control.sock";
const REQUEST: &str = "aside 1";
const ANSWER: &str = "aside";
const REFUSAL: &str = "no: ";
/// The longest line either side reads.
const MAX_LINE: usize = 200;
/// How long the daemon waits for a line, and for its own to be taken.
const LINE_WITHIN: Duration = Duration::from_secs(2);
/// How many anemo may be connected at once.
const MAX_CLIENTS: usize = 8;

/// What the socket tells the daemon.
pub enum Ask {
    /// An anemo asks it to step aside, and waits for it on `done`.
    Aside { client: u64, done: std_mpsc::Sender<()> },
    /// That anemo is gone.
    Gone { client: u64 },
}

/// The daemon's end. Dropping it removes the socket.
pub struct Server {
    path: PathBuf,
    ended: Arc<AtomicBool>,
}

impl Server {
    /// Listens in the lease's folder. A socket a killed daemon left is replaced; one that another
    /// daemon listens on is [`io::ErrorKind::AddrInUse`].
    pub fn start(dir: &Path, owner: u32, asks: UnboundedSender<Ask>) -> io::Result<Server> {
        lease::folder(dir, owner)?;
        let path = dir.join(SOCKET);
        if UnixStream::connect(&path).is_ok() {
            return Err(io::ErrorKind::AddrInUse.into());
        }
        match fs::remove_file(&path) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
            _ => {}
        }
        let listener = UnixListener::bind(&path)?;
        // Until here others could have connected, had they got the right: they are turned away.
        fs::set_permissions(&path, Permissions::from_mode(0o600))?;
        let ended = Arc::new(AtomicBool::new(false));
        let server = Server { path, ended: ended.clone() };
        thread::Builder::new().name("socket".into()).spawn(move || accept(&listener, owner, &asks, &ended))?;
        Ok(server)
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.ended.store(true, Ordering::SeqCst);
        // Wakes the thread, which then ends.
        let _ = UnixStream::connect(&self.path);
        let _ = fs::remove_file(&self.path);
    }
}

fn accept(listener: &UnixListener, owner: u32, asks: &UnboundedSender<Ask>, ended: &AtomicBool) {
    let connected = Arc::new(AtomicUsize::new(0));
    for client in 0.. {
        let stream = listener.accept();
        if ended.load(Ordering::SeqCst) {
            return;
        }
        let Ok((stream, _)) = stream else {
            // Out of files, say: not to be tried in a spin.
            thread::sleep(Duration::from_millis(200));
            continue;
        };
        if connected.fetch_add(1, Ordering::SeqCst) >= MAX_CLIENTS {
            connected.fetch_sub(1, Ordering::SeqCst);
            continue;
        }
        let (asks, theirs) = (asks.clone(), connected.clone());
        let serving = move || {
            let _ = serve(stream, client, owner, &asks);
            theirs.fetch_sub(1, Ordering::SeqCst);
        };
        if thread::Builder::new().name("client".into()).spawn(serving).is_err() {
            connected.fetch_sub(1, Ordering::SeqCst);
        }
    }
}

/// One anemo, from its request until it is gone.
fn serve(mut stream: UnixStream, client: u64, owner: u32, asks: &UnboundedSender<Ask>) -> io::Result<()> {
    if system::peer_uid(&stream)? != owner {
        return Ok(());
    }
    stream.set_write_timeout(Some(LINE_WITHIN))?;
    let Some(request) = read_line(&mut stream, LINE_WITHIN)? else { return Ok(()) };
    if request != REQUEST {
        return writeln!(stream, "{REFUSAL}this daemon, {}, only knows \"{REQUEST}\"", env!("CARGO_PKG_VERSION"));
    }
    let (done, wait) = std_mpsc::channel();
    if asks.send(Ask::Aside { client, done }).is_err() {
        return Ok(());
    }
    // The daemon answers, or ends.
    if wait.recv().is_ok() && writeln!(stream, "{ANSWER}").is_ok() {
        until_gone(&mut stream);
    }
    let _ = asks.send(Ask::Gone { client });
    Ok(())
}

/// Reads, and drops, whatever comes until the other end is closed.
fn until_gone(stream: &mut UnixStream) {
    // This fails when the other end is closed already.
    if stream.set_read_timeout(None).is_err() {
        return;
    }
    let mut dropped = [0; 64];
    loop {
        match stream.read(&mut dropped) {
            Ok(0) => return,
            Ok(_) => {}
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(_) => return,
        }
    }
}

/// A line, without its end. `None` when the other side closes before one is whole. An error when
/// it is too long, not text, or not there `within` that time.
fn read_line(stream: &mut UnixStream, within: Duration) -> io::Result<Option<String>> {
    let until = Instant::now() + within;
    let mut line = Vec::new();
    loop {
        let left = until.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(io::ErrorKind::TimedOut.into());
        }
        // One byte at a time: what follows the line is not this one's to take.
        let mut byte = [0];
        // On macOS this fails once the other end is closed, though what it sent is still there.
        let _ = stream.set_read_timeout(Some(left));
        match stream.read(&mut byte) {
            Ok(0) => return Ok(None),
            Ok(_) if byte == *b"\n" => break,
            Ok(_) if line.len() == MAX_LINE => return Err(io::ErrorKind::InvalidData.into()),
            Ok(_) => line.push(byte[0]),
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => return Err(io::ErrorKind::TimedOut.into()),
            Err(e) => return Err(e),
        }
    }
    String::from_utf8(line).map(Some).map_err(|_| io::ErrorKind::InvalidData.into())
}

/// The daemon stays aside while this lives, or steps aside as soon as it can.
#[derive(Debug)]
pub struct Held(UnixStream);

impl Held {
    /// Whether that daemon is there still.
    fn alive(&self) -> bool {
        if self.0.set_nonblocking(true).is_err() {
            return false;
        }
        // Its answer may only come now, and is of no more use.
        let mut late = [0; MAX_LINE];
        match (&self.0).read(&mut late) {
            Ok(n) => n > 0,
            Err(e) => matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted),
        }
    }
}

/// What came of asking the daemon to step aside.
#[derive(Debug)]
pub enum Asked {
    NoDaemon,
    /// It has let the lease go.
    Aside(Held),
    /// It has not, and why. It may yet, while it is `held` to it.
    Not {
        why: String,
        held: Option<Held>,
    },
}

/// Asks the daemon to step aside, and waits `within` that time for it.
pub fn ask(dir: &Path, owner: u32, within: Duration) -> Asked {
    let not = |why: String| Asked::Not { why, held: None };
    let mut stream = match connect(dir, owner) {
        Ok(Some(stream)) => stream,
        Ok(None) => return Asked::NoDaemon,
        Err(e) => return not(e.to_string()),
    };
    let _ = stream.set_write_timeout(Some(LINE_WITHIN));
    if let Err(e) = writeln!(stream, "{REQUEST}") {
        return not(e.to_string());
    }
    match read_line(&mut stream, within) {
        Ok(Some(answer)) if answer == ANSWER => Asked::Aside(Held(stream)),
        Ok(Some(answer)) => {
            let why = answer.strip_prefix(REFUSAL).unwrap_or("its answer is not understood");
            not(why.chars().filter(|c| !c.is_control()).collect())
        }
        Ok(None) => not("it ended".into()),
        Err(e) if e.kind() == io::ErrorKind::TimedOut => {
            Asked::Not { why: "it does not answer".into(), held: Some(Held(stream)) }
        }
        Err(e) => not(e.to_string()),
    }
}

/// An anemo's side of it for as long as it runs: the daemon, whichever that is by then, is aside
/// until this is dropped or [`end`](Self::end)ed.
pub struct Link {
    dir: PathBuf,
    owner: u32,
    held: Mutex<Option<Held>>,
}

impl Link {
    pub fn new(dir: &Path, owner: u32) -> Link {
        Link { dir: dir.into(), owner, held: Mutex::new(None) }
    }

    /// Asks the daemon there is to step aside, unless that is asked of it already: one that ended
    /// and was started anew knows of nothing. Why it does not, when it does not.
    pub fn ask(&self, within: Duration) -> Option<String> {
        let mut held = self.held();
        if held.as_ref().is_some_and(Held::alive) {
            return None;
        }
        let (now, why) = match ask(&self.dir, self.owner, within) {
            Asked::NoDaemon => (None, None),
            Asked::Aside(held) => (Some(held), None),
            Asked::Not { why, held } => (held, Some(why)),
        };
        // Of one that ended it is kept that there was one: it may be about to start anew.
        if now.is_some() {
            *held = now;
        }
        why
    }

    /// Whether there is a daemon, though it may just be started anew.
    pub fn daemon(&self) -> bool {
        self.held().is_some() || runs(&self.dir, self.owner)
    }

    /// Lets the daemon go on.
    pub fn end(&self) {
        self.held().take();
    }

    fn held(&self) -> MutexGuard<'_, Option<Held>> {
        self.held.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Whether a daemon listens.
pub fn runs(dir: &Path, owner: u32) -> bool {
    matches!(connect(dir, owner), Ok(Some(_)))
}

/// Connects to the daemon. `None` when there is none, or a killed one left its socket. An error
/// when the socket is not `owner`'s alone, or whoever listens is not `owner`.
fn connect(dir: &Path, owner: u32) -> io::Result<Option<UnixStream>> {
    let gone = |e: &io::Error| matches!(e.kind(), io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused);
    let path = dir.join(SOCKET);
    let meta = match fs::symlink_metadata(&path) {
        Err(e) if gone(&e) => return Ok(None),
        meta => meta?,
    };
    lease::folder(dir, owner)?;
    lease::check(&path, meta.file_type().is_socket(), &meta, owner)?;
    let stream = match UnixStream::connect(&path) {
        Err(e) if gone(&e) => return Ok(None),
        stream => stream?,
    };
    if system::peer_uid(&stream)? != owner {
        return Err(io::Error::other("another user's process listens on the daemon's socket"));
    }
    Ok(Some(stream))
}
