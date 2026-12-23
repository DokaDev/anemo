//! The socket over which windows of anemo see and change how the daemon runs the fans: what is
//! said over it (`wire`), the daemon's end (`server`) and a window's (`client`).
//!
//! It is beside the lease, in a folder that only root can write. Two may control the fans: root,
//! and the user who installed the daemon, whose socket it is. The kernel lets nobody else connect,
//! and is asked again, at every connection, who is at the other end. A window makes as sure that
//! it is root it talks to.

pub mod client;
pub mod server;
pub mod wire;

#[cfg(test)]
mod tests;

use std::io::{self, Write as _};
use std::os::unix::net::UnixStream;
use std::time::{Duration, Instant};

use anemo_core::system;

use crate::config::Curves;
use crate::settings::Settings;
use wire::{Refusal, Request};

/// The socket's name in the lease's folder.
pub const SOCKET: &str = "anemo.sock";
/// How long a line may take once it has begun, a hello from the start, and one's own to be taken.
const LINE_WITHIN: Duration = Duration::from_secs(2);

/// A line goes in pieces of so many bytes. On macOS a write waits this long anew for each byte that
/// is taken, so a single one could be drawn out for hours: the time is looked at between them.
const PIECE: usize = 64;
const PIECE_WITHIN: Duration = Duration::from_millis(10);

/// The settings with the request in them, for the daemon to write and then follow, or why it is
/// refused. The Mac has the fans below `count`: curves for others are left out. `now` is in seconds
/// since 1970.
///
/// The daemon calls this with the settings as they are at that moment: only so does no edit of a
/// curve write over one that came before it.
pub fn apply(settings: &Settings, request: &Request, count: u8, now: u64) -> Result<Settings, Refusal> {
    match request {
        Request::Set { fan, .. } if *fan >= count => Err(Refusal::NoSuchFan),
        Request::Set { edit: Some(edit), .. } if edit.seen != settings.revision() => Err(Refusal::Changed),
        Request::Set { fan, setting, edit } => {
            let curve = edit.as_ref().map(|edit| edit.curve.clone());
            settings.with_fan(*fan, *setting, curve, now).ok_or(Refusal::NoSuchFan)
        }
        Request::AllMac => Ok(settings.with_all_mac(now)),
        Request::Import(curves) => {
            let there = curves.fans.range(..count).map(|(index, fan)| (*index, fan.clone())).collect();
            Ok(settings.with_curves(&Curves { fans: there }, now))
        }
    }
}

/// The lines that come over a connection. It holds no more than one of `max` bytes and a little.
struct Lines {
    stream: UnixStream,
    held: Vec<u8>,
    max: usize,
}

impl Lines {
    fn new(stream: UnixStream, max: usize) -> Lines {
        Lines { stream, held: Vec::new(), max }
    }

    /// The next line, without its end. `None` when the other side closes before one is whole. It
    /// is waited for without end, or `within` that time; once begun it must be whole within
    /// [`LINE_WITHIN`] all the same. An error when it is not there in time
    /// ([`io::ErrorKind::TimedOut`]), or too long or with file descriptors sent along
    /// ([`io::ErrorKind::InvalidData`]), after which there are no more lines to be had.
    fn next(&mut self, within: Option<Duration>) -> io::Result<Option<Vec<u8>>> {
        let start = Instant::now();
        let mut until = within.map(|within| start + within);
        let mut begun = false;
        let mut looked = 0;
        loop {
            if let Some(end) = self.held[looked..].iter().position(|byte| *byte == b'\n') {
                let rest = self.held.split_off(looked + end + 1);
                let mut line = std::mem::replace(&mut self.held, rest);
                line.pop();
                return if line.len() > self.max { Err(io::ErrorKind::InvalidData.into()) } else { Ok(Some(line)) };
            }
            looked = self.held.len();
            if looked > self.max {
                return Err(io::ErrorKind::InvalidData.into());
            }
            if looked > 0 && !begun {
                begun = true;
                let whole = Instant::now() + LINE_WITHIN;
                until = Some(until.map_or(whole, |until| until.min(whole)));
            }
            let left = until.map(|until| until.saturating_duration_since(Instant::now()));
            if left.is_some_and(|left| left.is_zero()) {
                return Err(io::ErrorKind::TimedOut.into());
            }
            // On macOS this fails once the other end is closed, though what it sent is still there.
            let _ = self.stream.set_read_timeout(left);
            let mut some = [0; 1024];
            match system::receive(&self.stream, &mut some) {
                Ok((_, true)) => return Err(io::ErrorKind::InvalidData.into()),
                Ok((0, _)) => return Ok(None),
                Ok((n, _)) => self.held.extend_from_slice(&some[..n]),
                Err(e) if matches!(e.kind(), io::ErrorKind::Interrupted | io::ErrorKind::WouldBlock) => {}
                Err(e) => return Err(e),
            }
        }
    }
}

/// Sends a line, whole `within` that time, however slowly the other side takes it. After an error
/// the connection is of no more use: part of it may have gone.
fn send(mut stream: &UnixStream, line: &str, within: Duration) -> io::Result<()> {
    let until = Instant::now() + within;
    stream.set_write_timeout(Some(PIECE_WITHIN))?;
    let line = format!("{line}\n");
    let mut left = line.as_bytes();
    while !left.is_empty() {
        if Instant::now() >= until {
            return Err(io::ErrorKind::TimedOut.into());
        }
        match stream.write(&left[..left.len().min(PIECE)]) {
            Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
            Ok(n) => left = &left[n..],
            Err(e) if matches!(e.kind(), io::ErrorKind::Interrupted | io::ErrorKind::WouldBlock) => {}
            Err(e) => return Err(e),
        }
    }
    Ok(())
}
