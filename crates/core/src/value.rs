//! Numbers out of SMC values, by the type the SMC gives for the key. Apple Silicon uses `flt `
//! (an f32, little-endian) for speeds and temperatures and `ioft` (16.16 fixed point in eight
//! little-endian bytes) for a few battery temperatures; integers are big-endian. `sp78` and
//! `fpe2` (big-endian fixed point, from Intel Macs) are read too, should a key still use them.

#[cfg(test)]
mod tests;

use crate::smc::Key;

pub const FLT: Key = Key::from_static("flt ");
pub const IOFT: Key = Key::from_static("ioft");
pub const SP78: Key = Key::from_static("sp78");
pub const FPE2: Key = Key::from_static("fpe2");
pub const UI8: Key = Key::from_static("ui8 ");
pub const UI16: Key = Key::from_static("ui16");
pub const UI32: Key = Key::from_static("ui32");

/// Whether [`decode`] reads values of this type and size: the one table is `decode`'s.
pub fn is_numeric(ty: Key, size: u32) -> bool {
    size <= 8 && decode(ty, &[0u8; 8][..size as usize]).is_some()
}

/// The number in a value of type `ty`, or `None` for another type, another size or a value that
/// is not a finite number.
pub fn decode(ty: Key, b: &[u8]) -> Option<f64> {
    let v = match (ty, b.len()) {
        (FLT, 4) => f64::from(f32::from_le_bytes([b[0], b[1], b[2], b[3]])),
        (IOFT, 8) => i64::from_le_bytes(b.try_into().ok()?) as f64 / 65536.0,
        (SP78, 2) => f64::from(i16::from_be_bytes([b[0], b[1]])) / 256.0,
        (FPE2, 2) => f64::from(u16::from_be_bytes([b[0], b[1]])) / 4.0,
        (UI8, 1) => f64::from(b[0]),
        (UI16, 2) => f64::from(u16::from_be_bytes([b[0], b[1]])),
        (UI32, 4) => f64::from(u32::from_be_bytes([b[0], b[1], b[2], b[3]])),
        _ => return None,
    };
    v.is_finite().then_some(v)
}
