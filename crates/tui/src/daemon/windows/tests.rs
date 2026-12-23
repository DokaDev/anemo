use std::os::unix::fs::MetadataExt as _;

use anemo_core::smc::SmcError;

use super::*;
use crate::tests::Folder;

#[test]
fn only_one_has_the_lock_and_the_file_stays() {
    let top = Folder::new();
    let (dir, owner) = (top.join("run"), std::fs::metadata(&*top).unwrap().uid());
    let first = lock(&dir, owner).unwrap().unwrap();
    assert!(lock(&dir, owner).unwrap().is_none());
    drop(first);
    assert!(dir.join(LOCK).exists());
    let held = lock(&dir, owner).unwrap().unwrap();
    // A process that is being started can have it a moment longer.
    let ending = thread::spawn(move || {
        thread::sleep(lease::LOOK_EVERY / 2);
        drop(held);
    });
    assert!(lock(&dir, owner).unwrap().is_some());
    ending.join().unwrap();
    assert!(lock(&dir, owner + 1).is_err(), "another user's folder");
}

#[test]
fn what_becomes_of_a_fan_is_said_as_it_is() {
    let failed = FanControl::Failed;
    let target = 2000.0;
    for (state, manual, runs_none, says) in [
        (FanControl::System, false, false, Now::Mac),
        (FanControl::System, false, true, Now::AtMinimum),
        (FanControl::System, true, false, Now::Elsewhere),
        (failed(ControlError::Busy), true, true, Now::Elsewhere),
        (failed(ControlError::Busy), false, false, Now::Mac),
        (FanControl::Taking { target }, true, true, Now::Taking),
        (FanControl::Held { target }, true, false, Now::Held),
        (FanControl::Following { target }, true, true, Now::Held),
        (FanControl::NotBack, true, false, Now::NotBack),
        (failed(ControlError::Timeout), false, false, Now::NotLetGo),
        (failed(ControlError::TakenBack), false, false, Now::TakenBack),
        (failed(ControlError::Blind), false, false, Now::NoTemperature),
        (failed(ControlError::Refused(SmcError::NoService)), false, false, Now::Refused),
        (failed(ControlError::NotPermitted), false, false, Now::Refused),
    ] {
        assert_eq!(now(state, manual, runs_none), says, "{state:?}");
    }
}
