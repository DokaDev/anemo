//! Which Mac this is, for the header: its model identifier and chip; whether anemo runs as
//! root (writes to the SMC need it); whether another fan app runs; which boot this is.
#![allow(unsafe_code)]

use std::process::Command;

unsafe extern "C" {
    fn geteuid() -> u32;
}

/// Whether this process runs as root, which writes to the SMC need.
pub fn is_root() -> bool {
    // SAFETY: geteuid has no preconditions and cannot fail.
    unsafe { geteuid() == 0 }
}

/// The processes of exactly this name other than this one (`pgrep -x`).
pub fn others_named(name: &str) -> Vec<u32> {
    let Ok(out) = Command::new("/usr/bin/pgrep").args(["-x", name]).output() else { return Vec::new() };
    let me = std::process::id();
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|l| l.trim().parse().ok())
        .filter(|pid| *pid != me)
        .collect()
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
