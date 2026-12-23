//! Which Mac this is, for the header: its model identifier and chip; whether anemo runs as
//! root (writes to the SMC need it); who is at the other end of a socket, and what comes from there;
//! the flags of a file; whether another fan app
//! runs; whether a process still does; which boot this is; how long it is since then.
#![allow(unsafe_code)]

use std::ffi::{CString, c_char, c_void};
use std::io;
#[cfg(any(test, feature = "test-util"))]
use std::os::fd::BorrowedFd;
use std::os::fd::{AsRawFd as _, FromRawFd as _, OwnedFd};
use std::os::unix::ffi::OsStrExt as _;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::process::Command;
use std::time::Duration;

unsafe extern "C" {
    fn geteuid() -> u32;
    fn getpeereid(socket: i32, uid: *mut u32, gid: *mut u32) -> i32;
    fn kill(pid: i32, signal: i32) -> i32;
    fn clock_gettime(clock: i32, time: *mut Timespec) -> i32;
    fn recvmsg(socket: i32, message: *mut MsgHdr, flags: i32) -> isize;
    #[cfg(any(test, feature = "test-util"))]
    fn sendmsg(socket: i32, message: *const MsgHdr, flags: i32) -> isize;
    fn lchflags(path: *const c_char, flags: u32) -> i32;
}

/// The C `struct iovec`.
#[repr(C)]
struct IoVec {
    base: *mut c_void,
    len: usize,
}

/// The C `struct msghdr` of macOS.
#[repr(C)]
struct MsgHdr {
    name: *mut c_void,
    name_len: u32,
    parts: *mut IoVec,
    part_count: i32,
    control: *mut c_void,
    control_len: u32,
    flags: i32,
}

/// `SOL_SOCKET`, `SCM_RIGHTS` and `MSG_CTRUNC` on macOS.
const SOL_SOCKET: u32 = 0xffff;
const SCM_RIGHTS: u32 = 1;
const MSG_CTRUNC: i32 = 0x20;
/// The words of a `struct cmsghdr`: its length in bytes with what follows, the level, the type.
const CMSG_WORDS: usize = 3;

/// The C `struct timespec`.
#[repr(C)]
#[derive(Default)]
struct Timespec {
    secs: i64,
    nanos: i64,
}

/// `CLOCK_MONOTONIC_RAW` on macOS.
const CLOCK_MONOTONIC_RAW: i32 = 4;

/// The time since the Mac started, however long it slept in between. Unlike the wall clock nobody
/// sets it, and unlike `Instant` it goes on in sleep.
pub fn since_boot() -> Duration {
    let mut time = Timespec::default();
    // SAFETY: the pointer is to a timespec that outlives the call. It cannot fail for a clock that
    // is there.
    unsafe { clock_gettime(CLOCK_MONOTONIC_RAW, &mut time) };
    Duration::new(time.secs.unsigned_abs(), time.nanos.unsigned_abs() as u32)
}

/// Whether this process runs as root, which writes to the SMC need.
pub fn is_root() -> bool {
    // SAFETY: geteuid has no preconditions and cannot fail.
    unsafe { geteuid() == 0 }
}

/// The user the process at the other end of a connected socket runs as, as the kernel knows it.
pub fn peer_uid(socket: &UnixStream) -> io::Result<u32> {
    let (mut uid, mut gid) = (0, 0);
    // SAFETY: the socket is open for as long as it is borrowed, and both pointers are to values
    // that outlive the call.
    if unsafe { getpeereid(socket.as_raw_fd(), &mut uid, &mut gid) } == 0 {
        Ok(uid)
    } else {
        Err(io::Error::last_os_error())
    }
}

/// Reads from a connected socket as `read` does, and closes every file descriptor that was sent
/// along. Whether there were any. `read` itself would leave them open in this process, with nobody
/// told, for the other end to pile up.
pub fn receive(socket: &UnixStream, bytes: &mut [u8]) -> io::Result<(usize, bool)> {
    // Far more than the 254 descriptors that macOS takes in one message. The kernel lets those
    // that do not fit leak, so the size matters. Words, as that is how what is in it is aligned.
    let mut control = [0u32; 2048];
    let mut part = IoVec { base: bytes.as_mut_ptr().cast(), len: bytes.len() };
    let mut message = MsgHdr {
        name: std::ptr::null_mut(),
        name_len: 0,
        parts: &mut part,
        part_count: 1,
        control: control.as_mut_ptr().cast(),
        control_len: size_of_val(&control) as u32,
        flags: 0,
    };
    // SAFETY: the socket is open for as long as it is borrowed, and every pointer is to a value
    // that outlives the call, with its true size.
    let read = unsafe { recvmsg(socket.as_raw_fd(), &mut message, 0) };
    let Ok(read) = usize::try_from(read) else { return Err(io::Error::last_os_error()) };
    let mut passed = message.flags & MSG_CTRUNC != 0;
    let mut left = &control[..(message.control_len as usize / 4).min(control.len())];
    while let [len, level, kind, ..] = *left {
        let words = (len as usize).div_ceil(4).clamp(CMSG_WORDS, left.len());
        if (level, kind) == (SOL_SOCKET, SCM_RIGHTS) {
            passed = true;
            for fd in left[CMSG_WORDS..words].iter().map(|fd| *fd as i32).filter(|fd| *fd >= 0) {
                // SAFETY: the kernel has just opened it for this process, and nobody else knows it.
                drop(unsafe { OwnedFd::from_raw_fd(fd) });
            }
        }
        left = &left[words..];
    }
    Ok((read, passed))
}

/// Writes to a connected socket and sends these file descriptors along, for a test of [`receive`].
#[cfg(any(test, feature = "test-util"))]
pub fn send_along(socket: &UnixStream, bytes: &[u8], fds: &[BorrowedFd<'_>]) -> io::Result<usize> {
    let mut control = vec![((CMSG_WORDS + fds.len()) * 4) as u32, SOL_SOCKET, SCM_RIGHTS];
    control.extend(fds.iter().map(|fd| fd.as_raw_fd() as u32));
    let mut part = IoVec { base: bytes.as_ptr().cast_mut().cast(), len: bytes.len() };
    let message = MsgHdr {
        name: std::ptr::null_mut(),
        name_len: 0,
        parts: &mut part,
        part_count: 1,
        control: control.as_mut_ptr().cast(),
        control_len: (control.len() * 4) as u32,
        flags: 0,
    };
    // SAFETY: the descriptors are open for as long as they are borrowed, and every pointer is to a
    // value that outlives the call, with its true size. The bytes are only read.
    let sent = unsafe { sendmsg(socket.as_raw_fd(), &message, 0) };
    usize::try_from(sent).map_err(|_| io::Error::last_os_error())
}

/// Sets the flags of a file (`chflags`), not of what a link leads to. 0 clears them, among them the
/// one with which its owner keeps even root from removing it.
pub fn set_flags(path: &Path, flags: u32) -> io::Result<()> {
    let path = CString::new(path.as_os_str().as_bytes())?;
    // SAFETY: the pointer is to a string with its end, which outlives the call.
    if unsafe { lchflags(path.as_ptr(), flags) } == 0 { Ok(()) } else { Err(io::Error::last_os_error()) }
}

/// The processes of exactly this name that run as root, other than this one (`pgrep -x -u 0`).
/// `None` when pgrep cannot tell.
pub fn root_others_named(name: &str) -> Option<Vec<u32>> {
    let out = Command::new("/usr/bin/pgrep").args(["-x", "-u", "0", name]).output().ok()?;
    let me = std::process::id();
    let pids = String::from_utf8_lossy(&out.stdout).lines().filter_map(|l| l.trim().parse().ok()).collect::<Vec<_>>();
    // 1 is "no such process".
    matches!(out.status.code(), Some(0 | 1)).then(|| pids.into_iter().filter(|pid| *pid != me).collect())
}

/// Whether a process has this pid now, be it the one that had it before or not. It starts none, and
/// sends no signal.
pub fn is_alive(pid: u32) -> bool {
    // 0 and below would mean groups of processes.
    let Some(pid) = i32::try_from(pid).ok().filter(|pid| *pid > 0) else { return false };
    // SAFETY: kill has no preconditions, and signal 0 only asks whether the process is there.
    let there = unsafe { kill(pid, 0) } == 0;
    // Root's processes may not be signalled by others (EPERM), but are there.
    there || io::Error::last_os_error().kind() == io::ErrorKind::PermissionDenied
}

/// Whether a process of exactly this name runs (`pgrep -x`). `None` when pgrep cannot tell.
pub fn running(name: &str) -> Option<bool> {
    let out = Command::new("/usr/bin/pgrep").args(["-x", name]).output().ok()?;
    match out.status.code() {
        Some(0) => Some(true),
        Some(1) => Some(false),
        _ => None,
    }
}

/// What names this boot of the Mac and no other (`kern.bootsessionuuid`).
pub fn boot_session() -> Option<String> {
    sysctl("kern.bootsessionuuid")
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Machine {
    /// `hw.model`, e.g. `Mac15,7`.
    pub model: Option<String>,
    /// `machdep.cpu.brand_string`, e.g. `Apple M3 Pro`.
    pub chip: Option<String>,
}

impl Machine {
    pub fn detect() -> Machine {
        Machine { model: sysctl("hw.model"), chip: sysctl("machdep.cpu.brand_string") }
    }
}

fn sysctl(name: &str) -> Option<String> {
    let out = Command::new("/usr/sbin/sysctl").args(["-n", name]).output().ok()?;
    let text = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    (out.status.success() && !text.is_empty()).then_some(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_processes_of_root_are_named() {
        // The log daemon runs as root on every Mac; a child of this test does not, unless it does.
        assert!(!root_others_named("logd").unwrap().is_empty());
        assert_eq!(root_others_named("no-such-process"), Some(vec![]));
        assert_eq!(root_others_named("("), None, "not a pattern: pgrep fails");
        let mut child = Command::new("/bin/sleep").arg("30").spawn().unwrap();
        let listed = root_others_named("sleep").unwrap().contains(&child.id());
        child.kill().unwrap();
        child.wait().unwrap();
        assert_eq!(listed, is_root());
    }

    #[test]
    fn a_process_is_alive_until_it_ends_whoever_runs_it() {
        assert!(is_alive(std::process::id()));
        assert!(is_alive(1), "launchd is root's, and there");
        let mut child = Command::new("/bin/sleep").arg("30").spawn().unwrap();
        let ran = is_alive(child.id());
        child.kill().unwrap();
        child.wait().unwrap();
        assert!(ran);
        assert!(!is_alive(child.id()));
        assert!(!is_alive(0) && !is_alive(u32::MAX));
    }

    #[test]
    fn the_time_since_the_start_goes_on() {
        let before = since_boot();
        std::thread::sleep(Duration::from_millis(20));
        let passed = since_boot() - before;
        assert!(before > Duration::ZERO && passed >= Duration::from_millis(20), "{passed:?}");
    }

    #[test]
    fn the_other_end_of_a_socket_is_known() {
        let (one, _other) = UnixStream::pair().unwrap();
        // SAFETY: geteuid has no preconditions and cannot fail.
        assert_eq!(peer_uid(&one).unwrap(), unsafe { geteuid() });
    }
}
