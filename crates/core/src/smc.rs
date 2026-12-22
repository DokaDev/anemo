//! The Apple SMC: four-byte keys, their type and size, and the read seam ([`SmcIo`]) the rest
//! of the core goes through. [`AppleSmc`] is the real one, over IOKit; `fake::FakeSmc`
//! (feature `test-util`) is a scripted one for tests.

// A demo build has a stand-in that cannot be opened: see `anemo-tui`, feature `demo`.
#[cfg_attr(feature = "demo", path = "smc/no_apple.rs")]
mod apple;
#[cfg(any(test, feature = "test-util"))]
pub mod fake;
#[cfg(test)]
mod tests;

use std::fmt;

pub use apple::{AppleSmc, dark_wake};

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
    #[cfg_attr(feature = "demo", allow(dead_code))]
    pub(crate) const fn from_code(code: u32) -> Key {
        Key(code)
    }

    #[cfg_attr(feature = "demo", allow(dead_code))]
    pub(crate) const fn code(self) -> u32 {
        self.0
    }

    pub(crate) const fn bytes(self) -> [u8; 4] {
        self.0.to_be_bytes()
    }

    /// The key of a field of fan `n`: `fan(0, "Ac")` is `F0Ac`. `None` past fan 9.
    pub(crate) fn fan(n: u8, field: &str) -> Option<Key> {
        if n > 9 {
            return None;
        }
        Key::parse(&format!("F{n}{field}"))
    }

    /// The fan whose field this key is: 0 for `F0Ac`.
    pub(crate) fn fan_index(self) -> Option<u8> {
        match self.bytes() {
            [b'F', n @ b'0'..=b'9', _, _] => Some(n - b'0'),
            _ => None,
        }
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

/// What the SMC says about a key: the size of its value and its type.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KeyInfo {
    pub size: u32,
    pub ty: Key,
}

/// The SMC result byte for a key that does not exist.
pub(crate) const RESULT_NO_KEY: u8 = 0x84;

/// The SMC result byte for a mode write to a fan that the system keeps to itself just then.
pub(crate) const RESULT_LOCKED: u8 = 0x82;

/// `kIOReturnNotPrivileged`: a write from a process without root.
pub(crate) const KERN_NOT_PRIVILEGED: i32 = 0xe000_02c1_u32 as i32;

/// Why the SMC could not be read. `Display` gives developer detail; the TUI words the cases a
/// user meets.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SmcError {
    /// There is no AppleSMC service.
    NoService,
    /// Opening AppleSMC failed with this `kern_return_t`.
    Open(i32),
    /// IOKit refused a call: a `kern_return_t`.
    Kern(i32),
    /// The SMC answered with a non-zero result byte.
    Result(u8),
    /// A value was not the size its key info gave.
    Size { key: Key, want: u32, got: usize },
    /// A key whose values are larger than a request carries (32 bytes).
    TooLarge { key: Key, size: u32 },
    /// Writes were accepted, but the key still reads this value.
    Stuck { key: Key, value: u8 },
}

impl SmcError {
    pub(crate) fn is_missing_key(&self) -> bool {
        matches!(self, SmcError::Result(RESULT_NO_KEY))
    }

    /// A mode write refused because the system keeps the fan to itself.
    pub(crate) fn is_locked(&self) -> bool {
        matches!(self, SmcError::Result(RESULT_LOCKED))
    }

    /// A write refused because the process is not root.
    pub(crate) fn is_not_permitted(&self) -> bool {
        matches!(self, SmcError::Kern(KERN_NOT_PRIVILEGED))
    }
}

impl fmt::Display for SmcError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SmcError::NoService => write!(f, "no AppleSMC service"),
            SmcError::Open(kr) => write!(f, "IOServiceOpen {:#x}", *kr as u32),
            SmcError::Kern(kr) => write!(f, "kern {:#x}", *kr as u32),
            SmcError::Result(r) => write!(f, "SMC result {r:#04x}"),
            SmcError::Size { key, want, got } => write!(f, "{key}: {got} bytes, its info says {want}"),
            SmcError::TooLarge { key, size } => write!(f, "{key}: {size} bytes, more than 32"),
            SmcError::Stuck { key, value } => write!(f, "{key} still reads {value}"),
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
    /// Writes a key whose info is known: `bytes` must be `info.size` long. Needs root.
    fn write_with(&self, key: Key, info: KeyInfo, bytes: &[u8]) -> Result<(), SmcError>;

    fn read(&self, key: Key) -> Result<(KeyInfo, Vec<u8>), SmcError> {
        let info = self.key_info(key)?;
        Ok((info, self.read_with(key, info)?))
    }
}

/// A shared SMC reads and writes like the one it shares (tests hand one to a thread).
impl<T: SmcIo + ?Sized> SmcIo for std::sync::Arc<T> {
    fn key_count(&self) -> Result<u32, SmcError> {
        (**self).key_count()
    }

    fn key_at(&self, index: u32) -> Result<Key, SmcError> {
        (**self).key_at(index)
    }

    fn key_info(&self, key: Key) -> Result<KeyInfo, SmcError> {
        (**self).key_info(key)
    }

    fn read_with(&self, key: Key, info: KeyInfo) -> Result<Vec<u8>, SmcError> {
        (**self).read_with(key, info)
    }

    fn write_with(&self, key: Key, info: KeyInfo, bytes: &[u8]) -> Result<(), SmcError> {
        (**self).write_with(key, info, bytes)
    }
}
