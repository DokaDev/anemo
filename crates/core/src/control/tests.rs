use std::sync::Arc;
use std::time::{Duration, Instant};

use super::*;
use crate::sample::Sampler;
use crate::smc::fake::FakeSmc;

struct Rig {
    smc: Arc<FakeSmc>,
    sampler: Sampler<Arc<FakeSmc>>,
    control: Controller,
    t0: Instant,
}

fn rig(smc: FakeSmc) -> Rig {
    let smc = Arc::new(smc);
    let mut sampler = Sampler::discover(smc.clone()).unwrap();
    let t0 = Instant::now();
    let control = Controller::new(&*smc, &sampler.sample(t0), t0).expect("guarded sensors read");
    Rig { smc, sampler, control, t0 }
}

impl Rig {
    fn at(&self, ms: u64) -> Instant {
        self.t0 + Duration::from_millis(ms)
    }

    fn request(&mut self, request: Request, ms: u64) {
        let now = self.at(ms);
        self.control.request(&*self.smc, request, now);
    }

    fn step(&mut self, ms: u64) {
        let now = self.at(ms);
        self.control.step(&*self.smc, None, now);
    }

    /// Samples, then steps with that snapshot.
    fn tick(&mut self, ms: u64) {
        let now = self.at(ms);
        let snap = self.sampler.sample(now);
        self.control.step(&*self.smc, Some(&snap), now);
    }

    fn fan(&self, index: u8) -> FanControl {
        self.control.status().fan(index).unwrap()
    }

    fn written(&self) -> Vec<String> {
        self.smc
            .writes()
            .into_iter()
            .map(|(k, b)| match b.len() {
                4 => format!("{k}={}", f32::from_le_bytes(b.try_into().unwrap())),
                _ => format!("{k}={}", b[0]),
            })
            .collect()
    }
}

fn hold(fan: u8, rpm: f64) -> Request {
    Request::Hold { fan, rpm }
}

fn held(target: f64) -> FanControl {
    FanControl::Held { target }
}

#[test]
fn both_fans_can_be_controlled() {
    let r = rig(FakeSmc::m3_pro());
    assert_eq!(r.control.status().fans, [(0, FanControl::System), (1, FanControl::System)]);
    assert!(!r.control.busy());
    assert!(!r.control.owns_any());
}

#[test]
fn without_a_cpu_or_gpu_temperature_there_is_no_control() {
    let smc = FakeSmc::m3_pro();
    for k in ["Tp0a", "Tp0b", "Tp0c", "Te05", "Te0H", "Tg0U", "Tg0V"] {
        smc.remove(k);
    }
    let smc = Arc::new(smc);
    let mut sampler = Sampler::discover(smc.clone()).unwrap();
    let now = Instant::now();
    assert!(Controller::new(&*smc, &sampler.sample(now), now).is_none());
}

#[test]
fn a_fan_with_an_implausible_range_is_left_alone() {
    let smc = FakeSmc::m3_pro();
    smc.set_flt("F1Mn", 1350.4);
    smc.set_flt("F1Mx", 1350.9);
    let r = rig(smc);
    assert_eq!(r.control.status().fans, [(0, FanControl::System)]);
}

#[test]
fn a_fan_is_held_by_its_mode_then_its_target() {
    let mut r = rig(FakeSmc::m3_pro());
    r.request(hold(0, 2683.0), 0);
    assert_eq!(r.fan(0), held(2683.0));
    assert_eq!(r.written(), ["F0Md=1", "F0Tg=2683"]);
    assert_eq!(r.smc.u8_of("Ftst"), Some(0), "no unlock when the firmware lets go at once");
    assert!(r.control.owns_any());
}

#[test]
fn targets_stay_within_the_fans_range() {
    let mut r = rig(FakeSmc::m3_pro());
    r.request(hold(0, 0.0), 0);
    assert_eq!(r.fan(0), held(1350.0));
    r.request(hold(0, 99_999.0), 0);
    assert_eq!(r.fan(0), held(5349.0));
    r.request(hold(1, 2000.4), 0);
    assert_eq!(r.fan(1), held(2000.0));
    r.request(hold(0, f64::NAN), 0);
    assert_eq!(r.fan(0), held(5349.0), "NaN is ignored");
    r.request(hold(7, 2000.0), 0);
    assert_eq!(r.control.status().fans.len(), 2, "an unknown fan is ignored");
}

#[test]
fn steps_start_from_the_held_target_else_the_speed_in_hundreds() {
    let mut r = rig(FakeSmc::m3_pro());
    // Fan 0 turns at 1,349.1 rpm: 1,300 in hundreds.
    r.request(Request::Step { fan: 0, by: 100.0 }, 0);
    assert_eq!(r.fan(0), held(1400.0));
    // Two quick steps both count: each starts from the target the last one set.
    r.request(Request::Step { fan: 0, by: 100.0 }, 10);
    r.request(Request::Step { fan: 0, by: 100.0 }, 20);
    assert_eq!(r.fan(0), held(1600.0));
    r.request(Request::Step { fan: 0, by: -500.0 }, 30);
    assert_eq!(r.fan(0), held(1350.0), "not below the minimum");
}

#[test]
fn a_new_target_for_a_held_fan_writes_only_the_target() {
    let mut r = rig(FakeSmc::m3_pro());
    r.request(hold(0, 2000.0), 0);
    r.request(hold(0, 2500.0), 10);
    assert_eq!(r.written(), ["F0Md=1", "F0Tg=2000", "F0Tg=2500"]);
}

#[test]
fn a_locked_fan_is_unlocked_and_taken_over_a_few_steps() {
    let smc = FakeSmc::m3_pro();
    smc.lock_manual(3);
    let mut r = rig(smc);
    r.request(hold(0, 3000.0), 0);
    assert_eq!(r.fan(0), FanControl::Taking { target: 3000.0 });
    assert!(r.control.busy());
    assert_eq!(r.smc.u8_of("Ftst"), Some(1));
    r.step(50);
    assert_eq!(r.smc.writes().len(), 1, "no retry before RETRY_EVERY: only Ftst=1 so far");
    for ms in [100, 200, 300] {
        r.step(ms);
        assert_eq!(r.fan(0), FanControl::Taking { target: 3000.0 }, "at {ms} ms");
    }
    r.request(hold(0, 3200.0), 350);
    assert_eq!(r.fan(0), FanControl::Taking { target: 3200.0 }, "a new target while taking");
    r.step(400);
    assert_eq!(r.fan(0), held(3200.0));
    assert!(!r.control.busy());
    assert_eq!(r.smc.flt_of("F0Tg"), Some(3200.0));
}

#[test]
fn an_unlock_another_program_made_is_left_to_it() {
    let smc = FakeSmc::m3_pro();
    smc.lock_manual(0);
    smc.set_u8("Ftst", 1);
    let mut r = rig(smc);
    r.request(hold(0, 3000.0), 0);
    assert_eq!(r.fan(0), held(3000.0));
    r.request(Request::Release { fan: 0 }, 100);
    assert_eq!(r.smc.u8_of("Ftst"), Some(1), "anemo did not set it, so it does not clear it");
    assert!(!r.written().contains(&"Ftst=1".to_string()));
}

#[test]
fn a_fan_the_firmware_never_lets_go_of_is_handed_back() {
    let smc = FakeSmc::m3_pro();
    smc.lock_manual(u32::MAX);
    let mut r = rig(smc);
    r.request(hold(0, 3000.0), 0);
    r.step(14_900);
    assert_eq!(r.fan(0), FanControl::Taking { target: 3000.0 });
    r.step(15_000);
    assert_eq!(r.fan(0), FanControl::Failed(ControlError::Timeout));
    assert_eq!(r.smc.u8_of("Ftst"), Some(0), "the unlock is undone");
    assert_eq!(r.smc.u8_of("F0Md"), Some(3), "the firmware holds it again");
}

#[test]
fn without_root_nothing_is_written() {
    let smc = FakeSmc::m3_pro();
    smc.read_only();
    let mut r = rig(smc);
    r.request(hold(0, 3000.0), 0);
    assert_eq!(r.fan(0), FanControl::Failed(ControlError::NotPermitted));
    assert!(r.smc.writes().is_empty());
    assert!(!r.control.owns_any());
}

#[test]
fn a_fan_someone_else_holds_is_not_taken() {
    let smc = FakeSmc::m3_pro();
    smc.set_u8("F0Md", 1);
    let mut r = rig(smc);
    r.request(hold(0, 3000.0), 0);
    assert_eq!(r.fan(0), FanControl::Failed(ControlError::Busy));
    assert!(r.smc.writes().is_empty());
    assert_eq!(r.smc.u8_of("F0Md"), Some(1), "left as the other program set it");
    r.request(Request::ReleaseAll, 10);
    assert_eq!(r.smc.u8_of("F0Md"), Some(1), "not anemo's to hand back");
}

#[test]
fn a_refused_target_hands_the_fan_back() {
    let smc = FakeSmc::m3_pro();
    smc.refuse("F0Tg", 0x86);
    let mut r = rig(smc);
    r.request(hold(0, 3000.0), 0);
    assert_eq!(r.fan(0), FanControl::Failed(ControlError::Refused(SmcError::Result(0x86))));
    assert_eq!(r.smc.u8_of("F0Md"), Some(0));
}

#[test]
fn a_fan_that_will_not_go_back_stays_anemos_and_is_tried_again() {
    let mut r = rig(FakeSmc::m3_pro());
    r.request(hold(0, 2000.0), 0);
    r.smc.refuse("F0Md", 0x86);
    r.request(Request::Release { fan: 0 }, 100);
    assert_eq!(r.fan(0), FanControl::NotBack);
    assert_eq!(r.smc.flt_of("F0Tg"), Some(5349.0), "left fast, not slow, while it stays manual");
    assert!(r.control.owns_any() && r.control.busy());
    let quick = Instant::now();
    r.request(Request::Release { fan: 0 }, 150);
    assert!(quick.elapsed() < Duration::from_millis(500), "a fan already not back gets one quick try");
    assert!(!r.control.release_all(&*r.smc), "release_all says it did not all come back");
    r.request(hold(0, 3000.0), 200);
    assert_eq!(r.fan(0), FanControl::NotBack, "no new target before it comes back");
    r.smc.allow("F0Md");
    r.step(500);
    assert_eq!(r.fan(0), FanControl::NotBack, "not before NOT_BACK_RETRY");
    r.step(3500);
    assert_eq!(r.fan(0), FanControl::System);
    assert_eq!(r.smc.u8_of("F0Md"), Some(0));
}

#[test]
fn the_unlock_is_undone_only_when_the_last_fan_goes_back() {
    let smc = FakeSmc::m3_pro();
    smc.lock_manual(0);
    let mut r = rig(smc);
    r.request(hold(0, 2000.0), 0);
    r.step(100);
    r.request(hold(1, 2000.0), 150);
    assert_eq!((r.fan(0), r.fan(1)), (held(2000.0), held(2000.0)));
    r.request(Request::Release { fan: 0 }, 200);
    assert_eq!(r.fan(0), FanControl::System);
    assert_eq!((r.smc.u8_of("F0Md"), r.smc.u8_of("Ftst")), (Some(0), Some(1)));
    r.request(Request::Release { fan: 1 }, 300);
    assert_eq!((r.smc.u8_of("F1Md"), r.smc.u8_of("Ftst")), (Some(3), Some(0)), "back with the firmware");
}

#[test]
fn release_all_hands_everything_back_and_does_nothing_twice() {
    let mut r = rig(FakeSmc::m3_pro());
    r.request(hold(0, 2000.0), 0);
    r.request(hold(1, 2500.0), 0);
    assert!(r.control.release_all(&*r.smc));
    assert_eq!((r.smc.u8_of("F0Md"), r.smc.u8_of("F1Md")), (Some(0), Some(0)));
    let writes = r.smc.writes().len();
    assert!(r.control.release_all(&*r.smc));
    assert_eq!(r.smc.writes().len(), writes);
}

#[test]
fn a_hot_cpu_sends_every_held_fan_to_its_max_until_it_cools() {
    let mut r = rig(FakeSmc::m3_pro());
    r.request(hold(0, 1400.0), 0);
    r.request(hold(1, 1500.0), 0);
    r.tick(1000);
    assert_eq!(r.fan(0), held(1400.0), "87.8 is below the guard");
    r.smc.set_flt("Tp0b", 96.5);
    r.tick(2000);
    assert_eq!((r.fan(0), r.fan(1)), (held(5349.0), held(5777.0)));
    assert_eq!(r.control.status().guard, Some(Guard::Hot(96.5)));
    r.request(hold(0, 2000.0), 2500);
    assert_eq!(r.fan(0), held(5349.0), "no lower target while it is hot");
    r.smc.set_flt("Tp0b", 91.0);
    r.tick(3000);
    assert_eq!(r.control.status().guard, Some(Guard::Hot(96.5)), "not yet 5° below");
    r.smc.set_flt("Tp0b", 83.8);
    r.tick(4000);
    assert_eq!(r.control.status().guard, None);
    assert_eq!(r.fan(0), held(5349.0), "the fans stay at max for the user to lower");
    r.request(hold(0, 2000.0), 4500);
    assert_eq!(r.fan(0), held(2000.0));
}

#[test]
fn the_guard_ignores_a_hot_ssd_or_battery_and_idle_fans() {
    let mut r = rig(FakeSmc::m3_pro());
    r.smc.set_flt("Tp0b", 99.0);
    r.tick(1000);
    assert_eq!(r.control.status().guard, None, "nothing held, nothing to do");
    r.smc.set_flt("Tp0b", 83.8);
    r.request(hold(0, 2000.0), 1500);
    r.smc.set_flt("TH0x", 99.0);
    r.tick(2000);
    assert_eq!(r.fan(0), held(2000.0));
}

#[test]
fn losing_every_cpu_and_gpu_temperature_counts_as_hot() {
    let mut r = rig(FakeSmc::m3_pro());
    r.request(hold(0, 1400.0), 0);
    for k in ["Tp0a", "Tp0b", "Tp0c", "Te05", "Te0H", "Tg0U", "Tg0V"] {
        r.smc.set_flt(k, -3.1);
    }
    r.tick(1000);
    assert_eq!(r.fan(0), held(1400.0), "one blind sample is let pass");
    r.tick(2000);
    assert_eq!(r.fan(0), held(5349.0));
    assert_eq!(r.control.status().guard, Some(Guard::Blind));
}

#[test]
fn a_fan_the_system_took_back_is_taken_again_a_few_times_at_most() {
    let mut r = rig(FakeSmc::m3_pro());
    r.request(hold(0, 2500.0), 0);
    let mut t = 0;
    for retake in 1..=MAX_RETAKES {
        // After a sleep, say, the system drives the fan again.
        r.smc.set_u8("F0Md", 0);
        r.tick(t + 1000);
        assert_eq!(r.smc.u8_of("F0Md"), Some(0), "not before RETAKE_EVERY (retake {retake})");
        t += 5000;
        r.tick(t);
        assert_eq!(r.smc.u8_of("F0Md"), Some(1), "retake {retake}");
        assert_eq!(r.fan(0), held(2500.0));
    }
    r.smc.set_u8("F0Md", 0);
    r.tick(t + 5000);
    assert_eq!(r.fan(0), FanControl::Failed(ControlError::TakenBack));
    assert_eq!(r.smc.u8_of("F0Md"), Some(0));
}

#[test]
fn after_a_wake_a_retake_waits() {
    let mut r = rig(FakeSmc::m3_pro());
    r.request(hold(0, 2500.0), 0);
    r.smc.set_u8("F0Md", 0);
    let woke = r.at(60_000);
    r.control.woke(woke);
    r.tick(61_000);
    assert_eq!(r.smc.u8_of("F0Md"), Some(0), "the firmware settles first");
    r.tick(65_000);
    assert_eq!(r.smc.u8_of("F0Md"), Some(1));
}

#[test]
fn a_retake_unlocks_again_when_the_unlock_was_lost() {
    let smc = FakeSmc::m3_pro();
    smc.lock_manual(0);
    let mut r = rig(smc);
    r.request(hold(0, 2500.0), 0);
    r.step(100);
    assert_eq!(r.fan(0), held(2500.0));
    // A sleep clears both the hold and the unlock: the firmware holds the fan again.
    r.smc.set_u8("F0Md", 3);
    r.smc.set_u8("Ftst", 0);
    // Last tried at 100 ms, when the retry took it.
    r.tick(5100);
    assert_eq!(r.fan(0), FanControl::Taking { target: 2500.0 });
    assert_eq!(r.smc.u8_of("Ftst"), Some(1));
    r.step(5200);
    assert_eq!(r.fan(0), held(2500.0));
}

#[test]
fn recovery_hands_back_whatever_holds_the_fans() {
    let smc = FakeSmc::m3_pro();
    smc.set_u8("F0Md", 1);
    smc.set_u8("Ftst", 1);
    let results = hand_back_everything(&smc);
    let shown: Vec<(String, Result<u8, SmcError>)> = results.into_iter().map(|(k, r)| (k.to_string(), r)).collect();
    assert_eq!(shown, [("F0Md".into(), Ok(0)), ("F1Md".into(), Ok(0)), ("Ftst".into(), Ok(0))]);
}

#[test]
fn a_refusal_from_a_fan_the_firmware_does_not_hold_is_not_answered_with_an_unlock() {
    let smc = FakeSmc::m3_pro();
    smc.refuse("F0Md", 0x86);
    let mut r = rig(smc);
    r.request(hold(0, 3000.0), 0);
    assert_eq!(r.fan(0), FanControl::Failed(ControlError::Refused(SmcError::Result(0x86))));
    assert!(r.smc.writes().is_empty(), "no Ftst=1 on a fan whose mode reads 0");
}

#[test]
fn keys_of_the_wrong_type_or_size_leave_the_fan_alone() {
    let smc = FakeSmc::m3_pro();
    smc.set_raw("F0Tg", "ui32", &[0, 0, 5, 70]);
    let r = rig(smc);
    assert_eq!(r.control.status().fans, [(1, FanControl::System)], "a target that is not an f32");
    let smc = FakeSmc::m3_pro();
    smc.set_raw("F1Md", "ui16", &[0, 0]);
    let r = rig(smc);
    assert_eq!(r.control.status().fans, [(0, FanControl::System)], "a mode of two bytes");
}

#[test]
fn the_guard_covers_a_fan_that_did_not_go_back() {
    let mut r = rig(FakeSmc::m3_pro());
    r.request(hold(0, 1400.0), 0);
    r.smc.refuse("F0Md", 0x86);
    r.request(Request::Release { fan: 0 }, 100);
    assert_eq!(r.fan(0), FanControl::NotBack);
    r.smc.set_flt("F0Tg", 1400.0);
    r.smc.set_flt("Tp0b", 97.0);
    r.tick(1000);
    assert_eq!(r.control.status().guard, Some(Guard::Hot(97.0)));
    assert_eq!(r.smc.flt_of("F0Tg"), Some(5349.0));
}

#[test]
fn parked_sensors_still_guard_and_are_not_blind() {
    let mut r = rig(FakeSmc::m3_pro());
    r.request(hold(0, 1400.0), 0);
    r.tick(1000);
    // Nothing moves for longer than STALE_AFTER: every sensor is parked.
    r.tick(40_000);
    assert_eq!(r.control.status().guard, None);
    assert_eq!(r.fan(0), held(1400.0));
    r.smc.set_flt("Tp0c", 96.0);
    r.tick(41_000);
    assert_eq!(r.control.status().guard, Some(Guard::Hot(96.0)));
}

#[test]
fn a_blind_guard_turns_hot_when_the_sensors_read_warm_again() {
    let mut r = rig(FakeSmc::m3_pro());
    r.request(hold(0, 1400.0), 0);
    let sensors = ["Tp0a", "Tp0b", "Tp0c", "Te05", "Te0H", "Tg0U", "Tg0V"];
    for k in sensors {
        r.smc.set_flt(k, -3.1);
    }
    r.tick(1000);
    r.tick(2000);
    assert_eq!(r.control.status().guard, Some(Guard::Blind));
    r.smc.set_flt("Tp0a", 92.0);
    r.tick(3000);
    assert_eq!(r.control.status().guard, Some(Guard::Hot(92.0)));
    r.smc.set_flt("Tp0a", 80.0);
    r.tick(4000);
    assert_eq!(r.control.status().guard, None);
    assert_eq!(r.fan(0), held(5349.0));
}

#[test]
fn an_unlock_that_will_not_go_back_is_tried_once_a_second_and_said() {
    let smc = FakeSmc::m3_pro();
    smc.lock_manual(0);
    let mut r = rig(smc);
    r.request(hold(0, 2000.0), 0);
    r.step(100);
    assert_eq!(r.fan(0), held(2000.0));
    r.smc.refuse("Ftst", 0x86);
    let quick = Instant::now();
    r.request(Request::Release { fan: 0 }, 200);
    assert!(quick.elapsed() < Duration::from_millis(500), "between samples the unlock gets one quick try");
    assert!(r.control.status().unlock_not_back);
    assert!(r.control.busy());
    r.smc.allow("Ftst");
    r.step(700);
    assert!(r.control.status().unlock_not_back, "not before NOT_BACK_RETRY");
    r.step(1200);
    assert!(!r.control.status().unlock_not_back);
    assert_eq!(r.smc.u8_of("Ftst"), Some(0));
}

fn following(target: f64) -> FanControl {
    FanControl::Following { target }
}

fn follow(fan: u8, preset: crate::curve::Preset) -> Request {
    Request::Follow { fan, curve: preset.curve() }
}

#[test]
fn a_fan_follows_its_curve_from_the_hottest_cpu_or_gpu_sensor() {
    use crate::curve::Preset;
    let mut r = rig(FakeSmc::m3_pro());
    // The hottest is Tp0c at 87.8 °C: Balanced asks for 0.6 + 0.4 * 12.8 / 15 of the range.
    r.request(follow(0, Preset::Balanced), 0);
    let fraction: f64 = 0.6 + 0.4 * 12.8 / 15.0;
    let rpm = (1350.0 + fraction * (5349.0 - 1350.0)).round();
    assert_eq!(r.fan(0), following(rpm));
    assert_eq!(r.smc.u8_of("F0Md"), Some(1));
    assert_eq!(r.smc.flt_of("F0Tg"), Some(rpm as f32));
}

#[test]
fn a_curve_speeds_up_at_once_and_eases_down() {
    use crate::curve::Preset;
    let mut r = rig(FakeSmc::m3_pro());
    for k in ["Tp0a", "Tp0b", "Tp0c", "Te05", "Te0H", "Tg0U", "Tg0V"] {
        r.smc.set_flt(k, 50.0);
    }
    r.tick(0);
    r.request(follow(0, Preset::Balanced), 0);
    // 50 °C on Balanced: 0.25 * 5 / 15 of the range.
    let low = (1350.0f64 + 0.25 * 5.0 / 15.0 * 3999.0).round();
    assert_eq!(r.fan(0), following(low));
    r.smc.set_flt("Tp0a", 90.0);
    r.tick(1000);
    assert_eq!(r.fan(0), following(5349.0), "up at once");
    r.smc.set_flt("Tp0a", 50.0);
    r.tick(2000);
    assert_eq!(r.fan(0), following(5299.0), "down by 50 rpm a second");
    r.tick(12_000);
    assert_eq!(r.fan(0), following(4799.0));
    r.tick(200_000);
    assert_eq!(r.fan(0), following(low), "and settles on the curve");
}

#[test]
fn small_wobbles_are_not_written() {
    use crate::curve::Preset;
    let mut r = rig(FakeSmc::m3_pro());
    r.request(follow(0, Preset::Balanced), 0);
    let writes = r.smc.writes().len();
    // 87.8 → 87.9 °C moves Balanced's target by about 11 rpm.
    r.smc.set_flt("Tp0c", 87.9);
    r.tick(1000);
    assert_eq!(r.smc.writes().len(), writes);
}

#[test]
fn a_hold_or_a_step_ends_following_and_release_hands_back() {
    use crate::curve::Preset;
    let mut r = rig(FakeSmc::m3_pro());
    r.request(follow(0, Preset::Cool), 0);
    assert!(matches!(r.fan(0), FanControl::Following { .. }));
    r.request(hold(0, 2000.0), 10);
    assert_eq!(r.fan(0), held(2000.0));
    r.tick(1000);
    assert_eq!(r.fan(0), held(2000.0), "no curve moves it any more");
    r.request(follow(0, Preset::Cool), 1100);
    r.request(Request::Step { fan: 0, by: 100.0 }, 1200);
    assert!(matches!(r.fan(0), FanControl::Held { .. }));
    r.request(follow(0, Preset::Cool), 1300);
    r.request(Request::Release { fan: 0 }, 1400);
    assert_eq!(r.fan(0), FanControl::System);
    r.tick(2000);
    assert_eq!(r.fan(0), FanControl::System, "not taken again by the old curve");
}

#[test]
fn the_guard_overrides_a_curve_then_lets_it_ease_back() {
    use crate::curve::Preset;
    let mut r = rig(FakeSmc::m3_pro());
    r.request(follow(1, Preset::Quiet), 0);
    let quiet = match r.fan(1) {
        FanControl::Following { target } => target,
        other => panic!("{other:?}"),
    };
    assert!(quiet < 5777.0);
    r.smc.set_flt("Tp0b", 96.0);
    r.tick(1000);
    assert_eq!(r.fan(1), following(5777.0));
    r.smc.set_flt("Tp0b", 83.8);
    r.tick(2000);
    assert_eq!(r.control.status().guard, None);
    assert_eq!(r.fan(1), following(5727.0), "eases down from max once it cooled");
}

#[test]
fn a_new_curve_takes_effect_at_once_even_down() {
    use crate::curve::Preset;
    let mut r = rig(FakeSmc::m3_pro());
    r.request(follow(0, Preset::Cool), 0);
    let cool = r.fan(0).target().unwrap();
    r.request(follow(0, Preset::Quiet), 10);
    let quiet = r.fan(0).target().unwrap();
    assert!(quiet < cool - 500.0, "{quiet} vs {cool}");
}
