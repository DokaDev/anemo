//! The Apple SMC: four-byte keys, their type and size, and the read seam ([`SmcIo`]) the rest
//! of the core goes through. [`AppleSmc`] is the real one, over IOKit; `fake::FakeSmc`
//! (feature `test-util`) is a scripted one for tests.

mod apple;
#[cfg(any(test, feature = "test-util"))]
pub mod fake;
#[cfg(test)]
mod tests;

use std::fmt;

pub use apple::AppleSmc;

/// A four-byte SMC key such as `F0Ac`, or a type code such as `flt `.
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Key(u32);

impl Key {
    /// A key from exactly four bytes. Panics otherwise: it is for literals.
    pub const fn from_static(s: &str) -> Key {
        let b = s.as_bytes();
        assert!(b.len() == 4, "an SMC key is four bytes");
        Key(u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
    }

    /// A key from text: four ASCII bytes, else `None`.
    pub fn parse(s: &str) -> Option<Key> {
        let b: [u8; 4] = s.as_bytes().try_into().ok()?;
        b.is_ascii().then(|| Key(u32::from_be_bytes(b)))
    }

    /// The key whose code the SMC gives as a number.
    pub const fn from_code(code: u32) -> Key {
        Key(code)
    }

    pub const fn code(self) -> u32 {
        self.0
    }

    pub const fn bytes(self) -> [u8; 4] {
        self.0.to_be_bytes()
    }

    /// The key of a field of fan `n`: `fan(0, "Ac")` is `F0Ac`. `None` past fan 9.
    pub fn fan(n: u8, field: &str) -> Option<Key> {
        if n > 9 {
            return None;
        }
        Key::parse(&format!("F{n}{field}"))
    }
}

impl fmt::Display for Key {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for b in self.bytes() {
            let c = if b.is_ascii_graphic() || b == b' ' { b as char } else { '?' };
            write!(f, "{c}")?;
        }
        Ok(())
    }
}

impl fmt::Debug for Key {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Key(\"{self}\")")
    }
}

/// What the SMC says about a key: the size of its value, its type and its attribute bits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KeyInfo {
    pub size: u32,
    pub ty: Key,
    pub attributes: u8,
}

/// The SMC result byte for a key that does not exist.
pub const RESULT_NO_KEY: u8 = 0x84;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SmcError {
    /// The AppleSMC service is missing or could not be opened.
    Unavailable(String),
    /// IOKit refused the call: a `kern_return_t`.
    Kern(i32),
    /// The SMC answered with a non-zero result byte.
    Result(u8),
    /// A value was not the size its key info gave.
    Size { key: Key, want: u32, got: usize },
}

impl SmcError {
    pub fn is_missing_key(&self) -> bool {
        matches!(self, SmcError::Result(RESULT_NO_KEY))
    }
}

impl fmt::Display for SmcError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SmcError::Unavailable(why) => write!(f, "the SMC is not available: {why}"),
            SmcError::Kern(kr) => write!(f, "IOKit refused the call ({:#x})", *kr as u32),
            SmcError::Result(RESULT_NO_KEY) => write!(f, "no such SMC key"),
            SmcError::Result(r) => write!(f, "the SMC answered {r:#04x}"),
            SmcError::Size { key, want, got } => write!(f, "{key} is {got} bytes, its info says {want}"),
        }
    }
}

impl std::error::Error for SmcError {}

/// Reading the SMC. Everything above this trait works on the real SMC and on a fake alike.
pub trait SmcIo {
    /// How many keys the SMC has (`#KEY`).
    fn key_count(&self) -> Result<u32, SmcError>;
    /// The key at an index, `0..key_count()`.
    fn key_at(&self, index: u32) -> Result<Key, SmcError>;
    fn key_info(&self, key: Key) -> Result<KeyInfo, SmcError>;
    /// Reads a key whose info is already known, which saves a round trip per read.
    fn read_with(&self, key: Key, info: KeyInfo) -> Result<Vec<u8>, SmcError>;

    fn read(&self, key: Key) -> Result<(KeyInfo, Vec<u8>), SmcError> {
        let info = self.key_info(key)?;
        Ok((info, self.read_with(key, info)?))
    }
}
