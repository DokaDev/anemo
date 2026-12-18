//! The UI-free core of anemo: reading the Apple SMC, finding and grouping the temperature
//! sensors, fan readings, sampling them over time, and holding fans at a speed or on a curve. No terminal code lives here, and no UI
//! text: groups, modes and failures are data the TUI words.

#[cfg(not(target_os = "macos"))]
compile_error!("anemo reads the Apple SMC and builds only on macOS");

pub mod control;
pub mod curve;
pub mod fan;
pub mod history;
pub mod sample;
pub mod sensor;
pub mod smc;
pub mod system;
mod value;
