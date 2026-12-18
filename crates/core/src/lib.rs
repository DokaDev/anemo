//! The UI-free core of anemo: reading the Apple SMC, finding and grouping the temperature
//! sensors, fan readings, and sampling them over time. No terminal code lives here, and no UI
//! text: groups and modes are data the TUI words.

pub mod fan;
pub mod history;
pub mod sample;
pub mod sensor;
pub mod smc;
pub mod system;
pub mod value;
