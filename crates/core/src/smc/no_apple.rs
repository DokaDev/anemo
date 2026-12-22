//! In place of `apple` in a demo build (feature `demo`): there is no code that reaches IOKit, and
//! no value of [`AppleSmc`] can exist.

use super::{Key, KeyInfo, SmcError, SmcIo};

/// The real SMC, which a demo build cannot open.
pub enum AppleSmc {}

impl AppleSmc {
    pub fn open() -> Result<AppleSmc, SmcError> {
        Err(SmcError::NoService)
    }
}

impl SmcIo for AppleSmc {
    fn key_count(&self) -> Result<u32, SmcError> {
        match *self {}
    }

    fn key_at(&self, _index: u32) -> Result<Key, SmcError> {
        match *self {}
    }

    fn key_info(&self, _key: Key) -> Result<KeyInfo, SmcError> {
        match *self {}
    }

    fn read_with(&self, _key: Key, _info: KeyInfo) -> Result<Vec<u8>, SmcError> {
        match *self {}
    }

    fn write_with(&self, _key: Key, _info: KeyInfo, _bytes: &[u8]) -> Result<(), SmcError> {
        match *self {}
    }
}

/// It does not say: a wake counts as one for the user.
pub fn dark_wake() -> Option<bool> {
    None
}
