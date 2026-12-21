//! The three ways a fan can run, as the person picks them: the Mac decides (Mac), at a speed
//! they set (Fixed), or along the curve they drew (Curve). Whatever the controller and the SMC
//! say comes down to one of these, to one on its way, or to a fan held elsewhere or that did
//! not go back.

#[cfg(test)]
mod tests;

use anemo_core::control::FanControl;
use anemo_core::fan::FanMode;
use ratatui::layout::{Position, Rect};

use crate::slider::Slides;

/// A mode's word on screen, as the last frame drew it: a press picks that mode.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Choice {
    pub slides: Slides,
    pub mode: Mode,
    pub area: Rect,
}

impl Choice {
    pub fn under(&self, column: u16, row: u16) -> bool {
        self.area.contains(Position::new(column, row))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// The Mac runs the fan, as without anemo: automatic, or held by the system (the fans may
    /// stop on battery).
    Mac,
    /// anemo holds it at a speed the person set.
    Fixed,
    /// anemo has it follow the person's curve.
    Curve,
}

impl Mode {
    pub const ALL: [Mode; 3] = [Mode::Mac, Mode::Fixed, Mode::Curve];

    /// The one after, as space goes round them.
    pub fn next(self) -> Mode {
        match self {
            Mode::Mac => Mode::Fixed,
            Mode::Fixed => Mode::Curve,
            Mode::Curve => Mode::Mac,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Mode::Mac => "Mac",
            Mode::Fixed => "Fixed",
            Mode::Curve => "Curve",
        }
    }
}

/// What a fan's line shows of how it runs.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Shown {
    /// In this mode, with anemo's target in Fixed and Curve.
    In(Mode, Option<f64>),
    /// On its way to this mode: anemo is taking the fan, or taking it again after the system
    /// took it back.
    Going(Mode),
    /// Manual, and not this anemo's: another app holds it, or another anemo, or one killed did.
    Elsewhere,
    /// anemo could not hand it back.
    NotBack,
    /// Nobody holds it, and the Mac does not run it either, since it runs none while another is
    /// held: it stays at its minimum.
    Parked,
}

impl Shown {
    /// The mode it is in or on its way to, if any.
    pub fn mode(self) -> Option<Mode> {
        match self {
            Shown::In(mode, _) | Shown::Going(mode) => Some(mode),
            Shown::Elsewhere | Shown::NotBack | Shown::Parked => None,
        }
    }
}

/// How a fan runs, from what anemo does with it (`None` when anemo only reads), the mode its
/// SMC reads, whether it is to follow its curve, and whether the Mac runs no fan now.
pub fn shown(control: Option<FanControl>, mode: Option<FanMode>, follows: bool, runs_none: bool) -> Shown {
    let manual = mode == Some(FanMode::Manual);
    match control {
        Some(FanControl::NotBack) => Shown::NotBack,
        Some(FanControl::Taking { .. }) => Shown::Going(if follows { Mode::Curve } else { Mode::Fixed }),
        Some(FanControl::Held { target }) if manual => Shown::In(Mode::Fixed, Some(target)),
        Some(FanControl::Following { target }) if manual => Shown::In(Mode::Curve, Some(target)),
        // anemo's, but the system took it back (a sleep): anemo takes it again shortly.
        Some(FanControl::Held { .. }) => Shown::Going(Mode::Fixed),
        Some(FanControl::Following { .. }) => Shown::Going(Mode::Curve),
        _ if manual => Shown::Elsewhere,
        _ if runs_none => Shown::Parked,
        _ => Shown::In(Mode::Mac, None),
    }
}

/// How the fans run together: the mode every fan is in or on its way to (with their target when
/// they share one), or `None` when they differ.
pub fn together(each: &[Shown]) -> Option<Shown> {
    let first = each.first()?;
    let mode = first.mode()?;
    if each.iter().any(|s| s.mode() != Some(mode)) {
        return None;
    }
    if each.iter().any(|s| matches!(s, Shown::Going(_))) {
        return Some(Shown::Going(mode));
    }
    let targets: Vec<Option<f64>> = each.iter().map(|s| if let Shown::In(_, t) = s { *t } else { None }).collect();
    let shared = match (targets.first().copied().flatten(), mode) {
        (Some(t), Mode::Fixed) if targets.iter().all(|x| x.is_some_and(|x| (x - t).abs() < 1.0)) => Some(t),
        _ => None,
    };
    Some(Shown::In(mode, shared))
}
