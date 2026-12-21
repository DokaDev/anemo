//! Fans: their mode and a reading of one fan.

#[cfg(test)]
mod tests;

use crate::smc::Key;

/// Unlocks the fans that the firmware holds, every one of them (mode 3): while it is 1 the system
/// runs none.
pub(crate) const FTST: Key = Key::from_static("Ftst");

/// The mode a fan reports (`F{n}Md`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FanMode {
    /// 0: the system drives the fan.
    Auto,
    /// 1: the fan holds its target (`F{n}Tg`), set by someone.
    Manual,
    /// 3: the firmware holds the fan and refuses manual mode until unlocked (`Ftst`).
    System,
    /// A value anemo does not know.
    Other(u8),
}

impl FanMode {
    pub(crate) fn from_raw(v: u8) -> FanMode {
        match v {
            0 => FanMode::Auto,
            1 => FanMode::Manual,
            3 => FanMode::System,
            other => FanMode::Other(other),
        }
    }
}

/// One fan at one moment. A field is `None` when its key is missing or unreadable.
#[derive(Clone, Debug, PartialEq)]
pub struct FanReading {
    pub index: u8,
    /// The speed it turns at, rpm (`F{n}Ac`).
    pub actual: Option<f64>,
    /// The speed it is asked for, rpm (`F{n}Tg`).
    pub target: Option<f64>,
    /// Its lowest and highest speed, rpm (`F{n}Mn`, `F{n}Mx`): the firmware's figures, read once.
    pub min: Option<f64>,
    pub max: Option<f64>,
    pub mode: Option<FanMode>,
}

impl FanReading {
    /// Where the actual speed sits between the fan's minimum (0) and maximum (1), clamped.
    pub fn fraction(&self) -> Option<f64> {
        let (actual, min, max) = (self.actual?, self.min?, self.max?);
        (max > min).then(|| ((actual - min) / (max - min)).clamp(0.0, 1.0))
    }
}
