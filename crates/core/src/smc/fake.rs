//! A scripted SMC for tests: keys with a type and bytes, which a test changes between reads.

use std::cell::RefCell;
use std::collections::BTreeMap;

use super::{Key, KeyInfo, RESULT_NO_KEY, SmcError, SmcIo};

#[derive(Default)]
pub struct FakeSmc {
    keys: RefCell<BTreeMap<Key, (Key, Vec<u8>)>>,
}

fn key(s: &str) -> Key {
    Key::parse(s).unwrap_or_else(|| panic!("not an SMC key: {s:?}"))
}

impl FakeSmc {
    pub fn new() -> FakeSmc {
        FakeSmc::default()
    }

    /// Sets a key to a value of a type, as raw bytes.
    pub fn set_raw(&self, name: &str, ty: &str, bytes: &[u8]) {
        self.keys.borrow_mut().insert(key(name), (key(ty), bytes.to_vec()));
    }

    pub fn set_flt(&self, name: &str, v: f32) {
        self.set_raw(name, "flt ", &v.to_le_bytes());
    }

    pub fn set_u8(&self, name: &str, v: u8) {
        self.set_raw(name, "ui8 ", &[v]);
    }

    pub fn remove(&self, name: &str) {
        self.keys.borrow_mut().remove(&key(name));
    }

    /// A Mac shaped like a 16-inch M3 Pro MacBook Pro: two fans with their real ranges, and a
    /// few sensors of each group with values read on one, plus a placeholder (`Tz11`, always 0),
    /// a sentinel (`TaXX`, -3.1) and a battery key of type `ioft`.
    pub fn m3_pro() -> FakeSmc {
        let smc = FakeSmc::new();
        smc.set_u8("FNum", 2);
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
        Ok(self.keys.borrow().len() as u32)
    }

    fn key_at(&self, index: u32) -> Result<Key, SmcError> {
        self.keys.borrow().keys().nth(index as usize).copied().ok_or(SmcError::Result(RESULT_NO_KEY))
    }

    fn key_info(&self, key: Key) -> Result<KeyInfo, SmcError> {
        let keys = self.keys.borrow();
        let (ty, bytes) = keys.get(&key).ok_or(SmcError::Result(RESULT_NO_KEY))?;
        Ok(KeyInfo { size: bytes.len() as u32, ty: *ty, attributes: 0x80 })
    }

    fn read_with(&self, key: Key, info: KeyInfo) -> Result<Vec<u8>, SmcError> {
        let keys = self.keys.borrow();
        let (_, bytes) = keys.get(&key).ok_or(SmcError::Result(RESULT_NO_KEY))?;
        if bytes.len() != info.size as usize {
            return Err(SmcError::Size { key, want: info.size, got: bytes.len() });
        }
        Ok(bytes.clone())
    }
}
