//! Numbers as anemo writes them.

#[cfg(test)]
mod tests;

use std::time::Duration;

/// `5349` as `5,349`.
pub fn thousands(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// A fan speed, rounded: `1,350`.
pub fn rpm(v: f64) -> String {
    thousands(v.max(0.0).round() as u64)
}

/// A temperature with one decimal: `87.8°`.
pub fn celsius(c: f64) -> String {
    format!("{c:.1}°")
}

/// A span of time as short as it reads: `30s`, `1m`, `2m30s`, `10m`.
pub fn span(d: Duration) -> String {
    let secs = d.as_secs();
    match (secs / 60, secs % 60) {
        (0, s) => format!("{s}s"),
        (m, 0) => format!("{m}m"),
        (m, s) => format!("{m}m{s}s"),
    }
}

/// An interval: `1s`, `0.5s`.
pub fn interval(d: Duration) -> String {
    let s = d.as_secs_f64();
    if s.fract() == 0.0 { format!("{s:.0}s") } else { format!("{s}s") }
}

/// An axis label for rpm: `0`, `1.5k`, `6k`.
pub fn kilo(v: f64) -> String {
    let k = v / 1000.0;
    if v.abs() < 1000.0 {
        format!("{v:.0}")
    } else if k.fract().abs() < 1e-9 {
        format!("{k:.0}k")
    } else {
        format!("{k:.1}k")
    }
}
