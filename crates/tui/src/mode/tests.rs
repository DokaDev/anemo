use anemo_core::control::{ControlError, FanControl};
use anemo_core::fan::FanMode;

use super::{Mode, Shown, shown, together};

const MANUAL: Option<FanMode> = Some(FanMode::Manual);
const AUTO: Option<FanMode> = Some(FanMode::Auto);
const SYSTEM: Option<FanMode> = Some(FanMode::System);

#[test]
fn the_mac_runs_a_fan_anemo_does_not_hold_automatic_or_held_by_the_system() {
    assert_eq!(shown(None, AUTO, false, false), Shown::In(Mode::Mac, None));
    assert_eq!(shown(Some(FanControl::System), SYSTEM, false, false), Shown::In(Mode::Mac, None));
    assert_eq!(shown(Some(FanControl::System), None, false, false), Shown::In(Mode::Mac, None));
    assert_eq!(shown(Some(FanControl::Failed(ControlError::Timeout)), AUTO, false, false), Shown::In(Mode::Mac, None));
}

#[test]
fn a_held_fan_is_fixed_and_a_following_one_is_on_its_curve() {
    assert_eq!(
        shown(Some(FanControl::Held { target: 2000.0 }), MANUAL, false, false),
        Shown::In(Mode::Fixed, Some(2000.0))
    );
    assert_eq!(
        shown(Some(FanControl::Following { target: 2100.0 }), MANUAL, true, false),
        Shown::In(Mode::Curve, Some(2100.0))
    );
}

#[test]
fn a_fan_nobody_holds_is_not_the_macs_while_that_runs_none() {
    for control in [None, Some(FanControl::System), Some(FanControl::Failed(ControlError::Timeout))] {
        assert_eq!(shown(control, AUTO, false, true), Shown::Parked, "{control:?}");
    }
    assert_eq!(shown(Some(FanControl::System), MANUAL, false, true), Shown::Elsewhere);
    let following = FanControl::Following { target: 2100.0 };
    assert_eq!(shown(Some(following), MANUAL, true, true), Shown::In(Mode::Curve, Some(2100.0)));
    assert_eq!(together(&[Shown::Parked, Shown::Parked]), None);
}

#[test]
fn a_fan_being_taken_is_on_its_way_to_what_was_picked() {
    assert_eq!(shown(Some(FanControl::Taking { target: 2000.0 }), AUTO, false, false), Shown::Going(Mode::Fixed));
    assert_eq!(shown(Some(FanControl::Taking { target: 2000.0 }), SYSTEM, true, false), Shown::Going(Mode::Curve));
    // Taken back by the system: anemo takes it again.
    assert_eq!(shown(Some(FanControl::Held { target: 2000.0 }), AUTO, false, false), Shown::Going(Mode::Fixed));
    assert_eq!(shown(Some(FanControl::Following { target: 2000.0 }), SYSTEM, true, false), Shown::Going(Mode::Curve));
}

#[test]
fn a_manual_fan_anemo_does_not_hold_is_another_apps() {
    assert_eq!(shown(None, MANUAL, false, false), Shown::Elsewhere);
    assert_eq!(shown(Some(FanControl::System), MANUAL, false, false), Shown::Elsewhere);
    assert_eq!(shown(Some(FanControl::Failed(ControlError::Busy)), MANUAL, false, false), Shown::Elsewhere);
    assert_eq!(shown(Some(FanControl::NotBack), MANUAL, false, false), Shown::NotBack);
}

#[test]
fn space_goes_round_the_three() {
    assert_eq!(Mode::Mac.next(), Mode::Fixed);
    assert_eq!(Mode::Fixed.next(), Mode::Curve);
    assert_eq!(Mode::Curve.next(), Mode::Mac);
    assert_eq!(Mode::ALL.map(Mode::label), ["Mac", "Fixed", "Curve"]);
}

#[test]
fn the_fans_together_share_a_mode_or_none() {
    let mac = Shown::In(Mode::Mac, None);
    let fixed = |t| Shown::In(Mode::Fixed, Some(t));
    assert_eq!(together(&[mac, mac]), Some(mac));
    assert_eq!(together(&[fixed(2000.0), fixed(2000.0)]), Some(fixed(2000.0)));
    // Fixed at different speeds: fixed, with no one target.
    assert_eq!(together(&[fixed(2000.0), fixed(3000.0)]), Some(Shown::In(Mode::Fixed, None)));
    assert_eq!(together(&[fixed(2000.0), Shown::Going(Mode::Fixed)]), Some(Shown::Going(Mode::Fixed)));
    let curve = |t| Shown::In(Mode::Curve, Some(t));
    assert_eq!(together(&[curve(2000.0), curve(2500.0)]), Some(Shown::In(Mode::Curve, None)));
    assert_eq!(together(&[mac, fixed(2000.0)]), None);
    assert_eq!(together(&[mac, Shown::Elsewhere]), None);
    assert_eq!(together(&[Shown::NotBack, Shown::NotBack]), None);
    assert_eq!(together(&[]), None);
}
