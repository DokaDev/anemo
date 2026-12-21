//! A scripted SMC for tests: keys with a type and bytes, which a test changes between reads,
//! and writes that are recorded and can be refused the ways the real SMC refuses them.

use std::collections::{BTreeMap, VecDeque};
use std::sync::{Mutex, MutexGuard};

use super::{KERN_NOT_PRIVILEGED, Key, KeyInfo, RESULT_LOCKED, RESULT_NO_KEY, SmcError, SmcIo};

#[derive(Default)]
pub struct FakeSmc {
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    keys: BTreeMap<Key, (Key, Vec<u8>)>,
    writes: Vec<(Key, Vec<u8>)>,
    /// Writes fail as from a process without root.
    read_only: bool,
    /// Mode writes (`F{n}Md=1`) fail with [`RESULT_LOCKED`] until `Ftst=1` is written and this
    /// many more of them have been tried for the fan.
    locked: Option<u32>,
    tries_since_unlock: BTreeMap<Key, u32>,
    /// Once `Ftst` is 0 again the fans read 0, and refuse, until [`FakeSmc::reclaim`].
    reclaims_late: bool,
    /// Writes to these keys fail with this result byte.
    refused: BTreeMap<Key, u8>,
    /// How many did.
    refusals: BTreeMap<Key, usize>,
    /// Writes to these keys land only after this many more reads of the key: until then reads
    /// still show the value before them, as the real SMC can just after a write.
    lag: BTreeMap<Key, u32>,
    /// Writes not landed yet, oldest first, with the reads each still waits for.
    pending: BTreeMap<Key, VecDeque<(Vec<u8>, u32)>>,
}

fn key(s: &str) -> Key {
    Key::parse(s).unwrap_or_else(|| panic!("not an SMC key: {s:?}"))
}

impl FakeSmc {
    pub fn new() -> FakeSmc {
        FakeSmc::default()
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Sets a key to a value of a type, as raw bytes.
    pub fn set_raw(&self, name: &str, ty: &str, bytes: &[u8]) {
        self.state().keys.insert(key(name), (key(ty), bytes.to_vec()));
    }

    pub fn set_flt(&self, name: &str, v: f32) {
        self.set_raw(name, "flt ", &v.to_le_bytes());
    }

    pub fn set_u8(&self, name: &str, v: u8) {
        self.set_raw(name, "ui8 ", &[v]);
    }

    pub fn remove(&self, name: &str) {
        self.state().keys.remove(&key(name));
    }

    /// A `ui8` key's value, as it stands.
    pub fn u8_of(&self, name: &str) -> Option<u8> {
        self.state().keys.get(&key(name)).and_then(|(_, b)| b.first().copied())
    }

    /// A `flt ` key's value, as it stands.
    pub fn flt_of(&self, name: &str) -> Option<f32> {
        let state = self.state();
        let (_, b) = state.keys.get(&key(name))?;
        Some(f32::from_le_bytes(b.as_slice().try_into().ok()?))
    }

    /// Every write so far, oldest first, as `("F0Md", [1])`.
    pub fn writes(&self) -> Vec<(String, Vec<u8>)> {
        self.state().writes.iter().map(|(k, b)| (k.to_string(), b.clone())).collect()
    }

    /// From now on writes fail as from a process without root.
    pub fn read_only(&self) {
        self.state().read_only = true;
    }

    /// The firmware holds the fans, as on chips where it does: every fan's mode reads 3, mode
    /// writes need the `Ftst` unlock and then `tries` more attempts for each, and writing `Ftst` back to
    /// 0 puts every fan in automatic mode back to 3.
    pub fn lock_manual(&self, tries: u32) {
        let mut state = self.state();
        state.locked = Some(tries);
        state.hold_automatic_fans();
    }

    /// After [`lock_manual`](Self::lock_manual): from now on writing `Ftst` back to 0 leaves the
    /// fans reading 0, though mode writes are refused, until [`reclaim`](Self::reclaim). The real
    /// system takes seconds to take its fans back.
    pub fn reclaim_late(&self) {
        self.state().reclaims_late = true;
    }

    /// The system has its fans back: every one in automatic mode reads 3.
    pub fn reclaim(&self) {
        self.state().hold_automatic_fans();
    }

    /// From now on writes to `name` fail with `result`.
    pub fn refuse(&self, name: &str, result: u8) {
        self.state().refused.insert(key(name), result);
    }

    /// Writes to `name` go through again.
    pub fn allow(&self, name: &str) {
        self.state().refused.remove(&key(name));
    }

    /// How many writes to `name` failed because of [`refuse`](Self::refuse).
    pub fn refused_writes(&self, name: &str) -> usize {
        self.state().refusals.get(&key(name)).copied().unwrap_or_default()
    }

    /// From now on a write to `name` is answered at once but lands only after `reads` more
    /// reads of it; reads until then show the value before it. Writes land in the order made.
    pub fn lag_writes(&self, name: &str, reads: u32) {
        self.state().lag.insert(key(name), reads);
    }

    /// Writes to `name` land at once again.
    pub fn allow_writes_at_once(&self, name: &str) {
        self.state().lag.remove(&key(name));
    }

    /// Lands every write still waiting, in order, as time would.
    pub fn land_writes(&self) {
        let mut state = self.state();
        let pending = std::mem::take(&mut state.pending);
        for (key, queue) in pending {
            for (bytes, _) in queue {
                state.land(key, &bytes);
            }
        }
    }

    /// A Mac shaped like a 16-inch M3 Pro MacBook Pro: two fans with their real ranges, and a
    /// few sensors of each group with values read on one, plus a placeholder (`Tz11`, always 0),
    /// a sentinel (`TaXX`, -3.1) and a battery key of type `ioft`. `Ftst` reads 0.
    pub fn m3_pro() -> FakeSmc {
        let smc = FakeSmc::new();
        smc.set_u8("FNum", 2);
        smc.set_u8("Ftst", 0);
        for (n, min, max, actual) in [(0u8, 1350.0f32, 5349.0f32, 1349.1f32), (1, 1458.0, 5777.0, 1495.2)] {
            smc.set_flt(&format!("F{n}Ac"), actual);
            smc.set_flt(&format!("F{n}Tg"), min);
            smc.set_flt(&format!("F{n}Mn"), min);
            smc.set_flt(&format!("F{n}Mx"), max);
            smc.set_u8(&format!("F{n}Md"), 0);
        }
        for (name, c) in [
            ("Tp0a", 75.9),
            ("Tp0b", 83.8),
            ("Tp0c", 87.8),
            ("Te05", 71.6),
            ("Te0H", 68.4),
            ("Tg0U", 55.9),
            ("Tg0V", 63.2),
            ("TH0x", 38.0),
            ("TB0T", 32.6),
            ("TaLP", 47.6),
            ("TaXX", -3.1),
            ("Tz11", 0.0),
        ] {
            smc.set_flt(name, c);
        }
        // 33.6 °C as 16.16 fixed point in 8 little-endian bytes.
        smc.set_raw("TG0B", "ioft", &[0x99, 0x99, 0x21, 0, 0, 0, 0, 0]);
        smc
    }
}

impl SmcIo for FakeSmc {
    fn key_count(&self) -> Result<u32, SmcError> {
        Ok(self.state().keys.len() as u32)
    }

    fn key_at(&self, index: u32) -> Result<Key, SmcError> {
        self.state().keys.keys().nth(index as usize).copied().ok_or(SmcError::Result(RESULT_NO_KEY))
    }

    fn key_info(&self, key: Key) -> Result<KeyInfo, SmcError> {
        let state = self.state();
        let (ty, bytes) = state.keys.get(&key).ok_or(SmcError::Result(RESULT_NO_KEY))?;
        Ok(KeyInfo { size: bytes.len() as u32, ty: *ty })
    }

    fn read_with(&self, key: Key, info: KeyInfo) -> Result<Vec<u8>, SmcError> {
        let mut state = self.state();
        state.count_read(key);
        let (_, bytes) = state.keys.get(&key).ok_or(SmcError::Result(RESULT_NO_KEY))?;
        if bytes.len() != info.size as usize {
            return Err(SmcError::Size { key, want: info.size, got: bytes.len() });
        }
        Ok(bytes.clone())
    }

    fn write_with(&self, key: Key, info: KeyInfo, bytes: &[u8]) -> Result<(), SmcError> {
        let mut state = self.state();
        if state.read_only {
            return Err(SmcError::Kern(KERN_NOT_PRIVILEGED));
        }
        if let Some(result) = state.refused.get(&key).copied() {
            *state.refusals.entry(key).or_default() += 1;
            return Err(SmcError::Result(result));
        }
        let Some((ty, current)) = state.keys.get(&key).cloned() else {
            return Err(SmcError::Result(RESULT_NO_KEY));
        };
        if bytes.len() != info.size as usize || bytes.len() != current.len() {
            return Err(SmcError::Size { key, want: current.len() as u32, got: bytes.len() });
        }
        let is_mode = matches!(key.bytes(), [b'F', _, b'M', b'd']);
        if let (true, Some(tries), [1]) = (is_mode, state.locked, bytes) {
            let unlocked = state.keys.get(&Key::from_static("Ftst")).is_some_and(|(_, b)| b == &[1]);
            if !unlocked {
                return Err(SmcError::Result(RESULT_LOCKED));
            }
            let tried = state.tries_since_unlock.entry(key).or_default();
            *tried = tried.saturating_add(1);
            if *tried <= tries {
                return Err(SmcError::Result(RESULT_LOCKED));
            }
        }
        if let Some(&reads) = state.lag.get(&key) {
            state.writes.push((key, bytes.to_vec()));
            state.pending.entry(key).or_default().push_back((bytes.to_vec(), reads));
            return Ok(());
        }
        state.store(key, ty, bytes);
        Ok(())
    }
}

impl State {
    /// A read of `key`: writes waiting on it come one read nearer, and those due land, in order.
    fn count_read(&mut self, key: Key) {
        let Some(queue) = self.pending.get_mut(&key) else { return };
        for (_, reads) in queue.iter_mut() {
            *reads = reads.saturating_sub(1);
        }
        let mut due = Vec::new();
        while queue.front().is_some_and(|(_, reads)| *reads == 0) {
            due.extend(queue.pop_front().map(|(bytes, _)| bytes));
        }
        for bytes in due {
            self.land(key, &bytes);
        }
    }

    /// A lagged write lands: it takes effect as a write would, without counting as another.
    fn land(&mut self, key: Key, bytes: &[u8]) {
        if let Some((ty, _)) = self.keys.get(&key).cloned() {
            self.apply(key, ty, bytes);
        }
    }

    fn store(&mut self, key: Key, ty: Key, bytes: &[u8]) {
        self.writes.push((key, bytes.to_vec()));
        self.apply(key, ty, bytes);
    }

    /// A write taking effect.
    fn apply(&mut self, key: Key, ty: Key, bytes: &[u8]) {
        let ftst = key == Key::from_static("Ftst");
        if ftst && bytes == [1] {
            self.tries_since_unlock.clear();
        }
        self.keys.insert(key, (ty, bytes.to_vec()));
        if ftst && bytes == [0] && self.locked.is_some() && !self.reclaims_late {
            self.hold_automatic_fans();
        }
    }

    /// Every fan mode that reads 0 now reads 3: the firmware holds it.
    fn hold_automatic_fans(&mut self) {
        for (key, (_, bytes)) in self.keys.iter_mut() {
            if matches!(key.bytes(), [b'F', _, b'M', b'd']) && bytes.as_slice() == [0] {
                bytes[0] = 3;
            }
        }
    }
}
