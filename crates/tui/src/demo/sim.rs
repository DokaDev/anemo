//! The simulated SMC: the keys of an M3 Pro with two fans, temperatures that rise and fall with a
//! load that repeats every minute, and fans that answer writes as that machine was measured to
//! answer them. The heat figures are made to look alive on screen and model no real Mac.
//!
//! What was measured, and is copied here. While `Ftst` is clear the system is in one of two ways:
//! - cool, its fans rest: it holds them (mode 3, target 0), they stand, and a mode write is
//!   refused until an unlock;
//! - warm, it runs them (mode 0, from their minimum up): a mode write is taken at once, and a fan
//!   nobody holds stays the system's;
//! - cooling, it rests them again, held ones too: the targets read 0, and [`RESTING`] later the
//!   mode 3.
//!
//! The temperatures it goes between the two at are the demo's own. With `Ftst` set:
//! - [`SETTLE`] after it the fans' mode reads 0, and they turn at their minimum;
//! - a mode write is refused (0x82) until [`UNLOCK`] after it (7.5 to 11.4 s were seen);
//! - [`SETTLE`] after `Ftst` is cleared the system takes the fans back, and a mode write made in
//!   between succeeds and is undone.
//!
//! The Mac is in its folder, not in a process, as the SMC is: `smc.state` has all of it as of the
//! last write, and whoever reads works out from there how it stands by now, all to the same end. So
//! every anemo with the same folder has the same fans, and one started after another was killed
//! finds them as they were left. Every write goes to `smc.log` too, with the pid that made it. A
//! file `sag` there does what is feared and was not seen: each held fan keeps mode 1 and its target
//! goes to 0.

#[cfg(test)]
mod tests;

use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};
use std::time::Duration;

use anemo_core::smc::fake::FakeSmc;
use anemo_core::smc::{Key, KeyInfo, SmcError, SmcIo};
use serde::{Deserialize, Serialize};

const SETTLE: Duration = Duration::from_millis(2100);
const UNLOCK: Duration = Duration::from_secs(8);
const RESTING: Duration = Duration::from_secs(1);
/// The hottest CPU or GPU sensor at which the system starts its fans, and under which it rests them.
const WARM: f32 = 85.0;
const COOL: f32 = 65.0;
/// The result byte of a write to a fan the system keeps to itself.
const LOCKED: u8 = 0x82;
/// The result byte of a write this simulation does not take.
const REFUSED: u8 = 0x85;

/// The fans' lowest and highest speeds.
const RANGES: [(f32, f32); 2] = [(1350.0, 5349.0), (1458.0, 5777.0)];
/// How fast a fan speeds up or slows down, rpm a second.
const SLEW: f32 = 600.0;
/// The step the simulation moves in.
const STEP: Duration = Duration::from_millis(100);
/// The load starts over this often.
const ROUND: u64 = 60;
/// How much of a time nobody looked is worked out: by then nothing is left of what was before.
const SETTLED: Duration = Duration::from_secs(10 * ROUND);
const AMBIENT: f32 = 35.0;

/// A sensor: its key, its own offset, how much the load heats it, how much the fans cool it, and
/// how slowly it follows, in seconds.
struct Sensor(&'static str, f32, f32, f32, f32);

const SENSORS: [Sensor; 10] = [
    Sensor("Tp0a", -5.0, 58.0, 14.0, 8.0),
    Sensor("Tp0b", -2.0, 60.0, 14.0, 8.0),
    Sensor("Tp0c", 1.0, 61.0, 14.0, 8.0),
    Sensor("Te05", -3.0, 46.0, 10.0, 8.0),
    Sensor("Te0H", -6.0, 45.0, 10.0, 8.0),
    Sensor("Tg0U", -4.0, 44.0, 10.0, 12.0),
    Sensor("Tg0V", 0.0, 46.0, 10.0, 12.0),
    Sensor("TH0x", 1.0, 9.0, 3.0, 60.0),
    Sensor("TB0T", -3.0, 4.0, 1.0, 120.0),
    Sensor("TaLP", 6.0, 18.0, 8.0, 30.0),
];

/// How many sensors of each group a real M3 Pro has: the key's second letter, how many, the sensor
/// of [`SENSORS`] they go by, and how far below it the coolest of them reads. They only fill the
/// sensors page: none reads hotter than the one it goes by, so the guard and the curves see the
/// same Mac.
const MORE: [(&str, usize, usize, f32); 13] = [
    ("p", 48, 1, 9.0),
    ("e", 13, 3, 6.0),
    ("g", 18, 6, 8.0),
    ("H", 3, 7, 4.0),
    ("B", 9, 8, 3.0),
    ("a", 22, 9, 16.0),
    ("s", 24, 9, 18.0),
    ("m", 22, 9, 14.0),
    ("c", 18, 9, 12.0),
    ("w", 12, 9, 20.0),
    ("D", 20, 9, 15.0),
    ("M", 16, 9, 17.0),
    ("V", 18, 9, 13.0),
];
/// What the last part of a key is made of.
const LETTERS: &[u8] = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";

/// One of the sensors of [`MORE`].
struct Extra {
    by: usize,
    below: f32,
    phase: f32,
}

/// The keys of the sensors of [`MORE`], beside those `keys` has already, up to each count.
fn fill(keys: &FakeSmc) -> BTreeMap<Key, Extra> {
    let have: Vec<String> =
        (0..keys.key_count().unwrap_or(0)).filter_map(|i| keys.key_at(i).ok()).map(|k| k.to_string()).collect();
    let mut extras = BTreeMap::new();
    for (kind, count, by, below) in MORE {
        let prefix = format!("T{kind}");
        // The battery's gas gauge is `TG*`, and counts with it.
        let had = have.iter().filter(|k| k.starts_with(&prefix) || kind == "B" && k.starts_with("TG")).count();
        let names = (0..LETTERS.len() * LETTERS.len())
            .map(|i| {
                let (a, b) = (LETTERS[i / LETTERS.len()], LETTERS[i % LETTERS.len()]);
                format!("{prefix}{}{}", char::from(a), char::from(b))
            })
            .filter(|name| !have.contains(name));
        for (n, name) in names.take(count.saturating_sub(had)).enumerate() {
            // Spread over the range, in no order.
            let extra = Extra { by, below: below * ((n * 7 % 11) as f32 / 10.0), phase: n as f32 * 1.3 };
            keys.set_flt(&name, 40.0);
            extras.extend(Key::parse(&name).map(|key| (key, extra)));
        }
    }
    extras
}

/// The time, the same for every process.
pub type Clock = Box<dyn Fn() -> Duration + Send + Sync>;

pub struct Sim {
    /// The keys as they read.
    keys: FakeSmc,
    /// Those of them whose value is worked out as they are read.
    extras: BTreeMap<Key, Extra>,
    clock: Clock,
    log: PathBuf,
    state: PathBuf,
    /// Locked for as long as the Mac is changed.
    lock: PathBuf,
    sag: PathBuf,
    seen: Mutex<Seen>,
}

/// The Mac as this process knows it.
struct Seen {
    /// What `smc.state` held when it was read last.
    text: String,
    /// That, brought up to the clock.
    mac: Mac,
}

#[derive(Clone, Copy, Serialize, Deserialize)]
struct Fan {
    mode: u8,
    target: f32,
    rpm: f32,
}

#[derive(Serialize, Deserialize)]
struct Mac {
    /// The time by the clock when the simulation began.
    began: Duration,
    fans: [Fan; 2],
    ftst: u8,
    /// The system runs its fans.
    running: bool,
    /// When the mode reads 3, the system having put its targets to 0.
    resting_at: Option<Duration>,
    /// How far the simulation has come.
    now: Duration,
    /// While `Ftst` is set: when the fans' mode reads 0, and when a mode write is taken.
    unlock: Option<(Duration, Duration)>,
    /// When the system has its fans again, after `Ftst` was cleared or a fan handed back.
    reclaim_at: Option<Duration>,
    temperatures: [f32; SENSORS.len()],
}

impl Sim {
    /// The Mac of the folder `dir`: the one that is there, else a new one, at rest.
    pub fn open(dir: &Path, clock: Clock) -> io::Result<Sim> {
        let (state, lock) = (dir.join("smc.state"), dir.join("smc.lock"));
        let _lock = locked(&lock)?;
        let seen = match fs::read_to_string(&state) {
            Ok(text) => Seen { mac: Mac::from_text(&text)?, text },
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                let mac = Mac::new(clock());
                Seen { text: save(&state, &mac)?, mac }
            }
            Err(e) => return Err(e),
        };
        let keys = FakeSmc::m3_pro();
        // A sentinel of the fake's, which would show as a sensor that does not read.
        keys.remove("TaXX");
        let extras = fill(&keys);
        let (log, sag, seen) = (dir.join("smc.log"), dir.join("sag"), Mutex::new(seen));
        let sim = Sim { keys, extras, clock, log, state, lock, sag, seen };
        sim.note("open");
        Ok(sim)
    }

    fn note(&self, line: &str) {
        if let Ok(mut log) = OpenOptions::new().create(true).append(true).open(&self.log) {
            // In one write: lines of other processes may come at any time.
            let _ = log.write_all(format!("{} {line}\n", std::process::id()).as_bytes());
        }
    }

    /// The Mac brought up to the clock, whoever changed it last.
    fn run(&self) -> MutexGuard<'_, Seen> {
        let mut seen = self.seen.lock().unwrap_or_else(|e| e.into_inner());
        if self.sag.exists()
            && let Ok(_lock) = locked(&self.lock)
            && fs::remove_file(&self.sag).is_ok()
        {
            self.reload(&mut seen);
            for fan in seen.mac.fans.iter_mut().filter(|f| f.mode == 1) {
                fan.target = 0.0;
            }
            self.note("sag");
            self.save(&mut seen);
        }
        self.catch_up(&mut seen);
        self.show(&seen.mac);
        seen
    }

    /// Takes in what another process changed.
    fn reload(&self, seen: &mut Seen) {
        if let Ok(text) = fs::read_to_string(&self.state)
            && text != seen.text
            && let Ok(mac) = Mac::from_text(&text)
        {
            *seen = Seen { text, mac };
        }
    }

    fn catch_up(&self, seen: &mut Seen) {
        self.reload(seen);
        seen.mac.run_until((self.clock)().saturating_sub(seen.mac.began));
    }

    fn save(&self, seen: &mut Seen) {
        if let Ok(text) = save(&self.state, &seen.mac) {
            seen.text = text;
        }
    }

    /// Writes the keys.
    fn show(&self, mac: &Mac) {
        for (n, fan) in mac.fans.iter().enumerate() {
            self.keys.set_u8(&format!("F{n}Md"), fan.mode);
            self.keys.set_flt(&format!("F{n}Tg"), fan.target);
            self.keys.set_flt(&format!("F{n}Ac"), fan.rpm);
        }
        self.keys.set_u8("Ftst", mac.ftst);
        for (Sensor(key, ..), celsius) in SENSORS.iter().zip(mac.temperatures) {
            self.keys.set_flt(key, celsius);
        }
    }

    /// A write to a fan's mode or target, or to `Ftst`: the result byte when it is refused.
    fn set(&self, mac: &mut Mac, key: &str, bytes: &[u8]) -> Result<(), u8> {
        let now = mac.now;
        match (key.as_bytes(), bytes) {
            (b"Ftst", [1]) => {
                if mac.ftst == 0 {
                    (mac.ftst, mac.unlock, mac.reclaim_at) = (1, Some((now + SETTLE, now + UNLOCK)), None);
                    (mac.running, mac.resting_at) = (false, None);
                }
            }
            (b"Ftst", [0]) => {
                if mac.ftst == 1 {
                    (mac.ftst, mac.unlock, mac.reclaim_at) = (0, None, Some(now + SETTLE));
                }
            }
            ([b'F', n @ (b'0' | b'1'), b'M', b'd'], [mode]) => {
                let waiting = mac.unlock.is_some_and(|(_, taken)| now < taken);
                let locked = mac.ftst == 0;
                let running = mac.running;
                let fan = &mut mac.fans[usize::from(n - b'0')];
                match mode {
                    1 if fan.mode == 1 => {}
                    1 if waiting || locked && fan.mode == 3 => return Err(LOCKED),
                    1 => fan.mode = 1,
                    0 if fan.mode == 1 => {
                        fan.mode = 0;
                        // Cool, the system has it again in a moment.
                        if locked && !running {
                            mac.reclaim_at.get_or_insert(now + SETTLE);
                        }
                    }
                    0 => {}
                    _ => return Err(REFUSED),
                }
            }
            ([b'F', n @ (b'0' | b'1'), b'T', b'g'], &[a, b, c, d]) => {
                mac.fans[usize::from(n - b'0')].target = f32::from_le_bytes([a, b, c, d]);
            }
            _ => return Err(REFUSED),
        }
        Ok(())
    }
}

/// Has the file `path` to itself until it is dropped, or the process is gone.
fn locked(path: &Path) -> io::Result<File> {
    let file = OpenOptions::new().create(true).truncate(false).write(true).open(path)?;
    file.lock()?;
    Ok(file)
}

/// Puts the Mac in place of the file, and gives what that holds now. Only for who has the lock.
fn save(path: &Path, mac: &Mac) -> io::Result<String> {
    let text = mac.to_text()?;
    let partial = path.with_extension("partial");
    fs::write(&partial, &text)?;
    fs::rename(&partial, path)?;
    Ok(text)
}

impl Mac {
    fn new(began: Duration) -> Mac {
        let rest = Fan { mode: 3, target: 0.0, rpm: 0.0 };
        Mac {
            began,
            fans: [rest; 2],
            ftst: 0,
            running: false,
            resting_at: None,
            now: Duration::ZERO,
            unlock: None,
            reclaim_at: None,
            temperatures: SENSORS.map(|Sensor(_, offset, heat, ..)| AMBIENT + offset + heat * 0.4),
        }
    }

    /// `smc.state`: a line to read at a glance, `Ftst`, then mode and held target of each fan; and
    /// one with all of it.
    fn to_text(&self) -> io::Result<String> {
        // The system's own targets come and go; what matters after a kill is who holds a fan.
        let held = |f: &Fan| if f.mode == 1 { f.target } else { 0.0 };
        let [a, b] = &self.fans;
        let all = serde_json::to_string(self)?;
        Ok(format!("{} {} {} {} {}\n{all}\n", self.ftst, a.mode, held(a), b.mode, held(b)))
    }

    fn from_text(text: &str) -> io::Result<Mac> {
        Ok(serde_json::from_str(text.lines().nth(1).unwrap_or_default())?)
    }

    /// In whole steps, so that everyone comes to the same.
    fn run_until(&mut self, until: Duration) {
        let rounds = until.saturating_sub(self.now + SETTLED).as_secs() / ROUND;
        self.now += Duration::from_secs(rounds * ROUND);
        while self.now + STEP <= until {
            self.advance(STEP);
        }
    }

    fn advance(&mut self, step: Duration) {
        self.now += step;
        let dt = step.as_secs_f32();
        if self.unlock.is_some_and(|(reads_0, _)| self.now >= reads_0) {
            for (fan, (min, _)) in self.fans.iter_mut().zip(RANGES) {
                if fan.mode == 3 {
                    (fan.mode, fan.target) = (0, min);
                }
            }
        }
        let hottest = self.temperatures[..7].iter().fold(0.0f32, |a, &b| a.max(b));
        if self.reclaim_at.is_some_and(|at| self.now >= at) {
            self.reclaim_at = None;
            self.running = hottest >= WARM;
            for fan in &mut self.fans {
                (fan.mode, fan.target) = if self.running { (0, 0.0) } else { (3, 0.0) };
            }
        }
        if self.ftst == 0 && self.reclaim_at.is_none() {
            if !self.running && hottest >= WARM {
                (self.running, self.resting_at) = (true, None);
                for fan in self.fans.iter_mut().filter(|f| f.mode == 3) {
                    fan.mode = 0;
                }
            } else if self.running && hottest < COOL {
                (self.running, self.resting_at) = (false, Some(self.now + RESTING));
                for fan in &mut self.fans {
                    fan.target = 0.0;
                }
            }
        }
        if self.resting_at.is_some_and(|at| self.now >= at) {
            self.resting_at = None;
            for fan in &mut self.fans {
                (fan.mode, fan.target) = (3, 0.0);
            }
        }
        for (fan, (min, max)) in self.fans.iter_mut().zip(RANGES) {
            if self.running && fan.mode == 0 {
                fan.target = min + (max - min) * ((hottest - 75.0) / 50.0).clamp(0.0, 1.0);
            }
            fan.rpm += (fan.target - fan.rpm).clamp(-SLEW * dt, SLEW * dt);
        }
        let load = load(self.now);
        let turning = (self.fans[0].rpm / RANGES[0].1 + self.fans[1].rpm / RANGES[1].1) / 2.0;
        let seconds = self.now.as_secs_f32();
        for (n, (Sensor(_, offset, heat, cooling, slow), celsius)) in
            SENSORS.iter().zip(&mut self.temperatures).enumerate()
        {
            // A little wobble: a value that holds for long is taken for a dead sensor.
            let wobble = (seconds * 1.7 + n as f32).sin() * 0.8;
            let goal = AMBIENT + offset + heat * load - cooling * turning + wobble;
            *celsius += (goal - *celsius) * (dt / slow).min(1.0);
        }
    }
}

/// The load at a time, from 0 to 1: a build that starts, runs and ends, every round.
fn load(now: Duration) -> f32 {
    match now.as_secs() % ROUND {
        0..10 => 0.3,
        10..30 => 0.95,
        30..45 => 0.75,
        _ => 0.15,
    }
}

impl SmcIo for Sim {
    fn key_count(&self) -> Result<u32, SmcError> {
        self.keys.key_count()
    }

    fn key_at(&self, index: u32) -> Result<Key, SmcError> {
        self.keys.key_at(index)
    }

    fn key_info(&self, key: Key) -> Result<KeyInfo, SmcError> {
        self.keys.key_info(key)
    }

    fn read_with(&self, key: Key, info: KeyInfo) -> Result<Vec<u8>, SmcError> {
        let mac = &self.run().mac;
        if let Some(Extra { by, below, phase }) = self.extras.get(&key) {
            let wobble = (mac.now.as_secs_f32() * 1.7 + phase).sin() * 0.4;
            return Ok((mac.temperatures[*by] - below + wobble).to_le_bytes().to_vec());
        }
        self.keys.read_with(key, info)
    }

    fn write_with(&self, key: Key, info: KeyInfo, bytes: &[u8]) -> Result<(), SmcError> {
        if bytes.len() != info.size as usize {
            return Err(SmcError::Size { key, want: info.size, got: bytes.len() });
        }
        let name = key.to_string();
        let mut seen = self.run();
        let _lock = locked(&self.lock).map_err(|_| SmcError::NoService)?;
        // It may have been changed just before.
        self.catch_up(&mut seen);
        let result = self.set(&mut seen.mac, &name, bytes);
        self.save(&mut seen);
        let value = match *bytes {
            [b] => b.to_string(),
            [a, b, c, d] => f32::from_le_bytes([a, b, c, d]).to_string(),
            _ => format!("{bytes:?}"),
        };
        let said = result.map_or_else(|r| format!("{r:#04x}"), |()| "ok".into());
        self.note(&format!("{name} {value} {said}"));
        result.map_err(SmcError::Result)
    }
}
