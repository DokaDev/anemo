//! Temperature sensors: which SMC keys are temperatures, and which part of the Mac each belongs
//! to. Key names differ between chips, and even between machines with one chip, so the sensors
//! are found at run time (`sample::Sampler::discover`) and grouped by their prefix, never by a
//! fixed list.

#[cfg(test)]
mod tests;

use crate::smc::Key;

/// A part of the Mac that temperature sensors belong to, in the order the TUI shows them.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Group {
    /// The CPU's performance cores (`Tp*`).
    CpuPerformance,
    /// The CPU's efficiency cores (`Te*`).
    CpuEfficiency,
    /// The GPU (`Tg*`).
    Gpu,
    /// The SSD's NAND (`TH*`).
    Storage,
    /// The battery (`TB*`, and `TG*`, its gas gauge).
    Battery,
    /// Everything else: the die, airflow, ambient, Wi-Fi, the charger, ...
    Other,
}

impl Group {
    pub const ALL: [Group; 6] =
        [Group::CpuPerformance, Group::CpuEfficiency, Group::Gpu, Group::Storage, Group::Battery, Group::Other];

    /// Whether a value held for long means the sensor stopped reporting. Core and GPU sensors
    /// park at a fixed value while their cluster idles, and some keys of the other group are
    /// constants. The SSD and the battery move in whole or tenth degrees and truly hold for
    /// minutes, so a steady value there is a reading.
    pub(crate) fn can_go_stale(self) -> bool {
        !matches!(self, Group::Storage | Group::Battery)
    }
}

/// The group of a temperature key, or `None` when the key is not a temperature anemo shows:
/// not a `T` key, or a `Tz*` placeholder, which always reads 0.
pub(crate) fn classify(key: Key) -> Option<Group> {
    let [t, kind, ..] = key.bytes();
    if t != b'T' {
        return None;
    }
    Some(match kind {
        b'p' => Group::CpuPerformance,
        b'e' => Group::CpuEfficiency,
        b'g' => Group::Gpu,
        b'H' => Group::Storage,
        b'B' | b'G' => Group::Battery,
        b'z' => return None,
        _ => Group::Other,
    })
}

/// Whether a reading in °C is a temperature. Unused slots and sentinels read outside this range
/// (0, -3.1, -5.3, ...). A constant inside it (`Tf21` reads +5.3 on an M3 Pro) passes, and is
/// marked stale once it has held for `sample::STALE_AFTER`.
pub(crate) fn plausible(celsius: f64) -> bool {
    (5.0..130.0).contains(&celsius)
}
