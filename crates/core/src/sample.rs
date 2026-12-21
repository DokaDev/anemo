//! Sampling: the sensors and fans found once at start, then read together as a [`Snapshot`].
//! Some core and GPU sensors hold a fixed value while their cluster idles, and some keys of the
//! other group are constants: a value held exactly for [`STALE_AFTER`] marks such a sensor
//! stale, which leaves its group's figures. The SSD and the battery are exempt (see
//! `Group::can_go_stale`).

#[cfg(test)]
mod tests;

use std::time::{Duration, Instant};

use crate::fan::{FTST, FanMode, FanReading};
use crate::sensor::{self, Group};
use crate::smc::{Key, KeyInfo, SmcError, SmcIo};
use crate::value;

/// How long a sensor may read exactly the same value before it counts as stale.
pub const STALE_AFTER: Duration = Duration::from_secs(30);

const CPU: [Group; 2] = [Group::CpuPerformance, Group::CpuEfficiency];
const FNUM: Key = Key::from_static("FNum");
/// More fans than this is not a Mac: a misread `FNum`. Fan keys go up to `F9..` anyway.
const MAX_FANS: u8 = 10;
/// How many times to read `FNum` before giving up.
const FNUM_TRIES: u32 = 3;

/// A temperature sensor found on this Mac.
struct SensorDef {
    key: Key,
    group: Group,
    info: KeyInfo,
}

/// A key of a fan, with its info.
type Field = Option<(Key, KeyInfo)>;

struct FanDef {
    index: u8,
    actual: Field,
    target: Field,
    mode: Field,
    min: Option<f64>,
    max: Option<f64>,
}

/// The value a sensor holds and since when.
#[derive(Clone, Copy)]
struct Held {
    value: f64,
    since: Instant,
}

pub struct Sampler<S> {
    smc: S,
    fans: Vec<FanDef>,
    sensors: Vec<SensorDef>,
    held: Vec<Option<Held>>,
    /// This Mac has CPU sensors, whether they read or not.
    has_cpu: bool,
    ftst: Field,
}

impl<S: SmcIo> Sampler<S> {
    /// Finds the fans and every temperature sensor (see `sensor::classify`) the SMC has. A
    /// sensor key that cannot be read is skipped, and so is a fan whose speed (`F{n}Ac`) does
    /// not answer. Failing to list the keys, or to read the number of fans after a few tries, is
    /// an error: a fan monitor that silently shows no fans would mislead.
    pub fn discover(smc: S) -> Result<Sampler<S>, SmcError> {
        let count = smc.key_count()?;
        let mut sensors = Vec::new();
        let mut has_cpu = false;
        for index in 0..count {
            let Ok(key) = smc.key_at(index) else { continue };
            let Some(group) = sensor::classify(key) else { continue };
            let info = smc.key_info(key);
            // One the SMC does not tell about now is a sensor all the same.
            has_cpu |= CPU.contains(&group) && info.as_ref().map_or(true, |i| value::is_numeric(i.ty, i.size));
            if let Ok(info) = info
                && value::is_numeric(info.ty, info.size)
            {
                sensors.push(SensorDef { key, group, info });
            }
        }
        sensors.sort_by_key(|s| (s.group, s.key));
        let fans = (0..fan_count(&smc)?).map(|n| FanDef::find(&smc, n)).filter(|f| f.actual.is_some()).collect();
        let held = sensors.iter().map(|_| None).collect();
        let ftst = smc.key_info(FTST).ok().map(|info| (FTST, info));
        Ok(Sampler { smc, fans, sensors, held, has_cpu, ftst })
    }

    /// The SMC it reads, for whoever also writes to it on the same thread.
    pub fn smc(&self) -> &S {
        &self.smc
    }

    /// Reads the fans alone: for showing a request's effect at once, between samples.
    pub fn read_fans(&self) -> Vec<FanReading> {
        self.fans.iter().map(|fan| fan.read(&self.smc)).collect()
    }

    /// Reads every fan and sensor once. `now` is when, for staleness.
    pub fn sample(&mut self, now: Instant) -> Snapshot {
        let fans = self.fans.iter().map(|fan| fan.read(&self.smc)).collect();
        let mut sensors = Vec::with_capacity(self.sensors.len());
        for (def, held) in self.sensors.iter().zip(self.held.iter_mut()) {
            let celsius = self
                .smc
                .read_with(def.key, def.info)
                .ok()
                .and_then(|b| value::decode(def.info.ty, &b))
                .filter(|c| sensor::plausible(*c));
            // A missing or implausible reading neither starts nor ends a hold.
            if let Some(c) = celsius {
                match held {
                    Some(h) if h.value == c => {}
                    _ => *held = Some(Held { value: c, since: now }),
                }
            }
            let held_for = match (celsius, *held) {
                (Some(_), Some(h)) => now.saturating_duration_since(h.since),
                _ => Duration::ZERO,
            };
            let stale = def.group.can_go_stale() && held_for >= STALE_AFTER;
            sensors.push(SensorReading { key: def.key, group: def.group, celsius, stale });
        }
        let cpu = sensors.iter().any(|s| CPU.contains(&s.group) && s.celsius.is_some());
        let unlocked = read_number(&self.smc, self.ftst) == Some(1.0);
        Snapshot { fans, sensors, cpu_lost: self.has_cpu && !cpu, unlocked }
    }
}

/// The number of fans (`FNum`): 0 when the key does not exist, at most [`MAX_FANS`].
pub fn fan_count<S: SmcIo>(smc: &S) -> Result<u8, SmcError> {
    let mut tries = 0;
    loop {
        tries += 1;
        match smc.read(FNUM) {
            Ok((info, bytes)) => {
                return Ok(value::decode(info.ty, &bytes).map_or(0, |n| n.clamp(0.0, f64::from(MAX_FANS)) as u8));
            }
            Err(e) if e.is_missing_key() => return Ok(0),
            Err(e) if tries >= FNUM_TRIES => return Err(e),
            Err(_) => {}
        }
    }
}

impl FanDef {
    fn find<S: SmcIo>(smc: &S, index: u8) -> FanDef {
        let field = |name: &str| {
            let key = Key::fan(index, name)?;
            smc.key_info(key).ok().map(|info| (key, info))
        };
        let number = |name: &str| read_number(smc, field(name));
        FanDef {
            index,
            actual: field("Ac"),
            target: field("Tg"),
            mode: field("Md"),
            min: number("Mn"),
            max: number("Mx"),
        }
    }

    fn read<S: SmcIo>(&self, smc: &S) -> FanReading {
        FanReading {
            index: self.index,
            actual: read_number(smc, self.actual),
            target: read_number(smc, self.target),
            min: self.min,
            max: self.max,
            mode: read_number(smc, self.mode).map(|m| FanMode::from_raw(m as u8)),
        }
    }
}

fn read_number<S: SmcIo>(smc: &S, field: Field) -> Option<f64> {
    let (key, info) = field?;
    value::decode(info.ty, &smc.read_with(key, info).ok()?)
}

/// Every fan and sensor at one moment.
#[derive(Clone, Debug, PartialEq)]
pub struct Snapshot {
    pub fans: Vec<FanReading>,
    /// In group order, then by key.
    pub sensors: Vec<SensorReading>,
    /// This Mac has CPU sensors, and none reads a temperature.
    pub cpu_lost: bool,
    /// `Ftst` is set: the system runs no fan, and one that nobody holds stays at its minimum.
    pub unlocked: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SensorReading {
    pub key: Key,
    pub group: Group,
    /// `None` when unreadable or not a plausible temperature.
    pub celsius: Option<f64>,
    /// It has read exactly this value for [`STALE_AFTER`] or longer, in a group where that
    /// means it stopped reporting.
    pub stale: bool,
}

impl SensorReading {
    /// The temperature, when it is one and is not stale.
    pub(crate) fn live(&self) -> Option<f64> {
        if self.stale { None } else { self.celsius }
    }
}

/// A group's figures over its live sensors.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GroupSummary {
    pub group: Group,
    pub max: Option<f64>,
    /// The sensor that reads `max`.
    pub hottest: Option<Key>,
    pub avg: Option<f64>,
    /// Sensors with a live reading, of `total` in the group.
    pub live: usize,
    pub total: usize,
}

impl Snapshot {
    /// The hottest CPU or GPU sensor, which fans are controlled by. A parked (stale) sensor still
    /// reads a temperature, so it counts here, unlike in the group figures.
    ///
    /// `None` when none reads, and when it has CPU sensors but none of them does: what is left, the
    /// GPU's, may be cool while the CPU is not. A Mac without CPU sensors goes by its GPU's. The
    /// GPU's stopping is not the same: it can be off while the CPU never is, and then its heat is
    /// not missed.
    pub fn hottest(&self) -> Option<f64> {
        if self.cpu_lost { None } else { self.hottest_that_reads() }
    }

    /// The hottest CPU or GPU sensor of those that read, even when none of the CPU's does: enough to
    /// know that it is hot, not that it is cool.
    pub(crate) fn hottest_that_reads(&self) -> Option<f64> {
        let watched = |s: &&SensorReading| CPU.contains(&s.group) || s.group == Group::Gpu;
        self.sensors.iter().filter(watched).filter_map(|s| s.celsius).reduce(f64::max)
    }

    /// The groups that have sensors, in order.
    pub fn groups(&self) -> Vec<Group> {
        let mut groups: Vec<Group> = self.sensors.iter().map(|s| s.group).collect();
        groups.dedup();
        groups
    }

    pub fn summary(&self, group: Group) -> GroupSummary {
        let mut summary = GroupSummary { group, max: None, hottest: None, avg: None, live: 0, total: 0 };
        let mut sum = 0.0;
        for s in self.sensors.iter().filter(|s| s.group == group) {
            summary.total += 1;
            let Some(c) = s.live() else { continue };
            summary.live += 1;
            sum += c;
            if summary.max.is_none_or(|m| c > m) {
                summary.max = Some(c);
                summary.hottest = Some(s.key);
            }
        }
        if summary.live > 0 {
            summary.avg = Some(sum / summary.live as f64);
        }
        summary
    }
}
