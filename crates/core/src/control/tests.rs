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

/// Every CPU and GPU sensor of the fake.
const GUARDED_KEYS: [&str; 7] = ["Tp0a", "Tp0b", "Tp0c", "Te05", "Te0H", "Tg0U", "Tg0V"];

/// A rig whose CPU and GPU sensors all read `celsius` from the start.
fn rig_at(celsius: f32) -> Rig {
    rig(smc_at(celsius))
}

fn smc_at(celsius: f32) -> FakeSmc {
    let smc = FakeSmc::m3_pro();
    for k in GUARDED_KEYS {
        smc.set_flt(k, celsius);
    }
    smc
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
fn the_fans_are_held_together_at_one_speed() {
    let mut r = rig(FakeSmc::m3_pro());
    r.request(Request::HoldAll { rpm: 3000.0 }, 0);
    assert_eq!(r.control.status().fans, [(0, held(3000.0)), (1, held(3000.0))]);
    assert_eq!(r.written(), ["F0Md=1", "F0Tg=3000", "F1Md=1", "F1Tg=3000"]);
    // Within the range they share: no faster than fan 0's maximum, no slower than fan 1's
    // minimum, so they stay together.
    r.request(Request::HoldAll { rpm: 99_999.0 }, 10);
    assert_eq!(r.control.status().fans, [(0, held(5349.0)), (1, held(5349.0))]);
    r.request(Request::HoldAll { rpm: 0.0 }, 20);
    assert_eq!(r.control.status().fans, [(0, held(1458.0)), (1, held(1458.0))]);
    r.request(Request::HoldAll { rpm: f64::NAN }, 30);
    assert_eq!(r.control.status().fans, [(0, held(1458.0)), (1, held(1458.0))], "NaN is ignored");
}

#[test]
fn together_steps_start_from_the_shared_target_else_the_average_in_hundreds() {
    let mut r = rig(FakeSmc::m3_pro());
    // Fan 0 turns at 1,349.1 and fan 1 at 1,495: 1,422 on average, 1,400 in hundreds.
    r.request(Request::StepAll { by: 100.0 }, 0);
    assert_eq!(r.control.status().fans, [(0, held(1500.0)), (1, held(1500.0))]);
    // Quick steps all count: each starts from the target the last one set.
    r.request(Request::StepAll { by: 100.0 }, 10);
    r.request(Request::StepAll { by: 500.0 }, 20);
    assert_eq!(r.control.status().fans, [(0, held(2100.0)), (1, held(2100.0))]);
    // Fans held apart start from the average of their targets.
    r.request(hold(0, 2000.0), 30);
    r.request(hold(1, 3000.0), 40);
    r.request(Request::StepAll { by: -100.0 }, 50);
    assert_eq!(r.control.status().fans, [(0, held(2400.0)), (1, held(2400.0))]);
    // Not past the range they share.
    r.request(Request::StepAll { by: 99_000.0 }, 60);
    assert_eq!(r.control.status().fans, [(0, held(5349.0)), (1, held(5349.0))]);
    r.request(Request::StepAll { by: -99_000.0 }, 70);
    assert_eq!(r.control.status().fans, [(0, held(1458.0)), (1, held(1458.0))]);
    // Held together off the hundreds: the step starts from there.
    r.request(Request::HoldAll { rpm: 2340.0 }, 80);
    r.request(Request::StepAll { by: 100.0 }, 90);
    assert_eq!(r.control.status().fans, [(0, held(2440.0)), (1, held(2440.0))]);
    // Held apart at 2,000 and 3,100: 2,550 on average, 2,600 in hundreds.
    r.request(hold(0, 2000.0), 100);
    r.request(hold(1, 3100.0), 110);
    r.request(Request::StepAll { by: 100.0 }, 120);
    assert_eq!(r.control.status().fans, [(0, held(2700.0)), (1, held(2700.0))]);
}

#[test]
fn holding_the_fans_together_stops_their_curves() {
    let mut r = rig_at(70.0);
    r.request(follow(0, crate::curve::Preset::Cool), 0);
    assert!(matches!(r.fan(0), FanControl::Following { .. }));
    r.request(Request::HoldAll { rpm: 2000.0 }, 10);
    assert_eq!(r.control.status().fans, [(0, held(2000.0)), (1, held(2000.0))]);
    // Later steps leave the held target alone.
    r.tick(2000);
    assert_eq!(r.fan(0), held(2000.0));
}

#[test]
fn a_fan_held_elsewhere_is_left_out_of_the_fans_together() {
    let smc = FakeSmc::m3_pro();
    smc.set_u8("F1Md", 1);
    let mut r = rig(smc);
    r.request(Request::HoldAll { rpm: 2500.0 }, 0);
    assert_eq!(r.fan(0), held(2500.0));
    assert_eq!(r.fan(1), FanControl::Failed(ControlError::Busy));
    assert!(!r.written().iter().any(|w| w.starts_with("F1")), "{:?}", r.written());
}

#[test]
fn a_fan_handed_back_just_after_it_was_taken_stays_back() {
    // Just after a write the real SMC can still read the value before it. A hand-back that
    // trusted that read would write nothing, and the fan would stay manual with nobody holding
    // it (seen on an M3 Pro: a curve followed, then handed back a few ms later).
    let smc = FakeSmc::m3_pro();
    smc.lag_writes("F0Md", 3);
    let mut r = rig(smc);
    r.request(hold(0, 2000.0), 0);
    r.request(Request::Release { fan: 0 }, 5);
    r.smc.land_writes();
    assert_eq!(r.smc.u8_of("F0Md"), Some(0));
    assert_eq!(r.fan(0), FanControl::System);
}

#[test]
fn fans_handed_back_together_just_after_they_were_taken_stay_back() {
    let smc = FakeSmc::m3_pro();
    smc.lag_writes("F0Md", 3);
    smc.lag_writes("F1Md", 3);
    let mut r = rig(smc);
    r.request(Request::HoldAll { rpm: 2000.0 }, 0);
    r.request(Request::ReleaseAll, 5);
    r.smc.land_writes();
    assert_eq!((r.smc.u8_of("F0Md"), r.smc.u8_of("F1Md")), (Some(0), Some(0)));
}

#[test]
fn an_unlock_written_back_just_after_it_was_made_stays_back() {
    let smc = FakeSmc::m3_pro();
    smc.lock_manual(0);
    smc.lag_writes("Ftst", 3);
    let mut r = rig(smc);
    r.request(hold(0, 2000.0), 0);
    assert!(matches!(r.fan(0), FanControl::Taking { .. }), "{:?}", r.fan(0));
    r.request(Request::Release { fan: 0 }, 5);
    r.smc.land_writes();
    assert_eq!(r.smc.u8_of("Ftst"), Some(0));
    r.step(1100);
    assert_eq!(r.smc.u8_of("Ftst"), Some(0));
    assert!(!r.control.status().unlock_not_back);
}

#[test]
fn a_fan_taken_again_just_after_it_was_handed_back_is_not_mistaken_for_another_programs() {
    let smc = FakeSmc::m3_pro();
    smc.lag_writes("F0Md", 3);
    let mut r = rig(smc);
    r.request(hold(0, 2000.0), 0);
    // The device reads the fans after each request: anemo's 1 lands ahead of its 0.
    r.sampler.read_fans();
    r.request(Request::Release { fan: 0 }, 5);
    r.request(hold(0, 2500.0), 10);
    assert_eq!(r.fan(0), held(2500.0), "its own 1, read as another program's");
    r.smc.land_writes();
    assert_eq!(r.smc.u8_of("F0Md"), Some(1));
    r.request(Request::Release { fan: 0 }, 20);
    r.smc.land_writes();
    assert_eq!(r.smc.u8_of("F0Md"), Some(0));
}

#[test]
fn a_fan_that_reads_manual_again_just_after_it_was_handed_back_is_handed_back_again() {
    let mut r = rig(FakeSmc::m3_pro());
    r.request(hold(0, 2000.0), 0);
    r.request(Request::Release { fan: 0 }, 10);
    // anemo's earlier write lands after all, out of order.
    r.smc.set_u8("F0Md", 1);
    // The device steps it every RETRY_EVERY meanwhile, without waiting for a sample (which
    // may be up to 10 s away).
    assert!(r.control.busy());
    r.step(110);
    assert_eq!(r.smc.u8_of("F0Md"), Some(0));
    assert_eq!(r.fan(0), FanControl::System);
    // And rests once the window is over.
    r.step(10 + RECHECK_FOR.as_millis() as u64 + 100);
    assert!(!r.control.busy());
}

#[test]
fn a_fan_that_turns_manual_again_and_will_not_go_back_is_anemos_again() {
    let mut r = rig(FakeSmc::m3_pro());
    r.request(hold(0, 2000.0), 0);
    r.request(Request::Release { fan: 0 }, 10);
    r.smc.set_u8("F0Md", 1);
    r.smc.refuse("F0Md", 0x86);
    r.step(110);
    // Owned, at its maximum, tried again and guarded, as any fan that will not go back.
    assert_eq!(r.fan(0), FanControl::NotBack);
    assert_eq!(r.smc.flt_of("F0Tg"), Some(5349.0));
    assert!(r.control.owns_any());
    r.smc.allow("F0Md");
    r.step(110 + NOT_BACK_RETRY.as_millis() as u64);
    assert_eq!(r.fan(0), FanControl::System);
    assert_eq!(r.smc.u8_of("F0Md"), Some(0));
    // Back again, it starts no new recheck: past the first one's end, a fan that turns manual
    // is left alone, so anemo cannot end up fighting a program that keeps taking it.
    r.smc.set_u8("F0Md", 1);
    r.step(10 + RECHECK_FOR.as_millis() as u64 + 100);
    assert_eq!(r.smc.u8_of("F0Md"), Some(1));
    assert!(!r.control.busy());
}

#[test]
fn a_fan_another_program_takes_just_after_the_hand_back_is_left_to_it() {
    let mut r = rig(FakeSmc::m3_pro());
    r.request(hold(0, 2000.0), 0);
    r.request(Request::Release { fan: 0 }, 10);
    let before = r.smc.writes().len();
    // Another program: manual at a target of its own.
    r.smc.set_u8("F0Md", 1);
    r.smc.set_flt("F0Tg", 3333.0);
    r.step(110);
    r.step(210);
    assert_eq!(r.smc.u8_of("F0Md"), Some(1));
    assert_eq!(r.smc.writes().len(), before, "{:?}", r.smc.writes());
    assert_eq!(r.fan(0), FanControl::System);
    // Nor is it taken from it.
    r.request(hold(0, 2500.0), 300);
    assert_eq!(r.fan(0), FanControl::Failed(ControlError::Busy));
}

#[test]
fn an_unlock_a_held_fan_relies_on_is_not_written_back_by_the_recheck() {
    let smc = FakeSmc::m3_pro();
    smc.lock_manual(0);
    let mut r = rig(smc);
    r.request(hold(0, 2000.0), 0);
    r.request(Request::Release { fan: 0 }, 10);
    // Another program unlocks, and anemo holds the fan again under that unlock.
    r.smc.set_u8("Ftst", 1);
    r.request(hold(0, 2000.0), 20);
    assert_eq!(r.fan(0), held(2000.0));
    r.step(120);
    assert_eq!(r.smc.u8_of("Ftst"), Some(1));
    assert_eq!(r.fan(0), held(2000.0));
}

#[test]
fn a_fan_handed_back_just_before_anemo_ends_is_watched_as_it_goes() {
    let mut r = rig(FakeSmc::m3_pro());
    r.request(hold(0, 2000.0), 0);
    r.request(Request::Release { fan: 0 }, 10);
    r.smc.set_u8("F0Md", 1);
    assert!(r.control.release_all(&*r.smc));
    assert_eq!(r.smc.u8_of("F0Md"), Some(0));
}

#[test]
fn an_unlock_written_back_as_anemo_ends_stays_back() {
    let smc = FakeSmc::m3_pro();
    smc.lock_manual(0);
    smc.lag_writes("Ftst", 3);
    let mut r = rig(smc);
    r.request(hold(0, 2000.0), 0);
    r.control.release_all(&*r.smc);
    r.smc.land_writes();
    assert_eq!(r.smc.u8_of("Ftst"), Some(0));
}

#[test]
fn an_unlock_that_turns_up_again_just_after_it_was_written_back_is_written_back_again() {
    let smc = FakeSmc::m3_pro();
    smc.lock_manual(0);
    let mut r = rig(smc);
    r.request(hold(0, 2000.0), 0);
    r.request(Request::Release { fan: 0 }, 10);
    assert_eq!(r.smc.u8_of("Ftst"), Some(0));
    r.smc.set_u8("Ftst", 1);
    assert!(r.control.busy());
    r.step(110);
    assert_eq!(r.smc.u8_of("Ftst"), Some(0));
    assert!(!r.control.status().unlock_not_back);
}

#[test]
fn a_fan_given_up_just_after_it_was_taken_stays_back() {
    let smc = FakeSmc::m3_pro();
    smc.lag_writes("F0Md", 3);
    smc.refuse("F0Tg", 0x86);
    let mut r = rig(smc);
    r.request(hold(0, 3000.0), 0);
    assert_eq!(r.fan(0), FanControl::Failed(ControlError::Refused(SmcError::Result(0x86))));
    r.smc.land_writes();
    assert_eq!(r.smc.u8_of("F0Md"), Some(0));
}

#[test]
fn a_fan_given_up_that_turns_manual_again_is_handed_back_again() {
    let smc = FakeSmc::m3_pro();
    smc.refuse("F0Tg", 0x86);
    let mut r = rig(smc);
    r.request(hold(0, 3000.0), 0);
    assert!(matches!(r.fan(0), FanControl::Failed(_)));
    r.smc.set_u8("F0Md", 1);
    r.step(110);
    assert_eq!(r.smc.u8_of("F0Md"), Some(0));
}

#[test]
fn a_fan_another_program_holds_well_after_anemo_handed_it_back_is_its() {
    let mut r = rig(FakeSmc::m3_pro());
    r.request(hold(0, 2000.0), 0);
    r.request(Request::Release { fan: 0 }, 10);
    r.smc.set_u8("F0Md", 1);
    r.request(hold(0, 2500.0), 10 + RECHECK_FOR.as_millis() as u64 + 1000);
    assert_eq!(r.fan(0), FanControl::Failed(ControlError::Busy));
    assert_eq!(r.smc.u8_of("F0Md"), Some(1));
}

#[test]
fn a_fan_taken_well_after_it_was_handed_back_is_left_to_whoever_took_it() {
    let mut r = rig(FakeSmc::m3_pro());
    r.request(hold(0, 2000.0), 0);
    r.request(Request::Release { fan: 0 }, 10);
    r.smc.set_u8("F0Md", 1);
    r.tick(10 + RECHECK_FOR.as_millis() as u64 + 1000);
    assert_eq!(r.smc.u8_of("F0Md"), Some(1), "another program's now");
}

#[test]
fn a_fan_never_held_is_not_handed_back_by_the_check() {
    let smc = FakeSmc::m3_pro();
    smc.set_u8("F0Md", 1);
    let mut r = rig(smc);
    r.tick(1000);
    assert_eq!(r.smc.u8_of("F0Md"), Some(1));
    assert!(r.smc.writes().is_empty());
}

#[test]
fn the_fans_fixed_together_each_stay_where_they_are() {
    let mut r = rig(FakeSmc::m3_pro());
    r.request(hold(0, 5000.0), 0);
    // Fan 1 turns at 1,495.2: 1,500 in hundreds.
    r.request(Request::FixAll, 10);
    assert_eq!(r.control.status().fans, [(0, held(5000.0)), (1, held(1500.0))]);
}

#[test]
fn the_fans_follow_their_curves_together() {
    let mut r = rig_at(70.0);
    let curves = vec![(0, crate::curve::Preset::Cool.curve()), (1, crate::curve::Preset::Quiet.curve())];
    r.request(Request::FollowAll { curves }, 0);
    // Each by its own curve: Cool at 70 °C asks for more than Quiet, which waits for 80 °C.
    let (FanControl::Following { target: cool }, FanControl::Following { target: quiet }) = (r.fan(0), r.fan(1)) else {
        panic!("{:?}", r.control.status().fans)
    };
    assert!(cool > 1350.0 && quiet == 1458.0, "{cool} {quiet}");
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

/// A Mac whose fans another anemo handed back just now: the system has not taken them back yet.
/// They read 0, and refuse all the same; once unlocked, for `tries` more tries.
fn just_handed_back(tries: u32) -> Rig {
    let smc = FakeSmc::m3_pro();
    smc.lock_manual(tries);
    smc.reclaim_late();
    smc.set_u8("F0Md", 0);
    smc.set_u8("F1Md", 0);
    rig(smc)
}

#[test]
fn a_fan_asked_for_just_after_it_was_handed_back_is_waited_for() {
    let mut r = rig(FakeSmc::m3_pro());
    r.smc.lock_manual(0);
    r.smc.reclaim_late();
    r.request(hold(0, 2000.0), 0);
    r.step(100);
    assert_eq!(r.fan(0), held(2000.0));
    r.request(Request::Release { fan: 0 }, 1000);
    let before = r.smc.writes().len();
    r.request(hold(0, 2500.0), 2500);
    assert_eq!(r.fan(0), FanControl::Taking { target: 2500.0 }, "refused, but not for good");
    r.step(2600);
    r.step(2700);
    assert_eq!(r.fan(0), FanControl::Taking { target: 2500.0 });
    assert_eq!(r.smc.writes().len(), before, "no unlock for a fan whose mode reads 0");
    r.smc.reclaim();
    r.step(2800);
    assert_eq!(r.smc.u8_of("Ftst"), Some(1), "the system has it, so it is unlocked");
    r.step(2900);
    assert_eq!(r.fan(0), held(2500.0));
    r.request(Request::Release { fan: 0 }, 5000);
    assert_eq!((r.smc.u8_of("F0Md"), r.smc.u8_of("Ftst")), (Some(0), Some(0)));
}

#[test]
fn a_fan_the_system_is_about_to_take_back_is_not_run_for_a_moment_before_that() {
    let mut r = rig(FakeSmc::m3_pro());
    r.smc.lock_manual(0);
    r.smc.reclaim_late();
    r.request(hold(0, 2000.0), 0);
    r.step(100);
    assert_eq!(modes(&r), [Some(1); 3]);
    // As the SMC does, it says of the unlock for a moment that it is still on.
    r.smc.lag_writes("Ftst", 3);
    r.request(Request::Release { fan: 0 }, 1000);
    // Until the system has it, it would take a mode write, and then take the fan back.
    r.smc.lock_manual(0);
    r.smc.set_u8("F0Md", 0);
    r.smc.set_u8("F1Md", 0);
    let before = r.written().len();
    r.request(hold(0, 2500.0), 1700);
    let taken = |r: &Rig| r.written()[before..].iter().any(|w| w.ends_with("Md=1"));
    for ms in [1800, 2400, 3000, 3900] {
        assert_eq!((r.fan(0), r.fan(1)), (FanControl::Taking { target: 2500.0 }, FanControl::System), "at {ms} ms");
        r.step(ms);
    }
    assert!(!taken(&r), "{:?}", r.written());
    r.smc.land_writes();
    r.smc.allow_writes_at_once("Ftst");
    r.smc.reclaim();
    r.step(4000);
    assert_eq!(r.smc.u8_of("Ftst"), Some(1), "at once when the system has it");
    r.step(4100);
    assert_eq!(modes(&r), [Some(1); 3]);
}

#[test]
fn a_fan_the_system_does_not_take_back_is_taken_after_a_few_seconds() {
    // Warm, the system runs its fans at mode 0, and lets one go for the asking.
    let warm = |then: Option<u64>| {
        let mut r = rig(FakeSmc::m3_pro());
        let then = then.map(|ms| r.at(ms));
        r.control = Controller::new(&*r.smc, &r.sampler.sample(r.t0), r.t0).unwrap().relocked_at(then);
        r
    };
    let mut r = warm(Some(0));
    r.request(hold(0, 2000.0), 1000);
    r.step(3900);
    assert!(r.smc.writes().is_empty());
    r.step(4000);
    assert_eq!((r.fan(0), modes(&r)), (held(2000.0), [Some(1), Some(0), Some(0)]), "with no unlock");
    // Long after the unlock, or without one, nothing is waited for.
    for then in [Some(0), None] {
        let mut r = warm(then);
        r.request(hold(0, 2000.0), 4000);
        assert_eq!(r.fan(0), held(2000.0), "{then:?}");
    }
    let mut r = rig(FakeSmc::m3_pro());
    r.request(hold(0, 2000.0), 0);
    r.request(Request::Release { fan: 0 }, 1000);
    r.request(hold(0, 2500.0), 1100);
    assert_eq!(r.fan(0), held(2500.0), "no unlock was needed here");
}

#[test]
fn the_wait_for_the_system_is_not_taken_off_the_unlock() {
    let mut r = just_handed_back(u32::MAX);
    r.request(hold(0, 3000.0), 0);
    let reclaimed = RECLAIM_TIMEOUT.as_millis() as u64 - 100;
    r.step(reclaimed - 100);
    r.smc.reclaim();
    r.step(reclaimed);
    r.step(reclaimed + 14_900);
    assert_eq!(r.fan(0), FanControl::Taking { target: 3000.0 });
    r.step(reclaimed + 15_000);
    assert_eq!(r.fan(0), FanControl::Failed(ControlError::Timeout));
    assert_eq!(r.smc.u8_of("Ftst"), Some(0), "the unlock is undone");
}

#[test]
fn a_fan_that_goes_on_refusing_without_being_held_is_given_up_as_refused() {
    let mut r = just_handed_back(0);
    r.request(hold(0, 3000.0), 0);
    let limit = RECLAIM_TIMEOUT.as_millis() as u64;
    r.step(limit - 100);
    assert_eq!(r.fan(0), FanControl::Taking { target: 3000.0 });
    r.step(limit);
    assert_eq!(r.fan(0), FanControl::Failed(ControlError::Refused(SmcError::Result(0x82))));
    assert_eq!(r.written(), ["F0Md=0"], "never an unlock");
}

#[test]
fn a_fan_another_program_takes_while_the_system_takes_it_back_is_left_to_it() {
    let mut r = just_handed_back(0);
    r.request(follow(0, crate::curve::Preset::Balanced), 0);
    r.smc.set_u8("F0Md", 1);
    r.smc.set_flt("F0Tg", 4000.0);
    r.step(100);
    assert_eq!(r.fan(0), FanControl::Failed(ControlError::Busy));
    r.step(200);
    assert!(r.control.release_all(&*r.smc));
    assert!(r.smc.writes().is_empty(), "nothing is written to its fan");
}

#[test]
fn a_fan_taken_while_another_is_being_unlocked_is_waited_for_as_long() {
    let smc = FakeSmc::m3_pro();
    smc.lock_manual(u32::MAX);
    // Another program's for now.
    smc.set_u8("F1Md", 1);
    smc.set_flt("F1Tg", 4000.0);
    let mut r = rig(smc);
    r.request(hold(0, 3000.0), 0);
    assert_eq!((r.smc.u8_of("Ftst"), r.fan(1)), (Some(1), FanControl::System));
    // The firmware lets go of both, and refuses for some seconds more.
    r.smc.set_u8("F0Md", 0);
    r.smc.set_u8("F1Md", 0);
    r.step(1000);
    assert!(matches!(r.fan(1), FanControl::Taking { .. }));
    let late = 1000 + RECLAIM_TIMEOUT.as_millis() as u64 + 1000;
    r.step(late);
    assert!(matches!(r.fan(1), FanControl::Taking { .. }), "Ftst is set: it gets the time of an unlock");
}

#[test]
fn a_resting_fan_that_reads_manual_again_just_after_it_was_handed_back_is_handed_back_again() {
    let mut r = rig(FakeSmc::m3_pro());
    r.request(hold(0, 2000.0), 0);
    r.request(Request::Release { fan: 0 }, 10);
    // The system rests it, and anemo's earlier write lands after all.
    r.smc.set_flt("F0Tg", 0.0);
    r.smc.set_u8("F0Md", 1);
    r.step(110);
    assert_eq!((r.smc.u8_of("F0Md"), r.fan(0)), (Some(0), FanControl::System));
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
    let tried = r.smc.refused_writes("F0Md");
    r.request(Request::Release { fan: 0 }, 150);
    assert_eq!(r.smc.refused_writes("F0Md"), tried + 1, "a fan already not back gets one quick try");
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
    assert_eq!((r.smc.u8_of("F0Md"), r.smc.u8_of("Ftst")), (Some(1), Some(1)), "the system runs none");
    r.request(Request::Release { fan: 1 }, 300);
    assert_eq!(modes(&r), [Some(3), Some(3), Some(0)], "back with the firmware");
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
fn a_held_fan_whose_target_reads_as_at_rest_is_taken_again() {
    // The system may write the target of a fan to 0 and leave its mode: it stops, held.
    let mut r = one_along();
    let along = r.fan(1);
    for s in 1..8 {
        r.tick(s * 1000);
    }
    let along_rpm = r.fan(1).target().unwrap();
    for (at, key, rpm) in [(8000, "F0Tg", 2000.0), (9000, "F1Tg", along_rpm)] {
        r.smc.set_flt(key, 0.0);
        r.tick(at);
        assert_eq!(r.smc.flt_of(key), Some(rpm as f32), "{key}, at the next reading");
    }
    assert_eq!((r.fan(0), modes(&r)), (held(2000.0), [Some(1); 3]));
    assert!(matches!((r.fan(1), along), (FanControl::Following { .. }, FanControl::Following { .. })));
    assert_eq!(r.control.status().along, [(1, 0)], "as before");
}

#[test]
fn the_guard_goes_by_the_target_that_reads_and_not_by_the_one_it_wrote() {
    let mut r = one_along();
    heat(&mut r, 101.0, 1, 10);
    assert_eq!((r.fan(0), r.fan(1)), (held(5349.0), following(5777.0)));
    // Again and again, for longer than a fan is taken again otherwise.
    for s in 10..60 {
        r.smc.set_flt("F0Tg", 0.0);
        r.smc.set_flt("F1Tg", 1458.0);
        r.tick(s * 1000);
        assert_eq!((r.smc.flt_of("F0Tg"), r.smc.flt_of("F1Tg")), (Some(5349.0), Some(5777.0)), "at {s} s");
    }
    assert_eq!((r.fan(0), r.fan(1)), (held(5349.0), following(5777.0)), "and not given up");
    // Cooler, but not cool enough for the guard to let go, a fan at rest is still seen.
    heat(&mut r, 92.0, 60, 75);
    assert!(r.control.status().guard.is_some());
    r.smc.set_flt("F0Tg", 0.0);
    r.tick(75_000);
    assert_eq!(r.smc.flt_of("F0Tg"), Some(5349.0));
}

#[test]
fn a_target_that_only_shows_late_is_not_taken_for_one_at_rest() {
    let mut r = one_held_by_the_unlock(|smc| {
        // As a resting fan's is until anemo's own shows, some readings later.
        smc.set_flt("F0Tg", 0.0);
        smc.lag_writes("F0Tg", 4);
    });
    for s in 1..5 {
        r.tick(s * 1000);
    }
    let taken = r.written().iter().filter(|w| *w == "F0Md=1").count();
    assert_eq!((r.fan(0), taken, r.smc.flt_of("F0Tg")), (held(2000.0), 1, Some(2000.0)));
}

#[test]
fn a_resting_fan_that_is_being_unlocked_is_not_counted_as_taken_back() {
    let smc = FakeSmc::m3_pro();
    smc.lock_manual(80);
    for fan in ["F0Tg", "F1Tg"] {
        smc.set_flt(fan, 0.0);
    }
    let mut r = rig(smc);
    r.request(hold(0, 2000.0), 0);
    for tenth in 1..=80 {
        r.tick(tenth * 100);
        assert!(matches!(r.fan(0), FanControl::Taking { .. }), "at {tenth}");
    }
    r.tick(8100);
    assert_eq!((r.fan(0), modes(&r)), (held(2000.0), [Some(1); 3]));
}

#[test]
fn a_target_another_program_sets_on_a_held_fan_is_not_fought_over() {
    let mut r = one_along();
    for s in 1..8 {
        r.tick(s * 1000);
    }
    for target in [1350.0, 3000.0] {
        r.smc.set_flt("F0Tg", target);
        for s in 8..12 {
            r.tick(s * 1000);
        }
        assert_eq!(r.smc.flt_of("F0Tg"), Some(target));
    }
}

#[test]
fn a_fan_the_system_keeps_at_rest_is_let_go_after_a_few_times() {
    let mut r = one_along();
    for n in 1..=MAX_RETAKES as u64 + 1 {
        assert_eq!(r.fan(0), held(2000.0), "time {n}");
        r.smc.set_flt("F0Tg", 0.0);
        r.tick(1000 + n * 6000);
    }
    assert_eq!(r.fan(0), FanControl::Failed(ControlError::TakenBack));
    assert_eq!((modes(&r), r.control.owns_any()), (BACK, false));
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

/// Both fans held, fan 1 on a curve, which the Mac took in its sleep and does not give back in a dark
/// wake: both have failed by 30 s.
fn lost_in_the_dark() -> Rig {
    let smc = smc_at(60.0);
    smc.lock_manual(0);
    let mut r = rig(smc);
    r.request(hold(0, 2500.0), 0);
    r.request(Request::Follow { fan: 1, curve: Preset::Balanced.curve() }, 0);
    r.step(100);
    assert!(matches!([r.fan(0), r.fan(1)], [FanControl::Held { .. }, FanControl::Following { .. }]));
    r.smc.set_u8("Ftst", 0);
    ["F0Md", "F1Md"].iter().for_each(|key| r.smc.set_u8(key, 0));
    r.smc.lock_manual(u32::MAX);
    let woke = r.at(1000);
    r.control.woke(woke);
    r.ticks(1, 30);
    assert_eq!([r.fan(0), r.fan(1)], [FanControl::Failed(ControlError::Timeout); 2]);
    assert_eq!(r.smc.u8_of("Ftst"), Some(0));
    r
}

impl Rig {
    /// A tick each second, `from` to `to`, with what it asks for again carried out. The seconds at
    /// which there was any.
    fn ticks(&mut self, from: u64, to: u64) -> Vec<u64> {
        let mut asked = Vec::new();
        for s in from..=to {
            self.tick(s * 1000);
            let again = self.control.again(self.at(s * 1000));
            if !again.is_empty() {
                asked.push(s);
            }
            for request in again {
                self.request(request, s * 1000);
            }
        }
        asked
    }

    fn wakes_for_its_user(&mut self, s: u64) {
        let now = self.at(s * 1000);
        self.control.awake(now);
    }
}

#[test]
fn a_fan_lost_in_the_dark_is_asked_for_again_as_it_was_once_the_mac_wakes_for_its_user() {
    let mut r = lost_in_the_dark();
    assert!(r.ticks(31, 3600).is_empty(), "not in the dark");
    r.smc.lock_manual(0);
    r.wakes_for_its_user(3600);
    assert_eq!(r.ticks(3601, 3700), [3630]);
    assert_eq!(r.fan(0), held(2500.0));
    assert!(matches!(r.fan(1), FanControl::Following { .. }), "{:?}", r.fan(1));
}

#[test]
fn it_is_asked_for_once_each_time_the_mac_wakes_for_its_user() {
    let mut r = lost_in_the_dark();
    r.wakes_for_its_user(100);
    assert_eq!(r.ticks(101, 4000), [130], "refused again, it is left at that");
    assert_eq!((r.fan(0), r.smc.u8_of("Ftst")), (FanControl::Failed(ControlError::Timeout), Some(0)));
    r.wakes_for_its_user(4000);
    assert_eq!(r.ticks(4001, 4020), [0; 0]);
    // Asleep again before it was due.
    let woke = r.at(4_020_000);
    r.control.woke(woke);
    assert!(r.ticks(4021, 5000).is_empty());
    r.wakes_for_its_user(5000);
    assert_eq!(r.ticks(5001, 5100), [5030]);
}

#[test]
fn while_no_temperature_reads_after_a_wake_it_waits_until_one_does() {
    let mut r = lost_in_the_dark();
    r.smc.lock_manual(0);
    GUARDED_KEYS.iter().for_each(|key| r.smc.set_flt(key, -3.1));
    r.wakes_for_its_user(50);
    assert!(r.ticks(51, 100).is_empty());
    GUARDED_KEYS.iter().for_each(|key| r.smc.set_flt(key, 60.0));
    assert_eq!(r.ticks(101, 110), [101]);
    assert_eq!(r.fan(0), held(2500.0));
}

#[test]
fn a_fan_given_back_or_held_elsewhere_is_not_asked_for_again() {
    let mut r = lost_in_the_dark();
    r.smc.lock_manual(0);
    r.request(Request::Release { fan: 0 }, 40_000);
    // Another program has fan 1 since.
    r.smc.set_u8("F1Md", 1);
    r.smc.set_flt("F1Tg", 3000.0);
    let written = r.written().len();
    r.wakes_for_its_user(50);
    r.ticks(51, 200);
    assert_eq!((r.fan(0), r.fan(1)), (FanControl::System, FanControl::Failed(ControlError::Busy)));
    assert_eq!(r.written().len(), written);
}

#[test]
fn a_failure_long_after_the_mac_woke_waits_for_the_user() {
    let mut r = lost_in_the_dark();
    r.smc.lock_manual(0);
    r.wakes_for_its_user(50);
    r.ticks(51, 200);
    assert_eq!(r.fan(0), held(2500.0));
    r.smc.set_u8("Ftst", 0);
    ["F0Md", "F1Md"].iter().for_each(|key| r.smc.set_u8(key, 0));
    r.smc.lock_manual(u32::MAX);
    assert!(r.ticks(201, 2000).is_empty());
    assert_eq!(r.fan(0), FanControl::Failed(ControlError::Timeout));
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

/// An SMC that will not tell about one key, though it has it.
struct Silent(FakeSmc, Key);

impl SmcIo for Silent {
    fn key_count(&self) -> Result<u32, SmcError> {
        self.0.key_count()
    }

    fn key_at(&self, index: u32) -> Result<Key, SmcError> {
        self.0.key_at(index)
    }

    fn key_info(&self, key: Key) -> Result<KeyInfo, SmcError> {
        if key == self.1 { Err(SmcError::Result(0x81)) } else { self.0.key_info(key) }
    }

    fn read_with(&self, key: Key, info: KeyInfo) -> Result<Vec<u8>, SmcError> {
        self.0.read_with(key, info)
    }

    fn write_with(&self, key: Key, info: KeyInfo, bytes: &[u8]) -> Result<(), SmcError> {
        self.0.write_with(key, info, bytes)
    }
}

#[test]
fn a_fan_the_smc_does_not_answer_for_does_not_count_as_back() {
    for name in ["F1Md", "Ftst"] {
        let key = Key::from_static(name);
        let results = hand_back_everything(&Silent(FakeSmc::m3_pro(), key));
        assert_eq!(results.len(), 3, "only keys the SMC does not have are left out");
        assert!(results.contains(&(key, Err(SmcError::Result(0x81)))), "{results:?}");
    }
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
fn an_unlock_that_will_not_go_back_is_tried_once_a_second_and_said() {
    let smc = FakeSmc::m3_pro();
    smc.lock_manual(0);
    let mut r = rig(smc);
    r.request(hold(0, 2000.0), 0);
    r.step(100);
    assert_eq!(r.fan(0), held(2000.0));
    r.smc.refuse("Ftst", 0x86);
    let tried = r.smc.refused_writes("Ftst");
    r.request(Request::Release { fan: 0 }, 200);
    assert_eq!(r.smc.refused_writes("Ftst"), tried + 1, "between samples the unlock gets one quick try");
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
fn a_new_curve_takes_effect_at_once_even_down() {
    use crate::curve::Preset;
    let mut r = rig(FakeSmc::m3_pro());
    r.request(follow(0, Preset::Cool), 0);
    let cool = r.fan(0).target().unwrap();
    r.request(follow(0, Preset::Quiet), 10);
    let quiet = r.fan(0).target().unwrap();
    assert!(quiet < cool - 500.0, "{quiet} vs {cool}");
}

/// Ticks once a second from `from_ms` until the guard lets go; the time it did.
fn tick_until_guard_lets_go(r: &mut Rig, from_ms: u64) -> u64 {
    let mut t = from_ms;
    for _ in 0..60 {
        t += 1000;
        r.tick(t);
        if r.control.status().guard.is_none() {
            return t;
        }
    }
    panic!("the guard never let go");
}

#[test]
fn a_spike_sends_every_held_fan_to_its_max_until_it_cools() {
    let mut r = rig(FakeSmc::m3_pro());
    r.request(hold(0, 1400.0), 0);
    r.request(hold(1, 1500.0), 0);
    r.smc.set_flt("Tp0b", 99.0);
    r.tick(1000);
    assert_eq!(r.fan(0), held(1400.0), "99 °C once is a spike under the spike line, and the average is low");
    r.smc.set_flt("Tp0b", 101.0);
    r.tick(2000);
    assert_eq!((r.fan(0), r.fan(1)), (held(5349.0), held(5777.0)));
    assert_eq!(r.control.status().guard, Some(Guard::Hot(101.0)));
    r.request(hold(0, 2000.0), 2500);
    assert_eq!(r.fan(0), held(5349.0), "no lower target while the guard holds");
    r.smc.set_flt("Tp0b", 83.8);
    let t = tick_until_guard_lets_go(&mut r, 2500);
    assert_eq!(r.fan(0), held(5349.0), "held fans stay at max for the user to lower");
    r.request(hold(0, 2000.0), t + 500);
    assert_eq!(r.fan(0), held(2000.0));
}

/// Fan 0 held at 2,000 rpm by the unlock; the firmware lets go of every fan then. What fan 1 does
/// is up to `before`.
fn one_held_by_the_unlock(before: impl FnOnce(&FakeSmc)) -> Rig {
    let smc = FakeSmc::m3_pro();
    smc.lock_manual(0);
    smc.set_u8("F1Md", 0);
    before(&smc);
    let mut r = rig(smc);
    r.request(hold(0, 2000.0), 0);
    r.step(100);
    assert_eq!((r.fan(0), r.smc.u8_of("Ftst")), (held(2000.0), Some(1)));
    r
}

/// The same, with fan 1 refused so far: nobody runs it.
fn one_nobody_runs() -> Rig {
    let r = one_held_by_the_unlock(|smc| smc.refuse("F1Md", 0x86));
    assert!(matches!(r.fan(1), FanControl::Failed(ControlError::Refused(_))), "{:?}", r.fan(1));
    r
}

/// The same, with fan 1 along on its curve.
fn one_along() -> Rig {
    let r = one_held_by_the_unlock(|_| {});
    assert_eq!((r.fan(1), modes(&r)), (following(balanced_rpm(&r)), [Some(1); 3]));
    assert_eq!(r.control.status().along, [(1, 0)]);
    r
}

fn modes(r: &Rig) -> [Option<u8>; 3] {
    ["F0Md", "F1Md", "Ftst"].map(|key| r.smc.u8_of(key))
}

/// Every fan with the firmware again.
const BACK: [Option<u8>; 3] = [Some(3), Some(3), Some(0)];

/// What Balanced asks of fan 1 at the start.
fn balanced_rpm(r: &Rig) -> f64 {
    let hottest = f64::from(r.smc.flt_of("Tp0c").unwrap());
    (1458.0 + crate::curve::Preset::Balanced.curve().fraction_at(hottest) * (5777.0 - 1458.0)).round()
}

#[test]
fn the_guard_covers_a_fan_nobody_runs_while_the_unlock_is_on() {
    let mut r = one_nobody_runs();
    r.smc.set_flt("Tp0b", 101.0);
    r.tick(1000);
    assert!(matches!(r.fan(1), FanControl::Failed(_)), "refused still");
    r.smc.allow("F1Md");
    r.tick(2000);
    assert_eq!((r.fan(0), r.fan(1)), (held(5349.0), following(5777.0)), "tried as long as it is hot");
    assert_eq!((modes(&r), r.smc.flt_of("F1Tg")), ([Some(1); 3], Some(5777.0)));
    r.smc.set_flt("Tp0b", 83.8);
    let t = tick_until_guard_lets_go(&mut r, 2000);
    r.tick(t + 1000);
    assert_eq!(r.fan(0), held(5349.0), "the user's, for the user to lower");
    assert!(r.fan(1).target().unwrap() < 5777.0 && r.fan(1).owned(), "on its curve from then: {:?}", r.fan(1));
}

/// Every CPU and GPU sensor reads `celsius` for the seconds from `from` to `to`.
fn heat(r: &mut Rig, celsius: f32, from: u64, to: u64) {
    for key in GUARDED_KEYS {
        r.smc.set_flt(key, celsius);
    }
    for s in from..to {
        r.tick(s * 1000);
    }
}

/// The case nothing answered before: one fan at a low speed the user set, which only the guard
/// raises, and the other left to a system that runs none meanwhile.
#[test]
fn with_one_fan_fixed_low_the_other_answers_to_heat_below_the_guard_and_both_at_it() {
    let mut r = one_along();
    r.request(hold(0, 1350.0), 200);
    heat(&mut r, 60.0, 1, 60);
    assert_eq!((r.fan(0), r.fan(1)), (held(1350.0), following(1458.0)));
    heat(&mut r, 92.0, 60, 100);
    assert_eq!(r.control.status().guard, None);
    assert_eq!(r.fan(0), held(1350.0), "as it was set");
    let answers = r.smc.flt_of("F1Tg").unwrap();
    assert!(answers > 3500.0, "as Balanced has it at 92 °C: {answers}");
    heat(&mut r, 97.0, 100, 120);
    assert_eq!((r.fan(0), r.fan(1)), (held(5349.0), following(5777.0)));
    assert_eq!((r.smc.flt_of("F0Tg"), r.smc.flt_of("F1Tg")), (Some(5349.0), Some(5777.0)));
}

/// The same when the second fan cannot be had: seen to be nobody's, and tried by the guard for as
/// long as it is hot.
#[test]
fn with_one_fan_fixed_low_the_guard_keeps_at_the_other_that_is_refused() {
    let mut r = one_held_by_the_unlock(|smc| smc.refuse("F1Md", 0x82));
    r.request(hold(0, 1350.0), 200);
    assert!(matches!(r.fan(1), FanControl::Taking { .. }), "as while the firmware lets go");
    heat(&mut r, 90.0, 1, 17);
    let status = r.control.status();
    assert_eq!((r.fan(1), status.with(1)), (FanControl::Failed(ControlError::Timeout), None));
    assert!(status.unlocked, "so it is not said to be the Mac's");
    assert_eq!(r.fan(0), held(1350.0), "the one asked for is kept");
    heat(&mut r, 97.0, 17, 30);
    assert_eq!((r.fan(0), r.fan(1)), (held(5349.0), FanControl::Taking { target: 5777.0 }));
    // Two more times it takes 15 s to give up, and is tried again at once.
    let tries = r.smc.refused_writes("F1Md");
    heat(&mut r, 97.0, 30, 65);
    assert!(r.smc.refused_writes("F1Md") >= tries + 30, "with every reading");
    r.smc.allow("F1Md");
    heat(&mut r, 97.0, 65, 68);
    assert_eq!((r.fan(1), r.smc.flt_of("F1Tg")), (following(5777.0), Some(5777.0)));
}

/// Warm, the system runs its fans and lets one go for the asking. As it cools it wants them at rest,
/// and takes them all; from then on it is all or none.
#[test]
fn as_the_mac_cools_a_fan_held_alone_is_unlocked_and_the_other_goes_along() {
    let mut r = rig(FakeSmc::m3_pro());
    r.request(follow(0, crate::curve::Preset::Balanced), 0);
    heat(&mut r, 80.0, 1, 30);
    let status = r.control.status();
    assert_eq!((modes(&r), status.unlocked, status.with(1)), ([Some(1), Some(0), Some(0)], false, None));
    r.smc.lock_manual(3);
    for n in 0..2 {
        r.smc.set_u8(&format!("F{n}Md"), 3);
        r.smc.set_flt(&format!("F{n}Tg"), 0.0);
    }
    heat(&mut r, 55.0, 30, 31);
    assert_eq!(r.smc.u8_of("Ftst"), Some(1), "at the next reading, not 5 s later");
    assert!(matches!((r.fan(0), r.fan(1)), (FanControl::Taking { .. }, FanControl::Taking { .. })));
    heat(&mut r, 55.0, 31, 36);
    assert_eq!((modes(&r), r.control.status().along), ([Some(1); 3], vec![(1, 0)]));
    // Warm again nothing changes: the system runs none while the unlock is on.
    heat(&mut r, 90.0, 36, 60);
    assert_eq!((modes(&r), r.control.status().along), ([Some(1); 3], vec![(1, 0)]));
    r.request(Request::Release { fan: 0 }, 61_000);
    assert_eq!(modes(&r), BACK);
}

#[test]
fn the_guard_has_every_fan_at_its_max_as_soon_as_the_firmware_lets_go() {
    let smc = FakeSmc::m3_pro();
    smc.lock_manual(3);
    let mut r = rig(smc);
    r.request(hold(0, 2000.0), 0);
    r.smc.set_flt("Tp0b", 101.0);
    r.tick(1000);
    assert_eq!((r.fan(0), r.fan(1)), (FanControl::Taking { target: 5349.0 }, FanControl::Taking { target: 5777.0 }));
    for ms in [1100, 1200, 1300] {
        r.step(ms);
    }
    assert_eq!((r.fan(0), r.fan(1)), (held(5349.0), following(5777.0)));
}

#[test]
fn the_guard_leaves_a_fan_that_the_system_or_another_program_runs() {
    // No unlock was needed: the system runs the other.
    let mut r = rig(FakeSmc::m3_pro());
    r.request(hold(0, 2000.0), 0);
    r.smc.set_flt("Tp0b", 101.0);
    r.tick(1000);
    assert_eq!((r.fan(0), r.fan(1), modes(&r)), (held(5349.0), FanControl::System, [Some(1), Some(0), Some(0)]));
    // Another program has it.
    let mut r = one_held_by_the_unlock(|smc| {
        smc.set_u8("F1Md", 1);
        smc.set_flt("F1Tg", 3000.0);
    });
    r.smc.set_flt("Tp0b", 101.0);
    r.tick(1000);
    assert_eq!((r.fan(1), r.smc.flt_of("F1Tg")), (FanControl::System, Some(3000.0)));
}

#[test]
fn while_a_fan_does_not_go_back_the_other_stays_on_its_curve() {
    let mut r = one_along();
    let before = r.smc.writes().len();
    r.smc.refuse("F0Md", 0x86);
    r.request(Request::Release { fan: 0 }, 1000);
    let cooler = balanced_rpm(&r);
    assert_eq!((r.fan(0), r.fan(1)), (FanControl::NotBack, following(cooler)));
    assert!(!r.written()[before..].contains(&"F1Md=0".to_string()), "without a stop");
    assert_eq!(r.control.status().along, [(1, 0)]);
    // It answers to heat below the guard, and to the guard.
    heat(&mut r, 94.0, 2, 30);
    assert_eq!(r.control.status().guard, None);
    assert!(r.fan(1).target().unwrap() > cooler + 500.0, "{:?}", r.fan(1));
    heat(&mut r, 97.0, 30, 50);
    assert_eq!(r.fan(1), following(5777.0));
    r.smc.allow("F0Md");
    r.tick(51_000);
    assert_eq!((modes(&r), r.control.owns_any()), (BACK, false), "and goes back once that one has");
}

#[test]
fn every_fan_given_back_while_one_does_not_go_the_other_is_not_left_to_nobody() {
    let mut r = one_along();
    r.smc.refuse("F0Md", 0x86);
    r.request(Request::ReleaseAll, 1000);
    assert_eq!(r.control.status().along, [(1, 0)]);
    assert!(matches!(r.fan(1), FanControl::Following { .. }));
    // Not as anemo ends: nobody would be there to speed it up.
    assert!(!r.control.release_all(&*r.smc));
    assert_eq!((r.fan(0), r.fan(1), r.smc.u8_of("F1Md")), (FanControl::NotBack, FanControl::System, Some(0)));
}

#[test]
fn a_fan_that_is_asked_for_takes_the_other_along_while_the_system_runs_none() {
    for request in [hold(0, 2000.0), follow(0, crate::curve::Preset::Cool)] {
        let smc = FakeSmc::m3_pro();
        smc.lock_manual(1);
        let mut r = rig(smc);
        r.request(Request::Curve { fan: 1, curve: ramp() }, 0);
        assert!(r.smc.writes().is_empty(), "a curve to go by takes no fan");
        r.request(request, 0);
        r.step(100);
        r.step(200);
        let ramp = (1458.0 + ramp().fraction_at(87.8) * (5777.0 - 1458.0)).round();
        assert!((r.fan(1).target().unwrap() - ramp).abs() <= 1.0, "on its own curve: {:?}", r.fan(1));
        assert!(matches!((r.fan(0), r.fan(1)), (f, FanControl::Following { .. }) if f.owned()));
        assert_eq!(modes(&r), [Some(1); 3]);
        let status = r.control.status();
        assert_eq!((status.with(1), status.with(0), status.unlocked), (Some(0), None, true));
    }
}

#[test]
fn whether_the_system_runs_none_goes_by_the_unlock_whoever_made_it_but_not_one_on_its_way_back() {
    let smc = FakeSmc::m3_pro();
    smc.lock_manual(0);
    let mut r = rig(smc);
    r.request(hold(0, 2000.0), 0);
    r.step(100);
    assert!(r.control.status().unlocked);
    r.smc.lag_writes("Ftst", 3);
    r.request(Request::Release { fan: 0 }, 1000);
    let status = r.control.status();
    assert_eq!((status.unlock_not_back, status.unlocked), (true, false), "a read still shows it set");
    r.smc.land_writes();
    r.step(2100);
    assert_eq!((r.control.status().unlock_not_back, r.control.status().unlocked), (false, false));
    // Another program's, long after.
    r.smc.land_writes();
    r.smc.set_u8("Ftst", 1);
    r.tick(20_000);
    assert!(r.control.status().unlocked && !r.control.owns_any());
}

#[test]
fn where_no_unlock_is_needed_each_fan_is_its_own() {
    let mut r = rig(FakeSmc::m3_pro());
    r.request(hold(0, 2000.0), 0);
    r.tick(1000);
    let status = r.control.status();
    assert_eq!((r.fan(1), status.along, status.unlocked), (FanControl::System, vec![], false));
    r.request(hold(1, 2000.0), 1500);
    r.request(Request::Release { fan: 0 }, 2000);
    assert_eq!((r.fan(0), modes(&r)), (FanControl::System, [Some(0), Some(1), Some(0)]));
    // Until the system takes them back, as it does when it cools: from then on it is all or none.
    r.smc.lock_manual(0);
    r.smc.set_u8("F1Md", 3);
    for ms in [7000, 7100, 7200] {
        r.tick(ms);
    }
    assert_eq!((r.fan(1), modes(&r)), (held(2000.0), [Some(1); 3]));
    assert_eq!(r.control.status().along, [(0, 1)]);
}

#[test]
fn a_mac_with_one_fan_has_none_to_take_along() {
    let smc = FakeSmc::m3_pro();
    smc.set_u8("FNum", 1);
    smc.lock_manual(0);
    let mut r = rig(smc);
    r.request(hold(0, 2000.0), 0);
    r.step(100);
    assert_eq!((r.fan(0), r.control.status().along), (held(2000.0), vec![]));
    r.request(Request::Release { fan: 0 }, 1000);
    assert_eq!(modes(&r), BACK);
}

#[test]
fn a_fan_given_back_while_another_is_held_goes_along_without_a_stop() {
    let mut r = one_along();
    r.request(hold(1, 4000.0), 200);
    assert_eq!((r.fan(1), r.control.status().along), (held(4000.0), vec![]), "asked for now");
    let before = r.smc.writes().len();
    r.request(Request::Release { fan: 0 }, 300);
    assert!(matches!(r.fan(0), FanControl::Following { .. }));
    assert_eq!(r.control.status().along, [(0, 1)]);
    assert!(r.written()[before..].iter().all(|w| w.starts_with("F0Tg")), "{:?}", r.written());
    r.request(Request::Release { fan: 0 }, 400);
    assert_eq!(r.control.status().along, [(0, 1)], "it stays so");
    r.request(Request::Release { fan: 1 }, 500);
    assert_eq!((modes(&r), r.control.owns_any()), (BACK, false), "none that was asked for is left");
}

#[test]
fn however_the_last_fan_asked_for_goes_the_other_goes_too() {
    type Goes = fn(&mut Rig);
    let ways: [(&str, Goes); 6] = [
        ("given back", |r| r.request(Request::Release { fan: 0 }, 1000)),
        ("all given back", |r| r.request(Request::ReleaseAll, 1000)),
        ("anemo ends", |r| assert!(r.control.release_all(&*r.smc))),
        ("a target is refused", |r| {
            r.smc.refuse("F0Tg", 0x86);
            r.request(hold(0, 3000.0), 1000);
        }),
        ("its last speed is refused by a curve", |r| {
            r.request(follow(0, crate::curve::Preset::Cool), 900);
            r.smc.refuse("F0Tg", 0x86);
            r.smc.set_flt("Tp0b", 94.0);
            r.tick(2000);
            r.tick(3000);
        }),
        ("the system keeps taking it back", |r| {
            for n in 1..=MAX_RETAKES as u64 + 1 {
                r.smc.set_u8("F0Md", 0);
                r.tick(1000 + n * 5000);
            }
            assert_eq!(r.fan(0), FanControl::Failed(ControlError::TakenBack));
        }),
    ];
    for (how, goes) in ways {
        let mut r = one_along();
        goes(&mut r);
        assert_eq!((modes(&r), r.control.owns_any()), (BACK, false), "{how}: {:?}", r.control.status());
        assert!(r.control.status().along.is_empty(), "{how}");
    }
}

#[test]
fn a_fan_asked_for_that_is_refused_for_good_does_not_leave_the_other_held() {
    let smc = FakeSmc::m3_pro();
    smc.lock_manual(u32::MAX);
    let mut r = rig(smc);
    r.request(hold(0, 2000.0), 0);
    // The firmware lets go of the other alone.
    r.smc.set_u8("F1Md", 1);
    r.step(100);
    assert!(matches!((r.fan(0), r.fan(1)), (FanControl::Taking { .. }, FanControl::Taking { .. })));
    r.smc.set_u8("F1Md", 0);
    r.step(15_100);
    assert_eq!(r.fan(0), FanControl::Failed(ControlError::Timeout));
    assert!(!r.control.owns_any());
    assert_eq!((r.smc.u8_of("F1Md"), r.smc.u8_of("Ftst")), (Some(3), Some(0)));
}

#[test]
fn when_no_temperature_reads_a_fan_taken_along_goes_back_with_the_other() {
    let smc = FakeSmc::m3_pro();
    smc.lock_manual(0);
    let mut r = rig_releasing(smc);
    r.request(hold(0, 2000.0), 0);
    r.step(100);
    assert_eq!(modes(&r), [Some(1); 3]);
    blind(&r);
    r.tick(1000);
    r.tick(2000);
    assert_eq!((modes(&r), r.control.owns_any()), (BACK, false));
    r.tick(10_000);
    assert_eq!(modes(&r), BACK, "and is not taken again");
}

#[test]
fn a_fan_that_cannot_go_along_does_not_cost_the_other_and_is_tried_ever_later() {
    let mut r = one_nobody_runs();
    let tries = |r: &Rig| r.smc.refused_writes("F1Md");
    let first = tries(&r);
    let status = r.control.status();
    assert_eq!((r.fan(0), status.unlocked, status.with(1)), (held(2000.0), true, None));
    let again = |r: &mut Rig, from: u64, to: u64| {
        let before = tries(r);
        for s in from..to {
            r.tick(s * 1000);
        }
        tries(r) - before
    };
    assert!(first > 0);
    assert_eq!(again(&mut r, 1, 60), 0, "not before ALONG_AGAIN");
    assert!(again(&mut r, 60, 62) > 0);
    assert_eq!(again(&mut r, 62, 170), 0, "then twice as long");
    r.smc.allow("F1Md");
    again(&mut r, 170, 183);
    assert!(matches!(r.fan(1), FanControl::Following { .. }), "{:?}", r.fan(1));
}

#[test]
fn a_fan_that_went_along_well_for_long_is_tried_again_as_soon_as_at_first() {
    let mut r = one_along();
    let mut s = 1;
    // Four failures, each after an hour of running well.
    for failure in 1..=4 {
        for _ in 0..60 {
            s += 60;
            r.tick(s * 1000);
        }
        assert!(matches!(r.fan(1), FanControl::Following { .. }), "failure {failure}");
        r.smc.refuse("F1Tg", 0x86);
        r.request(Request::Curve { fan: 1, curve: crate::curve::Preset::Cool.curve() }, s * 1000 + 100);
        assert!(matches!(r.fan(1), FanControl::Failed(ControlError::Refused(_))), "failure {failure}: {:?}", r.fan(1));
        r.smc.allow("F1Tg");
        s += 59;
        r.tick(s * 1000);
        assert!(!r.fan(1).owned(), "failure {failure}: not before ALONG_AGAIN");
        s += 2;
        r.tick(s * 1000);
        assert!(r.fan(1).owned(), "failure {failure}: {:?}", r.fan(1));
        r.request(Request::Curve { fan: 1, curve: crate::curve::Preset::Balanced.curve() }, s * 1000 + 100);
    }
}

#[test]
fn another_programs_fan_is_not_taken_along_until_it_is_free() {
    let mut r = one_held_by_the_unlock(|smc| {
        smc.set_u8("F1Md", 1);
        smc.set_flt("F1Tg", 3000.0);
    });
    r.tick(1000);
    assert_eq!((r.fan(1), r.smc.flt_of("F1Tg")), (FanControl::System, Some(3000.0)));
    // Asked for, it is said to be another's; that is no reason to wait once it is free.
    r.request(hold(1, 2000.0), 1500);
    assert_eq!(r.fan(1), FanControl::Failed(ControlError::Busy));
    r.smc.set_u8("F1Md", 0);
    r.tick(2000);
    assert!(matches!(r.fan(1), FanControl::Following { .. }));
}

#[test]
fn a_fan_that_goes_along_follows_an_edit_of_its_curve_and_goes_on_when_it_is_asked_for() {
    let mut r = one_along();
    r.request(Request::Curve { fan: 1, curve: ramp() }, 200);
    let hot = r.fan(1).target().unwrap();
    assert!(hot > balanced_rpm(&r) + 500.0, "at once: {hot}");
    // It eases down, and following that same curve from here on does not cut that short.
    for k in GUARDED_KEYS {
        r.smc.set_flt(k, 40.0);
    }
    for s in 1..=10 {
        r.tick(s * 1000);
    }
    let easing = r.fan(1).target().unwrap();
    assert!(easing < hot && easing > 2000.0, "{easing}");
    r.request(Request::Follow { fan: 1, curve: ramp() }, 10_100);
    assert_eq!((r.fan(1), r.control.status().along), (following(easing), vec![]));
    r.request(Request::Release { fan: 0 }, 10_200);
    assert_eq!(r.control.status().along, [(0, 1)], "now the first goes with it");
}

#[test]
fn without_a_temperature_no_fan_is_taken_along() {
    let mut r = one_nobody_runs();
    r.smc.allow("F1Md");
    cpu_gone(&r.smc);
    r.request(hold(0, 2500.0), 200);
    let before = r.smc.writes().len();
    let snap = r.sampler.sample(r.at(61_000));
    r.control.step(&*r.smc, Some(&snap), r.t0 + Duration::from_millis(61_000));
    assert!(!r.written()[before..].contains(&"F1Md=1".to_string()), "nothing could guard it");
}

#[test]
fn a_sustained_heat_trips_the_guard_through_the_average() {
    let mut r = rig_at(90.0);
    r.request(hold(0, 1400.0), 0);
    for k in GUARDED_KEYS {
        r.smc.set_flt(k, 97.0);
    }
    r.tick(1000);
    assert_eq!(r.control.status().guard, None, "the average lags a second of 97 °C");
    let mut tripped = None;
    for second in 2..=20 {
        r.tick(second * 1000);
        if r.control.status().guard.is_some() {
            tripped = Some(second);
            break;
        }
    }
    let second = tripped.expect("a sustained 97 °C trips the guard");
    assert!((5..=15).contains(&second), "within seconds: {second}");
    assert_eq!(r.fan(0), held(5349.0));
}

#[test]
fn the_guard_covers_a_fan_that_did_not_go_back() {
    let mut r = rig(FakeSmc::m3_pro());
    r.request(hold(0, 1400.0), 0);
    r.smc.refuse("F0Md", 0x86);
    r.request(Request::Release { fan: 0 }, 100);
    assert_eq!(r.fan(0), FanControl::NotBack);
    r.smc.set_flt("F0Tg", 1400.0);
    r.smc.set_flt("Tp0b", 101.0);
    r.tick(1000);
    assert_eq!(r.control.status().guard, Some(Guard::Hot(101.0)));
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
    r.smc.set_flt("Tp0c", 101.0);
    r.tick(41_000);
    assert_eq!(r.control.status().guard, Some(Guard::Hot(101.0)));
}

#[test]
fn a_blind_guard_turns_hot_when_the_sensors_read_warm_again_and_lets_go_when_cool() {
    let mut r = rig_at(93.0);
    r.request(hold(0, 1400.0), 0);
    for k in GUARDED_KEYS {
        r.smc.set_flt(k, -3.1);
    }
    r.tick(1000);
    r.tick(2000);
    assert_eq!(r.control.status().guard, Some(Guard::Blind));
    assert_eq!(r.fan(0), held(5349.0));
    r.smc.set_flt("Tp0a", 93.0);
    r.tick(3000);
    assert!(matches!(r.control.status().guard, Some(Guard::Hot(c)) if (c - 93.0).abs() < 0.5));
    r.smc.set_flt("Tp0a", 60.0);
    tick_until_guard_lets_go(&mut r, 3000);
    assert_eq!(r.fan(0), held(5349.0));
}

/// `rig`, handing the fans back when no CPU or GPU sensor reads.
fn rig_releasing(smc: FakeSmc) -> Rig {
    let mut r = rig(smc);
    r.control = r.control.with_blind(BlindPolicy::Release);
    r
}

/// No CPU or GPU sensor reads a temperature any more.
fn blind(r: &Rig) {
    for k in GUARDED_KEYS {
        r.smc.set_flt(k, -3.1);
    }
}

const BLIND: FanControl = FanControl::Failed(ControlError::Blind);

#[test]
fn a_blind_guard_that_releases_hands_every_fan_back_and_the_unlock() {
    let smc = FakeSmc::m3_pro();
    smc.lock_manual(0);
    let mut r = rig_releasing(smc);
    r.request(on_ramp(0), 0);
    r.request(hold(1, 2000.0), 0);
    r.step(100);
    assert!(matches!(r.fan(0), FanControl::Following { .. }), "{:?}", r.fan(0));
    assert_eq!((r.fan(1), r.smc.u8_of("Ftst")), (held(2000.0), Some(1)));
    blind(&r);
    r.tick(1000);
    assert!(r.fan(0).owned() && r.fan(1).owned(), "one blind sample is let pass");
    let before = r.written().len();
    r.tick(2000);
    assert_eq!((r.fan(0), r.fan(1)), (BLIND, BLIND));
    assert_eq!(r.control.status().guard, Some(Guard::Blind));
    assert_eq!(r.written()[before..], ["F0Md=0", "F1Md=0", "Ftst=0"], "and no fan sent to its maximum first");
    assert!(!r.control.owns_any());
    r.tick(3000);
    assert_eq!(r.control.status().guard, None, "nothing held, nothing to do");
    assert_eq!(r.fan(0), BLIND, "still says why");
}

#[test]
fn a_fan_being_taken_when_the_sensors_go_is_handed_back() {
    let smc = FakeSmc::m3_pro();
    smc.lock_manual(1000);
    let mut r = rig_releasing(smc);
    r.request(hold(0, 2000.0), 0);
    blind(&r);
    r.tick(1000);
    assert!(matches!(r.fan(0), FanControl::Taking { .. }), "{:?}", r.fan(0));
    r.tick(2000);
    assert_eq!(r.fan(0), BLIND);
    assert_eq!(r.smc.u8_of("Ftst"), Some(0));
    r.step(2100);
    assert_eq!(r.fan(0), BLIND, "not tried again");
}

#[test]
fn a_blind_hand_back_ends_at_0_when_writes_land_late() {
    let smc = FakeSmc::m3_pro();
    smc.lag_writes("F0Md", 3);
    smc.lag_writes("F1Md", 3);
    let mut r = rig_releasing(smc);
    r.request(on_ramp(0), 0);
    r.request(on_ramp(1), 0);
    blind(&r);
    r.tick(1000);
    r.tick(2000);
    r.smc.land_writes();
    assert_eq!((r.smc.u8_of("F0Md"), r.smc.u8_of("F1Md")), (Some(0), Some(0)));
    assert_eq!((r.fan(0), r.fan(1)), (BLIND, BLIND));
}

#[test]
fn a_fan_that_will_not_go_back_when_blind_is_left_fast_and_retried() {
    let mut r = rig_releasing(FakeSmc::m3_pro());
    r.request(hold(0, 1400.0), 0);
    r.smc.refuse("F0Md", 0x86);
    blind(&r);
    r.tick(1000);
    r.tick(2000);
    assert_eq!(r.fan(0), FanControl::NotBack);
    assert_eq!(r.smc.flt_of("F0Tg"), Some(5349.0));
    let tried = r.smc.refused_writes("F0Md");
    r.tick(3000);
    assert_eq!(r.smc.refused_writes("F0Md"), tried + 1, "one quick try a sample from then on");
    r.smc.allow("F0Md");
    r.tick(4000);
    assert_eq!((r.fan(0), r.smc.u8_of("F0Md")), (FanControl::System, Some(0)));
}

#[test]
fn a_guard_that_releases_when_blind_still_sends_a_hot_fan_to_its_max() {
    let mut r = rig_releasing(FakeSmc::m3_pro());
    r.request(hold(0, 1400.0), 0);
    r.smc.set_flt("Tp0b", 101.0);
    r.tick(1000);
    assert_eq!(r.fan(0), held(5349.0));
    assert_eq!(r.control.status().guard, Some(Guard::Hot(101.0)));
    blind(&r);
    r.tick(2000);
    assert_eq!(r.fan(0), held(5349.0), "one blind sample changes nothing");
    r.tick(3000);
    assert_eq!(r.fan(0), BLIND);
}

#[test]
fn after_a_blind_hand_back_a_fan_can_follow_again_once_the_sensors_read() {
    let mut r = rig_releasing(smc_at(60.0));
    r.request(on_ramp(0), 0);
    blind(&r);
    r.tick(1000);
    r.tick(2000);
    assert_eq!(r.fan(0), BLIND);
    r.request(on_ramp(0), 2500);
    r.tick(3000);
    assert_eq!((r.fan(0), r.smc.u8_of("F0Md")), (BLIND, Some(0)), "still blind: back at the next sample");
    for k in GUARDED_KEYS {
        r.smc.set_flt(k, 60.0);
    }
    r.tick(4000);
    assert_eq!(r.fan(0), BLIND, "the controller does not take it again by itself");
    r.request(on_ramp(0), 4500);
    r.tick(5000);
    r.tick(6000);
    assert_eq!(r.fan(0), following(ramp_rpm(60.0)));
    assert_eq!(r.control.status().guard, None);
}

/// A curve from a minimum at 45 °C to the maximum at 90 °C.
fn ramp() -> crate::curve::Curve {
    use crate::curve::{Curve, Point};
    Curve::new(vec![Point::new(45.0, 0.0), Point::new(60.0, 0.25), Point::new(75.0, 0.6), Point::new(90.0, 1.0)])
        .unwrap()
}

fn on_ramp(fan: u8) -> Request {
    Request::Follow { fan, curve: ramp() }
}

/// The rpm `ramp` asks of fan 0 at `celsius`.
fn ramp_rpm(celsius: f64) -> f64 {
    (1350.0 + ramp().fraction_at(celsius) * (5349.0 - 1350.0)).round()
}

#[test]
fn a_fan_follows_its_curve_from_the_hottest_cpu_or_gpu_sensor() {
    let mut r = rig(FakeSmc::m3_pro());
    // The hottest is Tp0c at 87.8 °C.
    r.request(on_ramp(0), 0);
    assert_eq!(r.fan(0), following(ramp_rpm(87.8)));
    assert_eq!(r.smc.u8_of("F0Md"), Some(1));
    assert_eq!(r.smc.flt_of("F0Tg"), Some(ramp_rpm(87.8) as f32));
}

#[test]
fn a_curve_follows_the_average_up_and_eases_down() {
    let mut r = rig_at(50.0);
    r.request(on_ramp(0), 0);
    let low = ramp_rpm(50.0);
    assert_eq!(r.fan(0), following(low));
    // A burst of one second moves the average, and the fan, only a little.
    r.smc.set_flt("Tp0a", 90.0);
    r.tick(1000);
    let after_burst = r.fan(0).target().unwrap();
    // The average moves 18% of the way (57 °C), not to 90 °C (which would ask for 5,349).
    assert!(after_burst > low && after_burst < 2500.0, "{after_burst}");
    // Sustained, the fan climbs to near its maximum.
    for second in 2..=40 {
        r.tick(second * 1000);
    }
    let high = r.fan(0).target().unwrap();
    assert!(high > 5200.0, "{high}");
    // Back to 50 °C: down by no more than 50 rpm a second.
    r.smc.set_flt("Tp0a", 50.0);
    let mut last = high;
    for second in 41..=60 {
        r.tick(second * 1000);
        let now = r.fan(0).target().unwrap();
        assert!(now <= last && last - now <= 51.0, "{last} → {now}");
        last = now;
    }
    for second in 61..=400 {
        r.tick(second * 1000);
    }
    let settled = r.fan(0).target().unwrap();
    assert!(
        (settled - low).abs() < CURVE_MIN_CHANGE,
        "it settles on the curve, within what is worth writing: {settled}"
    );
}

#[test]
fn easing_down_still_happens_at_a_quarter_second_interval() {
    let mut r = rig_at(90.0);
    r.request(on_ramp(0), 0);
    assert_eq!(r.fan(0), following(5349.0));
    for k in GUARDED_KEYS {
        r.smc.set_flt(k, 50.0);
    }
    // 50 rpm a second is 12.5 rpm a quarter second, under the 25 rpm worth writing.
    for quarter in 1..=40 {
        r.tick(quarter * 250);
    }
    let after_ten_seconds = r.fan(0).target().unwrap();
    assert!((4840.0..=4860.0).contains(&after_ten_seconds), "{after_ten_seconds}");
}

#[test]
fn small_wobbles_are_not_written() {
    let mut r = rig(FakeSmc::m3_pro());
    r.request(on_ramp(0), 0);
    let writes = r.smc.writes().len();
    r.smc.set_flt("Tp0c", 88.5);
    r.tick(1000);
    assert_eq!(r.smc.writes().len(), writes);
}

#[test]
fn the_guard_overrides_a_curve_then_lets_it_ease_back() {
    use crate::curve::Preset;
    let mut r = rig(FakeSmc::m3_pro());
    r.request(follow(1, Preset::Quiet), 0);
    assert!(r.fan(1).target().unwrap() < 2000.0);
    r.smc.set_flt("Tp0b", 101.0);
    r.tick(1000);
    assert_eq!(r.fan(1), following(5777.0));
    r.smc.set_flt("Tp0b", 83.8);
    tick_until_guard_lets_go(&mut r, 1000);
    assert_eq!(r.fan(1), following(5727.0), "eases down from max once the guard let go");
}

#[test]
fn a_curve_sent_while_the_guard_holds_keeps_the_fan_at_max() {
    use crate::curve::Preset;
    let mut r = rig(FakeSmc::m3_pro());
    r.request(follow(1, Preset::Cool), 0);
    r.smc.set_flt("Tp0b", 101.0);
    r.tick(1000);
    r.smc.set_flt("Tp0b", 92.0);
    r.tick(2000);
    assert!(r.control.status().guard.is_some());
    r.request(follow(1, Preset::Quiet), 2100);
    assert_eq!(r.fan(1), following(5777.0));
}

#[test]
fn recovery_leaves_a_fan_that_will_not_go_back_at_its_maximum() {
    let smc = FakeSmc::m3_pro();
    for key in ["F0Md", "F1Md"] {
        smc.set_u8(key, 1);
    }
    smc.set_flt("F0Tg", 1500.0);
    smc.refuse("F0Md", 0x86);
    let results = hand_back_everything(&smc);
    assert!(results[0].1.is_err());
    assert_eq!(smc.flt_of("F0Tg"), Some(5349.0));
    assert_eq!(smc.flt_of("F1Tg"), Some(1458.0), "one that went back is left alone");
}

/// A controller for what a killed anemo left: the keys that would not go back.
fn recovering(smc: &Arc<FakeSmc>, stuck: &[&'static str], now: Instant) -> Controller {
    let snapshot = Sampler::discover(smc.clone()).unwrap().sample(now);
    let stuck: Vec<Key> = stuck.iter().map(|k| Key::from_static(k)).collect();
    Controller::recovering(smc, &snapshot, now, &stuck)
}

/// `key`, left stuck by a killed anemo, is tried until it goes back.
fn tried_until_back(key: &'static str, unranged: bool) {
    let now = Instant::now();
    let at = |ms| now + Duration::from_millis(ms);
    let smc = Arc::new(FakeSmc::m3_pro());
    // No temperature reads: that does not keep a fan from going back.
    for sensor in ["Tp0a", "Tp0b", "Tp0c", "Te05", "Te0H", "Tg0U", "Tg0V"] {
        smc.remove(sensor);
    }
    smc.set_u8(key, 1);
    smc.refuse(key, 0x86);
    if unranged {
        smc.remove("F1Mn");
    }
    let mut control = recovering(&smc, &[key], now);
    assert!(control.busy(), "{key}");
    let status = control.status();
    match key {
        "Ftst" => assert!(status.unlock_not_back),
        _ => {
            let fan = if unranged { 1 } else { 0 };
            assert_eq!(status.fan(fan), Some(FanControl::NotBack));
            assert!(control.owns_any());
        }
    }
    control.step(&smc, None, at(1000));
    assert!(!control.release_all(&smc), "{key} is still not back");
    smc.allow(key);
    control.step(&smc, None, at(5000));
    assert_eq!(smc.u8_of(key), Some(0), "{key}");
    assert!(!control.owns_any() && !control.status().unlock_not_back, "{key}");
    assert!(control.release_all(&smc));
}

#[test]
fn a_fan_a_killed_anemo_left_stuck_is_tried_until_it_goes_back() {
    tried_until_back("F0Md", false);
}

#[test]
fn a_stuck_fan_that_cannot_be_controlled_is_handed_back_all_the_same() {
    tried_until_back("F1Md", true);
}

#[test]
fn an_unlock_a_killed_anemo_left_stuck_is_tried_until_it_goes_back() {
    tried_until_back("Ftst", false);
}

#[test]
fn without_a_temperature_no_fan_is_newly_taken_but_a_stuck_one_is_still_tried() {
    let now = Instant::now();
    let smc = FakeSmc::m3_pro();
    for sensor in ["Tp0a", "Tp0b", "Tp0c", "Te05", "Te0H", "Tg0U", "Tg0V"] {
        smc.remove(sensor);
    }
    smc.set_u8("F0Md", 1);
    smc.refuse("F0Md", 0x86);
    let smc = Arc::new(smc);
    let mut control = recovering(&smc, &["F0Md"], now);
    let curve = crate::curve::Preset::Balanced.curve();
    for request in [
        Request::Follow { fan: 1, curve: curve.clone() },
        hold(1, 3000.0),
        Request::HoldAll { rpm: 3000.0 },
        Request::Step { fan: 1, by: 100.0 },
        Request::FollowAll { curves: vec![(0, curve.clone()), (1, curve.clone())] },
    ] {
        control.request(&smc, request, now);
        assert_eq!(control.status().fan(1), Some(BLIND));
        assert_eq!(control.status().fan(0), Some(FanControl::NotBack));
    }
    assert_eq!(smc.u8_of("F1Md"), Some(0));
    assert!(smc.writes().iter().all(|(key, _)| !key.starts_with("F1")), "{:?}", smc.writes());
    smc.allow("F0Md");
    control.step(&smc, None, now + Duration::from_secs(1));
    assert_eq!(control.status().fan(0), Some(FanControl::System));
    // Once a temperature reads, a fan can be taken.
    smc.set_flt("Tp0a", 60.0);
    let later = now + Duration::from_secs(2);
    let snapshot = Sampler::discover(smc.clone()).unwrap().sample(later);
    control.step(&smc, Some(&snapshot), later);
    control.request(&smc, hold(1, 3000.0), later);
    assert_eq!(control.status().fan(1), Some(held(3000.0)));
}

#[test]
fn another_apps_fan_is_left_alone_while_a_stuck_one_is_tried() {
    let now = Instant::now();
    let smc = Arc::new(FakeSmc::m3_pro());
    smc.set_u8("F0Md", 1);
    smc.refuse("F0Md", 0x86);
    let mut control = recovering(&smc, &["F0Md"], now);
    smc.set_u8("F1Md", 1);
    for s in 1..5 {
        control.step(&smc, None, now + Duration::from_secs(s));
    }
    assert_eq!(smc.u8_of("F1Md"), Some(1));
}

const CPU_KEYS: [&str; 5] = ["Tp0a", "Tp0b", "Tp0c", "Te05", "Te0H"];

/// No CPU sensor reads any more; the GPU's read a cool 40 °C.
fn cpu_gone(smc: &FakeSmc) {
    for k in CPU_KEYS {
        smc.set_flt(k, -3.1);
    }
    for k in ["Tg0U", "Tg0V"] {
        smc.set_flt(k, 40.0);
    }
}

#[test]
fn a_cool_gpu_does_not_stand_in_for_a_cpu_that_stopped_reading() {
    let mut r = rig_at(80.0);
    r.request(on_ramp(0), 0);
    let target = r.fan(0).target();
    cpu_gone(&r.smc);
    r.tick(1000);
    assert_eq!((r.fan(0).target(), r.control.status().guard), (target, None), "one such sample is let pass");
    r.tick(2000);
    assert_eq!(r.control.status().guard, Some(Guard::Blind));
    assert_eq!(r.fan(0), following(5349.0));
    r.tick(60_000);
    assert_eq!(r.fan(0), following(5349.0), "nor does it let go by the GPU");
    r.request(hold(1, 2000.0), 60_100);
    assert_eq!(r.fan(1), BLIND, "and no other fan is taken");
    // With the policy that releases: back to the Mac.
    let mut r = rig_releasing(smc_at(80.0));
    r.request(on_ramp(0), 0);
    cpu_gone(&r.smc);
    r.tick(1000);
    assert!(r.fan(0).owned());
    r.tick(2000);
    assert_eq!((r.fan(0), r.smc.u8_of("F0Md")), (BLIND, Some(0)));
}

#[test]
fn cpu_sensors_that_miss_one_sample_in_two_never_trip_the_guard() {
    let mut r = rig_at(80.0);
    r.request(on_ramp(0), 0);
    for s in 1..60 {
        if s % 2 == 0 {
            r.smc.set_flt("Tp0a", 80.0);
        } else {
            cpu_gone(&r.smc);
        }
        r.tick(s * 1000);
        assert_eq!(r.control.status().guard, None);
    }
    assert!(r.fan(0).target().is_some_and(|t| t > ramp_rpm(75.0)), "nor slow the fan by the GPU: {:?}", r.fan(0));
}

#[test]
fn a_hot_gpu_still_trips_the_guard_at_once_while_the_cpu_does_not_read() {
    let mut r = rig_releasing(smc_at(60.0));
    r.request(hold(0, 1400.0), 0);
    cpu_gone(&r.smc);
    r.smc.set_flt("Tg0U", 101.0);
    r.tick(1000);
    assert_eq!((r.fan(0), r.control.status().guard), (held(5349.0), Some(Guard::Hot(101.0))));
}

#[test]
fn a_mac_without_cpu_sensors_goes_by_its_gpus() {
    let smc = smc_at(40.0);
    CPU_KEYS.iter().for_each(|k| smc.remove(k));
    let mut r = rig(smc);
    r.request(on_ramp(0), 0);
    for s in 1..10 {
        r.tick(s * 1000);
    }
    assert_eq!((r.fan(0), r.control.status().guard), (following(ramp_rpm(40.0)), None));
}

#[test]
fn a_gpu_that_stops_reading_is_not_missed_while_the_cpu_reads() {
    let mut r = rig_at(60.0);
    r.request(on_ramp(0), 0);
    for k in ["Tg0U", "Tg0V"] {
        r.smc.set_flt(k, -3.1);
    }
    for s in 1..10 {
        r.tick(s * 1000);
    }
    assert_eq!((r.fan(0), r.control.status().guard), (following(ramp_rpm(60.0)), None));
}

#[test]
fn cpu_sensors_that_are_silent_from_the_start_are_missed_too() {
    let smc = smc_at(60.0);
    cpu_gone(&smc);
    let mut sampler = Sampler::discover(Arc::new(smc)).unwrap();
    let now = Instant::now();
    let snapshot = sampler.sample(now);
    assert!(snapshot.cpu_lost);
    assert!(Controller::new(sampler.smc(), &snapshot, now).is_none(), "the GPU alone guards nothing");
    // Nor does the SMC telling nothing of them make it a Mac without.
    let smc = smc_at(40.0);
    CPU_KEYS[1..].iter().for_each(|k| smc.remove(k));
    let mut sampler = Sampler::discover(Silent(smc, Key::from_static(CPU_KEYS[0]))).unwrap();
    assert!(sampler.sample(now).cpu_lost);
}

#[test]
fn at_a_short_interval_a_blink_of_the_sensors_is_let_pass() {
    // The first silent sample, and how long after it the guard acts.
    for (interval, acts) in [(250, 750), (500, 1000), (1000, 1000), (990, 990)] {
        let mut r = rig_at(60.0);
        r.request(hold(0, 1400.0), 0);
        blind(&r);
        let mut at = 1000;
        while r.control.status().guard.is_none() {
            r.tick(at);
            at += interval;
        }
        assert_eq!(at - interval - 1000, acts, "every {interval} ms");
    }
    // Each blink is counted for itself.
    let mut r = rig_at(60.0);
    r.request(hold(0, 1400.0), 0);
    for s in 0..40 {
        if s % 4 == 3 {
            r.smc.set_flt("Tp0a", 60.0);
        } else {
            blind(&r);
        }
        r.tick(1000 + s * 250);
        assert_eq!(r.control.status().guard, None);
    }
}

#[test]
fn a_speed_that_is_no_number_leaves_a_fan_on_its_curve() {
    for there in [true, false] {
        for no_number in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            for request in [hold(0, no_number), Request::Step { fan: 0, by: no_number }] {
                let mut r = rig_at(60.0);
                if !there {
                    r.control = r.control.unattended();
                }
                r.request(on_ramp(0), 0);
                let on_its_curve = r.fan(0);
                r.request(request, 100);
                heat(&mut r, 101.0, 1, 2);
                assert_eq!(r.fan(0), following(5349.0));
                heat(&mut r, 60.0, 2, 120);
                assert_eq!(r.fan(0), on_its_curve);
            }
        }
    }
}

/// A rig with no one there to lower a fan, every CPU and GPU sensor at 60 °C.
fn rig_unattended() -> Rig {
    unattended(smc_at(60.0))
}

fn unattended(smc: FakeSmc) -> Rig {
    let mut r = rig(smc);
    r.control = r.control.unattended();
    r
}

/// The guard acts at second `s`, and lets go at the next, back at 60 °C.
fn trip(r: &mut Rig, s: u64) {
    // A sample just before, so the average only starts toward the heat.
    heat(r, 60.0, s - 1, s);
    heat(r, 101.0, s, s + 1);
    assert!(matches!(r.control.status().guard, Some(Guard::Hot(_))), "at {s} s");
    heat(r, 60.0, s + 1, s + 2);
    assert_eq!(r.control.status().guard, None, "at {s} s");
}

/// The guard has acted three times, at 1, 201 and 401 s, on fan 0 held at 1,400.
fn tripped_too_often() -> Rig {
    let mut r = rig_unattended();
    r.request(hold(0, 1400.0), 0);
    for s in [1, 201, 401] {
        assert!(!r.control.status().kept_at_max, "before {s} s");
        trip(&mut r, s);
        heat(&mut r, 60.0, s + 2, s + 200);
    }
    r
}

#[test]
fn an_unattended_fan_eases_back_to_its_speed_once_the_guard_lets_go() {
    let mut r = rig_unattended();
    r.request(hold(0, 2030.0), 0);
    heat(&mut r, 97.0, 1, 30);
    assert_eq!((r.fan(0), r.control.status().fixed(0)), (held(5349.0), Some(2030.0)));
    // Warm still: the guard holds until the average is below 90 °C.
    heat(&mut r, 91.0, 30, 90);
    assert_eq!(r.fan(0), held(5349.0));
    for key in GUARDED_KEYS {
        r.smc.set_flt(key, 80.0);
    }
    let start = tick_until_guard_lets_go(&mut r, 89_000);
    let mut before = r.fan(0).target().unwrap();
    assert_eq!(before, 5299.0, "a second's worth, not at once");
    let mut took = 0;
    while before > 2030.0 {
        took += 1;
        r.tick(start + took * 1000);
        let target = r.fan(0).target().unwrap();
        assert!(target < before && before - target <= 50.0 && target >= 2030.0, "{before} to {target}");
        assert_eq!(r.smc.flt_of("F0Tg"), Some(target as f32));
        assert_eq!(r.control.status().fixed(0), Some(2030.0));
        before = target;
    }
    // The last step is less than is written else.
    assert_eq!((took, r.fan(0)), (66, held(2030.0)));
    let written = r.written().len();
    heat(&mut r, 80.0, 300, 330);
    assert_eq!(r.written().len(), written, "and stays there");
}

#[test]
fn attended_a_fan_stays_at_its_max_and_no_speed_is_told_apart() {
    let mut r = rig_at(60.0);
    r.request(hold(0, 2000.0), 0);
    for s in [1, 11, 21, 31] {
        trip(&mut r, s);
        assert_eq!(r.fan(0), held(5349.0));
    }
    heat(&mut r, 60.0, 33, 100);
    let status = r.control.status();
    assert_eq!((r.fan(0), status.fixed, status.kept_at_max), (held(5349.0), vec![], false));
}

#[test]
fn a_speed_asked_for_while_the_guard_acts_is_the_one_a_fan_eases_back_to() {
    let mut r = rig_unattended();
    r.request(hold(0, 2000.0), 0);
    heat(&mut r, 101.0, 1, 2);
    r.request(hold(0, 3000.0), 1100);
    assert_eq!((r.fan(0), r.control.status().fixed(0)), (held(5349.0), Some(3000.0)));
    // A step goes from the speed asked for, not from the maximum the guard set.
    r.request(Request::Step { fan: 0, by: 100.0 }, 1200);
    assert_eq!((r.fan(0), r.control.status().fixed(0)), (held(5349.0), Some(3100.0)));
    r.request(Request::FixAll, 1300);
    assert_eq!(r.control.status().fixed(0), Some(3100.0));
    r.request(Request::Release { fan: 1 }, 1400);
    heat(&mut r, 60.0, 2, 60);
    assert_eq!(r.fan(0), held(3100.0));
    // Another speed counts at once, as ever.
    trip(&mut r, 60);
    r.request(hold(0, 1800.0), 61_500);
    assert_eq!(r.fan(0), held(1800.0));
}

#[test]
fn asked_for_the_same_speed_over_and_over_a_fan_eases_down_all_the_same() {
    let mut r = rig_unattended();
    r.request(hold(0, 2000.0), 0);
    heat(&mut r, 101.0, 1, 2);
    for key in GUARDED_KEYS {
        r.smc.set_flt(key, 60.0);
    }
    // Every 200 ms, 10 rpm at a time: less than is worth a write.
    for n in 1..=100 {
        r.tick(1000 + n * 200);
        r.request(hold(0, 2000.0), 1000 + n * 200 + 50);
    }
    let target = r.fan(0).target().unwrap();
    assert!((4349.0..=4399.0).contains(&target), "20 s at 50 rpm/s: {target}");
}

#[test]
fn the_fans_held_together_ease_back_together_under_the_unlock() {
    let smc = smc_at(60.0);
    smc.lock_manual(0);
    let mut r = unattended(smc);
    r.request(Request::HoldAll { rpm: 2000.0 }, 0);
    r.step(100);
    assert_eq!((r.fan(0), r.fan(1), modes(&r)), (held(2000.0), held(2000.0), [Some(1); 3]));
    heat(&mut r, 101.0, 1, 2);
    assert_eq!((r.fan(0), r.fan(1)), (held(5349.0), held(5777.0)));
    r.request(Request::StepAll { by: -100.0 }, 1500);
    assert_eq!(r.control.status().fixed, [(0, 1900.0), (1, 1900.0)]);
    let before = r.written().len();
    heat(&mut r, 60.0, 2, 90);
    assert_eq!((r.fan(0), r.fan(1), modes(&r)), (held(1900.0), held(1900.0), [Some(1); 3]));
    assert!(r.written()[before..].iter().all(|w| w.contains("Tg=")), "only targets are written");
}

#[test]
fn a_fan_along_with_an_unattended_one_keeps_to_its_curve() {
    let smc = smc_at(60.0);
    smc.lock_manual(0);
    let mut r = unattended(smc);
    r.request(hold(0, 2000.0), 0);
    r.step(100);
    r.tick(200);
    assert_eq!(r.control.status().along, [(1, 0)]);
    let on_its_curve = r.fan(1);
    for s in [1, 101, 201] {
        trip(&mut r, s);
        heat(&mut r, 60.0, s + 2, s + 100);
    }
    let status = r.control.status();
    assert!(status.kept_at_max);
    assert_eq!((r.fan(0), status.fixed), (held(5349.0), vec![(0, 2000.0)]));
    assert_eq!(r.fan(1), on_its_curve, "it answers to heat by itself");
}

#[test]
fn an_unattended_fan_given_back_while_the_other_is_held_has_no_speed_of_its_own_any_more() {
    let smc = smc_at(60.0);
    smc.lock_manual(0);
    let mut r = unattended(smc);
    r.request(Request::HoldAll { rpm: 2000.0 }, 0);
    r.step(100);
    r.request(Request::Release { fan: 1 }, 200);
    let status = r.control.status();
    assert!(matches!(r.fan(1), FanControl::Following { .. }), "{:?}", r.fan(1));
    assert_eq!((status.along, status.fixed), (vec![(1, 0)], vec![(0, 2000.0)]));
}

#[test]
fn a_fan_the_guard_had_to_speed_up_three_times_stays_at_its_max_until_it_is_cool_for_long() {
    let mut r = tripped_too_often();
    let status = r.control.status();
    assert_eq!((r.fan(0), status.fixed(0), status.guard), (held(5349.0), Some(1400.0), None));
    assert!(status.kept_at_max);
    // Below 75 °C since 402 s. A warmer spell does not count, but takes nothing off.
    heat(&mut r, 60.0, 601, 690);
    heat(&mut r, 90.0, 690, 710);
    heat(&mut r, 60.0, 710, 711);
    assert!(r.control.status().kept_at_max);
    // No request lowers it meanwhile.
    r.request(hold(0, 1500.0), 710_500);
    assert_eq!((r.fan(0), r.control.status().fixed(0)), (held(5349.0), Some(1500.0)));
    let mut s = 711;
    while r.control.status().kept_at_max {
        assert!(s < 800 && r.fan(0) == held(5349.0), "at {s} s: {:?}", r.fan(0));
        r.tick(s * 1000);
        s += 1;
    }
    assert!((715..=735).contains(&s), "five minutes in all: {s}");
    assert!(r.fan(0).target().unwrap() >= 5299.0, "it eases down from then, not from before: {:?}", r.fan(0));
    heat(&mut r, 60.0, s, s + 90);
    assert_eq!(r.fan(0), held(1500.0));
    // It counts from none again.
    for at in [1200, 1300] {
        trip(&mut r, at);
        assert!(!r.control.status().kept_at_max);
    }
    trip(&mut r, 1400);
    assert!(r.control.status().kept_at_max);
}

#[test]
fn a_fan_kept_at_its_max_can_be_given_back_or_follow_a_curve_but_not_get_round_it() {
    let mut r = tripped_too_often();
    r.request(on_ramp(0), 601_000);
    let status = r.control.status();
    assert!(r.fan(0).target().unwrap() < 5349.0, "a curve answers to heat");
    assert_eq!((status.fixed(0), status.kept_at_max), (None, false));
    r.request(Request::Release { fan: 0 }, 602_000);
    assert_eq!(r.fan(0), FanControl::System);
    r.request(hold(0, 1400.0), 603_000);
    assert_eq!(r.fan(0), held(5349.0), "taken anew it is no cooler");
    assert!(r.control.status().kept_at_max);
}

#[test]
fn the_guard_acting_now_and_then_or_on_a_curve_does_not_keep_a_fan_at_its_max() {
    let mut r = rig_unattended();
    r.request(hold(0, 1400.0), 0);
    // Never three within half an hour.
    for s in [1, 901, 1801, 2702, 3603] {
        trip(&mut r, s);
        assert!(!r.control.status().kept_at_max, "at {s} s");
    }
    let mut r = rig_unattended();
    r.request(on_ramp(0), 0);
    for s in [1, 101, 201, 301] {
        trip(&mut r, s);
    }
    r.request(hold(0, 1400.0), 303_000);
    assert_eq!(r.fan(0), held(1400.0));
}

#[test]
fn one_long_heat_counts_once() {
    let mut r = rig_unattended();
    r.request(hold(0, 1400.0), 0);
    heat(&mut r, 97.0, 1, 300);
    assert!(!r.control.status().kept_at_max);
}

#[test]
fn an_unattended_fan_goes_back_to_the_system_when_no_temperature_reads() {
    let mut r = tripped_too_often();
    blind(&r);
    r.tick(601_000);
    r.tick(602_000);
    assert_eq!((r.fan(0), r.smc.u8_of("F0Md")), (BLIND, Some(0)));
    let status = r.control.status();
    assert_eq!((status.fixed, status.kept_at_max), (vec![], false), "no fan is held");
    // How hot it was meanwhile nobody knows: the five minutes start anew.
    for s in 603..1000 {
        r.tick(s * 1000);
    }
    heat(&mut r, 60.0, 1000, 1001);
    r.request(hold(0, 1400.0), 1_000_500);
    assert_eq!(r.fan(0), held(5349.0));
    heat(&mut r, 60.0, 1001, 1299);
    assert!(r.control.status().kept_at_max);
    heat(&mut r, 60.0, 1299, 1400);
    assert_eq!((r.fan(0), r.control.status().kept_at_max), (held(1400.0), false));
}

#[test]
fn a_blink_of_the_sensors_does_not_hold_up_the_five_minutes() {
    let mut r = tripped_too_often();
    for s in 601..720 {
        if s % 2 == 0 {
            blind(&r)
        } else {
            GUARDED_KEYS.iter().for_each(|key| r.smc.set_flt(key, 60.0))
        }
        r.tick(s * 1000);
    }
    assert!(!r.control.status().kept_at_max);
    assert!(r.fan(0).owned());
}

#[test]
fn a_fan_taken_back_on_its_way_down_goes_on_from_where_it_was() {
    let mut r = rig_unattended();
    r.request(hold(0, 2000.0), 0);
    trip(&mut r, 1);
    heat(&mut r, 60.0, 3, 12);
    let before = r.fan(0).target().unwrap();
    // The firmware takes it, and lets go only seconds later.
    r.smc.lock_manual(40);
    r.smc.set_u8("F0Md", 3);
    let mut ms = 12_000;
    r.tick(ms);
    assert!(matches!(r.fan(0), FanControl::Taking { .. }), "{:?}", r.fan(0));
    while matches!(r.fan(0), FanControl::Taking { .. }) {
        ms += 100;
        assert!(ms < 30_000, "never taken again");
        if ms % 1000 == 0 { r.tick(ms) } else { r.step(ms) }
    }
    r.tick(ms + 100);
    let after = r.fan(0).target().unwrap();
    assert!(ms > 15_000 && before - after <= 100.0, "{before} to {after} at {ms} ms");
    heat(&mut r, 60.0, 20, 90);
    assert_eq!(r.fan(0), held(2000.0));
}

#[test]
fn a_fan_lost_in_the_dark_while_the_guard_acts_is_asked_for_again_at_its_own_speed() {
    let smc = smc_at(60.0);
    smc.lock_manual(0);
    let mut r = unattended(smc);
    r.request(hold(0, 2500.0), 0);
    r.step(100);
    heat(&mut r, 101.0, 1, 2);
    assert_eq!(r.fan(0), held(5349.0));
    r.smc.set_u8("Ftst", 0);
    ["F0Md", "F1Md"].iter().for_each(|key| r.smc.set_u8(key, 0));
    r.smc.lock_manual(u32::MAX);
    heat(&mut r, 60.0, 2, 40);
    assert_eq!(r.fan(0), FanControl::Failed(ControlError::Timeout));
    r.smc.lock_manual(0);
    r.wakes_for_its_user(40);
    assert_eq!(r.ticks(41, 80), [70]);
    assert_eq!(r.fan(0), held(2500.0));
}

#[test]
fn a_fan_lost_in_the_dark_is_asked_for_again_with_its_curve_as_edited_since() {
    let edited = || Request::Curve { fan: 1, curve: Preset::Cool.curve() };
    let again = |mut r: Rig| {
        r.request(edited(), 40_000);
        // Fan 0 has a speed: a curve for it is only what to go by along with another.
        r.request(Request::Curve { fan: 0, curve: Preset::Cool.curve() }, 40_000);
        r.smc.lock_manual(0);
        r.wakes_for_its_user(41);
        r.control.again(r.at(71_000))
    };
    let mut r = lost_in_the_dark();
    r.control = r.control.unattended();
    assert_eq!(again(r), [hold(0, 2500.0), follow(1, Preset::Cool)]);
    assert_eq!(again(lost_in_the_dark()), [hold(0, 2500.0), follow(1, Preset::Balanced)], "attended, as it was");
}

#[test]
fn the_guard_acting_again_starts_the_five_minutes_anew() {
    let mut r = tripped_too_often();
    trip(&mut r, 690);
    heat(&mut r, 60.0, 692, 985);
    assert!(r.control.status().kept_at_max);
    heat(&mut r, 60.0, 985, 1000);
    assert!(!r.control.status().kept_at_max);
}

#[test]
fn short_warm_spells_do_not_keep_a_cool_mac_at_its_max() {
    let mut r = tripped_too_often();
    let mut s = 601;
    while r.control.status().kept_at_max {
        assert!(s < 900, "never let go");
        heat(&mut r, 60.0, s, s + 50);
        heat(&mut r, 85.0, s + 50, s + 60);
        s += 60;
    }
}

#[test]
fn time_without_samples_does_not_count_as_cool() {
    // As over a sleep, should the clock run on, or while the thread hangs.
    let mut r = tripped_too_often();
    for s in [601, 4_000, 8_000, 12_000] {
        r.tick(s * 1000);
        assert!(r.control.status().kept_at_max, "at {s} s");
    }
}

#[test]
fn it_cools_with_no_fan_held_too() {
    let mut r = tripped_too_often();
    r.request(Request::Release { fan: 0 }, 600_500);
    assert!(!r.control.status().kept_at_max && r.control.keeps_at_max());
    heat(&mut r, 60.0, 601, 720);
    assert!(!r.control.keeps_at_max());
    r.request(hold(0, 1400.0), 720_000);
    assert_eq!(r.fan(0), held(1400.0));
}

#[test]
fn a_controller_told_so_keeps_an_unattended_fan_at_its_max_from_the_start() {
    let mut r = rig_unattended();
    r.control = r.control.keeping_at_max(true);
    r.request(hold(0, 1400.0), 0);
    assert_eq!((r.fan(0), r.control.status().kept_at_max), (held(5349.0), true));
    heat(&mut r, 60.0, 0, 400);
    assert_eq!((r.fan(0), r.control.keeps_at_max()), (held(1400.0), false));
}

#[test]
fn going_blind_is_no_sign_of_a_speed_too_low() {
    let mut r = rig_unattended();
    for n in 0..4 {
        heat(&mut r, 60.0, n * 10, n * 10 + 5);
        r.request(hold(0, 1400.0), n * 10_000 + 4500);
        assert_eq!(r.fan(0), held(1400.0));
        blind(&r);
        for s in 5..8 {
            r.tick((n * 10 + s) * 1000);
        }
        assert_eq!(r.fan(0), BLIND);
    }
    assert!(!r.control.keeps_at_max());
}

#[test]
fn a_speed_out_of_range_is_told_as_the_one_a_fan_is_held_at() {
    let mut r = rig_unattended();
    for (asked, rpm) in [(0.0, 1350.0), (-5.0, 1350.0), (99_999.0, 5349.0), (2000.4, 2000.0)] {
        r.request(hold(0, asked), 0);
        assert_eq!((r.fan(0), r.control.status().fixed(0)), (held(rpm), Some(rpm)));
    }
}

#[test]
fn together_steps_go_from_the_speeds_asked_for_while_the_guard_acts() {
    let mut r = rig_unattended();
    r.request(Request::HoldAll { rpm: 2040.0 }, 0);
    heat(&mut r, 101.0, 1, 2);
    r.request(Request::StepAll { by: 100.0 }, 1100);
    assert_eq!(r.control.status().fixed, [(0, 2140.0), (1, 2140.0)]);
    // Apart: from their average.
    r.request(hold(0, 2000.0), 1200);
    r.request(hold(1, 3000.0), 1200);
    r.request(Request::StepAll { by: 100.0 }, 1300);
    assert_eq!(r.control.status().fixed, [(0, 2600.0), (1, 2600.0)]);
}

#[test]
fn a_fan_that_does_not_go_back_has_no_speed_and_does_not_count() {
    let mut r = rig_unattended();
    r.request(hold(0, 1400.0), 0);
    r.smc.refuse("F0Md", 0x86);
    r.request(Request::Release { fan: 0 }, 100);
    r.request(hold(0, 1400.0), 200);
    assert_eq!((r.fan(0), r.control.status().fixed), (FanControl::NotBack, vec![]));
    for s in [1, 11, 21] {
        heat(&mut r, 60.0, s - 1, s);
        heat(&mut r, 101.0, s, s + 1);
        heat(&mut r, 60.0, s + 1, s + 9);
    }
    assert!(!r.control.keeps_at_max());
}
