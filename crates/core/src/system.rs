//! Which Mac this is, for the header: its model identifier and chip.

use std::process::Command;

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
