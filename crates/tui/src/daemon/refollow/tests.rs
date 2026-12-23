use std::sync::Arc;

use anemo_core::control::{BlindPolicy, Controller};
use anemo_core::curve::Preset;
use anemo_core::sample::Sampler;
use anemo_core::smc::fake::FakeSmc;

use super::*;

const TAKEN_BACK: FanControl = FanControl::Failed(ControlError::TakenBack);
const BLIND: FanControl = FanControl::Failed(ControlError::Blind);
const BUSY: FanControl = FanControl::Failed(ControlError::Busy);
const FOLLOWING: FanControl = FanControl::Following { target: 2000.0 };

/// The scheduler of fan 0, told second by second how it stands.
struct Rig {
    refollow: Refollow,
    start: Instant,
    /// Seconds since the start.
    at: u64,
    sees: Snapshot,
    blind: Snapshot,
    /// When the Mac last woke for its user.
    awake: Option<Instant>,
}

impl Rig {
    fn new() -> Rig {
        let start = Instant::now();
        let sees = Sampler::discover(FakeSmc::m3_pro()).unwrap().sample(start);
        let blind = Snapshot { sensors: Vec::new(), ..sees.clone() };
        let refollow = Refollow::new(vec![(0, Preset::Balanced.curve())], start);
        Rig { refollow, start, at: 0, sees, blind, awake: None }
    }

    fn tell(&mut self, state: FanControl, snapshot: &Snapshot) -> bool {
        let status = ControlStatus { fans: vec![(0, state)], awake: self.awake, ..ControlStatus::default() };
        let due = self.refollow.due(&status, snapshot, self.start + Duration::from_secs(self.at));
        assert!(due.iter().all(|r| matches!(r, Request::Follow { fan: 0, .. })));
        !due.is_empty()
    }

    /// The seconds within the next `secs` at which it asks, while the fan stands so.
    fn asks(&mut self, state: FanControl, secs: u64) -> Vec<u64> {
        let snapshot = self.sees.clone();
        self.asks_seeing(state, secs, &snapshot)
    }

    fn asks_seeing(&mut self, state: FanControl, secs: u64, snapshot: &Snapshot) -> Vec<u64> {
        let mut asked = Vec::new();
        for _ in 0..secs {
            if self.tell(state, snapshot) {
                asked.push(self.at);
            }
            self.at += 1;
        }
        asked
    }
}

fn manual(snapshot: &Snapshot) -> Snapshot {
    let mut snapshot = snapshot.clone();
    snapshot.fans[0].mode = Some(FanMode::Manual);
    snapshot
}

#[test]
fn it_asks_at_once_as_it_starts_and_not_again_while_the_fan_follows() {
    let mut r = Rig::new();
    assert_eq!(r.asks(FanControl::System, 1), [0]);
    assert!(r.asks(FanControl::Taking { target: 2000.0 }, 10).is_empty());
    assert!(r.asks(FOLLOWING, 10_000).is_empty());
}

#[test]
fn a_fan_of_its_own_that_goes_along_with_another_is_asked_for_at_once() {
    let mut r = Rig::new();
    let mut asks = |state, along: Vec<(u8, u8)>| {
        let status = ControlStatus { fans: vec![(0, state)], along, unlocked: true, ..ControlStatus::default() };
        !r.refollow.due(&status, &r.sees, r.start).is_empty()
    };
    // It was refused, and another took it along since.
    asks(FanControl::System, vec![]);
    assert!(!asks(TAKEN_BACK, vec![]), "it waits");
    assert!(!asks(FanControl::Taking { target: 2000.0 }, vec![(0, 1)]));
    assert!(asks(FOLLOWING, vec![(0, 1)]), "so that it is kept when the other goes");
    assert!(!asks(FOLLOWING, vec![]));
}

#[test]
fn a_fan_that_is_refused_again_and_again_is_asked_for_ever_more_rarely() {
    let mut r = Rig::new();
    let asked = r.asks(FanControl::Failed(ControlError::Timeout), 4 * 3600);
    let gaps: Vec<u64> = asked.windows(2).map(|w| w[1] - w[0]).collect();
    // Each a few seconds more than the wait: the state is only believed after SETTLE.
    assert_eq!(gaps[..6], [65, 125, 245, 485, 965, 1805]);
    assert!(gaps[6..].iter().all(|gap| *gap == 1805));
}

#[test]
fn following_steadily_for_half_an_hour_forgets_the_waits() {
    for (steady, wait) in [(1799, 120), (1801, 60)] {
        let mut r = Rig::new();
        r.asks(FanControl::System, 1);
        r.asks(FOLLOWING, 60);
        r.asks(TAKEN_BACK, 61);
        r.asks(FOLLOWING, steady);
        let failed = r.at;
        assert_eq!(r.asks(TAKEN_BACK, 200)[0] - failed, wait, "after {steady} s");
    }
}

#[test]
fn nothing_is_asked_for_until_a_temperature_read_for_a_minute() {
    let mut r = Rig::new();
    let blind = r.blind.clone();
    r.asks(FanControl::System, 1);
    r.asks(FOLLOWING, 60);
    assert!(r.asks_seeing(BLIND, 7200, &blind).is_empty(), "overdue, and still blind");
    assert!(r.asks(BLIND, 59).is_empty());
    assert!(r.asks_seeing(BLIND, 1, &blind).is_empty(), "a gap of one reading starts the minute anew");
    let sees = r.at;
    assert_eq!(r.asks(BLIND, 61), [sees + 60]);
    // The same as it starts.
    let mut r = Rig::new();
    assert!(r.asks_seeing(FanControl::System, 5, &blind).is_empty());
    assert_eq!(r.asks(FanControl::System, 61), [65]);
}

#[test]
fn a_fan_held_elsewhere_is_left_for_half_an_hour_at_a_time() {
    let mut r = Rig::new();
    let held = manual(&r.sees);
    assert!(r.asks_seeing(FanControl::System, 5000, &held).is_empty(), "never while it reads manual");
    // Free since, and looked at when the half hour is over.
    assert_eq!(r.asks(FanControl::System, 401), [5400]);
    // The controller found it held as it went to take it.
    let mut r = Rig::new();
    r.asks(FanControl::System, 1);
    assert_eq!(r.asks(BUSY, 1805), [1805], "from when that is believed");
}

#[test]
fn a_fan_that_was_stuck_waits_before_it_is_taken_again() {
    let mut r = Rig::new();
    assert!(r.asks(FanControl::NotBack, 500).is_empty(), "the controller is at it");
    assert_eq!(r.asks(FanControl::System, 61), [560]);
}

#[test]
fn without_root_it_does_not_ask_again() {
    let mut r = Rig::new();
    r.asks(FanControl::System, 1);
    assert!(r.asks(FanControl::Failed(ControlError::NotPermitted), 7200).is_empty());
}

#[test]
fn a_state_from_before_the_request_does_not_lengthen_the_wait() {
    let mut r = Rig::new();
    r.asks(FanControl::System, 4);
    r.asks(FOLLOWING, 10);
    let failed = r.at;
    assert_eq!(r.asks(TAKEN_BACK, 61)[0] - failed, 60);
}

#[test]
fn a_long_gap_asks_once_not_for_every_wait_missed() {
    let mut r = Rig::new();
    r.asks(FanControl::System, 1);
    r.asks(FOLLOWING, 10);
    r.asks(TAKEN_BACK, 10);
    r.at += 24 * 3600;
    assert_eq!(r.asks(TAKEN_BACK, 60).len(), 1);
}

/// The controller of the daemon and the scheduler together, a second at a time, on a clock of
/// their own.
struct World {
    smc: Arc<FakeSmc>,
    sampler: Sampler<Arc<FakeSmc>>,
    control: Controller,
    refollow: Refollow,
    now: Instant,
    asked: usize,
}

impl World {
    fn new(smc: FakeSmc) -> World {
        let smc = Arc::new(smc);
        let now = Instant::now();
        let mut sampler = Sampler::discover(smc.clone()).unwrap();
        let control = Controller::new(&smc, &sampler.sample(now), now).unwrap().with_blind(BlindPolicy::Release);
        let curve = Preset::Balanced.curve();
        let refollow = Refollow::new(vec![(0, curve.clone()), (1, curve)], now);
        World { smc, sampler, control, refollow, now, asked: 0 }
    }

    fn second(&mut self) {
        self.now += Duration::from_secs(1);
        let snapshot = self.sampler.sample(self.now);
        self.control.step(&self.smc, Some(&snapshot), self.now);
        for request in self.refollow.due(&self.control.status(), &snapshot, self.now) {
            self.asked += 1;
            self.control.request(&self.smc, request, self.now);
        }
        // As the device does by itself.
        for request in self.control.again(self.now) {
            self.asked += 1;
            self.control.request(&self.smc, request, self.now);
        }
    }

    /// The Mac slept, and took its fans.
    fn sleeps(&mut self) {
        self.smc.set_u8("Ftst", 0);
        self.smc.set_u8("F0Md", 0);
        self.smc.set_u8("F1Md", 0);
        self.smc.reclaim();
        self.control.woke(self.now);
    }

    /// How many times the fans were unlocked so far.
    fn unlocks(&self) -> usize {
        self.smc.writes().iter().filter(|(key, value)| key == "Ftst" && value == &[1]).count()
    }

    fn seconds(&mut self, n: u32) {
        for _ in 0..n {
            self.second();
        }
    }

    fn follows(&self) -> [bool; 2] {
        [0, 1].map(|fan| matches!(self.control.status().fan(fan), Some(FanControl::Following { .. })))
    }

    fn modes(&self) -> [Option<u8>; 2] {
        ["F0Md", "F1Md"].map(|key| self.smc.u8_of(key))
    }

    fn temperatures(&self, celsius: f32) {
        for key in ["Tp0a", "Tp0b", "Tp0c", "Te05", "Te0H", "Tg0U", "Tg0V"] {
            self.smc.set_flt(key, celsius);
        }
    }
}

#[test]
fn when_the_sensors_go_the_fans_go_back_and_follow_again_once_they_read_for_a_minute() {
    let mut w = World::new(FakeSmc::m3_pro());
    w.seconds(5);
    assert_eq!((w.follows(), w.modes()), ([true; 2], [Some(1); 2]));
    w.temperatures(-3.1);
    w.seconds(3);
    assert_eq!((w.follows(), w.modes()), ([false; 2], [Some(0); 2]));
    let asked = w.asked;
    w.seconds(3600);
    assert_eq!((w.asked, w.modes()), (asked, [Some(0); 2]), "blind: left with the Mac");
    w.temperatures(60.0);
    w.seconds(59);
    assert_eq!(w.modes(), [Some(0); 2]);
    w.seconds(4);
    assert_eq!((w.follows(), w.modes()), ([true; 2], [Some(1); 2]));
}

#[test]
fn sensors_that_come_and_go_do_not_have_the_fans_go_back_and_forth() {
    let mut w = World::new(FakeSmc::m3_pro());
    // Every other two minutes without a temperature, for three hours.
    for _ in 0..45 {
        w.temperatures(60.0);
        w.seconds(120);
        w.temperatures(-3.1);
        w.seconds(120);
        assert_eq!(w.modes(), [Some(0); 2]);
    }
    assert!(w.asked <= 2 * 11, "{} times", w.asked);
}

#[test]
fn a_fan_the_system_keeps_taking_back_is_left_to_it_ever_longer() {
    let mut w = World::new(FakeSmc::m3_pro());
    for _ in 0..3 * 3600 {
        w.second();
        w.smc.set_u8("F0Md", 0);
        w.smc.set_u8("F1Md", 0);
    }
    assert!(w.asked <= 2 * 11, "{} times in three hours", w.asked);
}

#[test]
fn after_a_sleep_a_fan_the_mac_took_back_is_followed_again() {
    let mut w = World::new(FakeSmc::m3_pro());
    w.seconds(10);
    let asked = w.asked;
    // The clock stood still; the Mac took both fans.
    w.smc.set_u8("F0Md", 0);
    w.smc.set_u8("F1Md", 0);
    w.control.woke(w.now);
    w.seconds(3);
    assert_eq!(w.modes(), [Some(0); 2], "the firmware settles first");
    w.seconds(5);
    assert_eq!((w.follows(), w.modes(), w.asked), ([true; 2], [Some(1); 2], asked));
}

#[test]
fn after_a_night_of_dark_wakes_the_curves_are_back_within_a_minute_of_a_real_one() {
    let smc = FakeSmc::m3_pro();
    smc.lock_manual(3);
    let mut w = World::new(smc);
    w.seconds(20);
    assert_eq!(w.follows(), [true; 2]);
    let before = w.unlocks();
    // 200 of 45 s, in which the firmware keeps its fans.
    w.smc.lock_manual(u32::MAX);
    for _ in 0..200 {
        w.sleeps();
        w.seconds(45);
        assert_eq!(w.follows(), [false; 2]);
    }
    let tries = w.unlocks() - before;
    assert!((1..=12).contains(&tries), "{tries} unlocks in 200 dark wakes");
    w.sleeps();
    w.smc.lock_manual(3);
    w.control.awake(w.now);
    w.seconds(50);
    assert_eq!((w.follows(), w.modes()), ([true; 2], [Some(1); 2]));
}

#[test]
fn a_real_wake_starts_the_waits_anew() {
    for wakes in [false, true] {
        let mut r = Rig::new();
        let refused = FanControl::Failed(ControlError::Timeout);
        r.asks(refused, 4 * 3600 + 130);
        let from = r.at;
        r.awake = wakes.then(|| r.start + Duration::from_secs(from));
        let asked: Vec<u64> = r.asks(refused, 600).iter().map(|at| at - from).collect();
        assert_eq!(asked, if wakes { vec![60, 185, 430] } else { vec![] });
    }
    // Another program's fan is left alone for as long.
    let mut r = Rig::new();
    r.asks(FanControl::System, 1);
    r.asks(BUSY, 100);
    r.awake = Some(r.start + Duration::from_secs(r.at));
    assert_eq!(r.asks(BUSY, 1705), [1805]);
}

#[test]
fn another_apps_fan_is_never_written() {
    let smc = FakeSmc::m3_pro();
    smc.set_u8("F0Md", 1);
    smc.set_flt("F0Tg", 2500.0);
    let mut w = World::new(smc);
    w.seconds(2 * 3600);
    assert_eq!(w.follows(), [false, true]);
    assert!(w.smc.writes().iter().all(|(key, _)| !key.starts_with("F0")), "{:?}", w.smc.writes());
    assert_eq!(w.smc.flt_of("F0Tg"), Some(2500.0));
    // The app lets it go: followed within the half hour.
    w.smc.set_u8("F0Md", 0);
    w.seconds(1801);
    assert_eq!(w.follows(), [true; 2]);
}

#[test]
fn it_can_be_told_to_wait_before_it_first_asks() {
    let mut r = Rig::new();
    r.refollow = Refollow::new(vec![(0, Preset::Balanced.curve())], r.start + FIRST);
    assert_eq!(r.asks(FanControl::System, 61), [60]);
}

impl World {
    /// Unattended, as in the daemon, with these fans to be run so.
    fn wanting(smc: FakeSmc, wants: Vec<(u8, Want)>) -> World {
        let mut w = World::new(smc);
        let snapshot = w.sampler.sample(w.now);
        w.control = Controller::new(&w.smc, &snapshot, w.now).unwrap().unattended();
        w.refollow = Refollow::new(wants, w.now);
        w.temperatures(60.0);
        w
    }

    fn set(&mut self, fan: u8, want: Option<Want>) {
        if let Some(request) = self.refollow.set(fan, want, None, self.now) {
            self.asked += 1;
            self.control.request(&self.smc, request, self.now);
        }
    }

    fn fixed(&self) -> Option<f64> {
        self.control.status().fixed(0)
    }
}

const SLOW: Want = Want::Speed(2000.0);

#[test]
fn a_fixed_fan_goes_back_when_no_temperature_reads_and_is_held_again_a_minute_after() {
    let mut w = World::wanting(FakeSmc::m3_pro(), vec![(0, SLOW)]);
    w.seconds(5);
    assert_eq!((w.fixed(), w.modes(), w.asked), (Some(2000.0), [Some(1), Some(0)], 1));
    w.temperatures(-3.1);
    w.seconds(600);
    assert_eq!((w.modes(), w.asked), ([Some(0); 2], 1));
    // Asked for while blind, one is not taken before either.
    w.set(1, Some(SLOW));
    w.temperatures(60.0);
    w.seconds(59);
    assert_eq!((w.modes(), w.asked), ([Some(0); 2], 1));
    w.seconds(4);
    assert_eq!((w.fixed(), w.modes()), (Some(2000.0), [Some(1); 2]));
}

#[test]
fn a_fan_lost_in_sleep_comes_back_as_it_was_set_since() {
    let curve = || Want::Curve(Preset::Balanced.curve());
    for (before, after) in
        [(SLOW, Some(Want::Speed(3000.0))), (SLOW, Some(curve())), (curve(), Some(SLOW)), (SLOW, None)]
    {
        let smc = FakeSmc::m3_pro();
        smc.lock_manual(3);
        let mut w = World::wanting(smc, vec![(0, before)]);
        w.seconds(20);
        w.smc.lock_manual(u32::MAX);
        w.sleeps();
        w.seconds(45);
        assert_eq!(w.control.status().fan(0), Some(FanControl::Failed(ControlError::Timeout)));
        let asked = w.asked;
        w.set(0, after.clone());
        // Lost, it is not taken any sooner for that.
        assert_eq!(w.asked - asked, usize::from(after.is_none()));
        w.sleeps();
        w.smc.lock_manual(3);
        w.control.awake(w.now);
        w.seconds(90);
        let state = w.control.status().fan(0).unwrap();
        match &after {
            Some(Want::Speed(rpm)) => assert_eq!(w.fixed(), Some(*rpm)),
            Some(Want::Curve(_)) => assert!(matches!(state, FanControl::Following { .. }), "{state:?}"),
            None => assert_eq!((state, w.modes()), (FanControl::System, [Some(3); 2])),
        }
    }
}

#[test]
fn a_speed_changed_again_and_again_does_not_take_a_fan_that_was_refused_any_sooner() {
    let smc = FakeSmc::m3_pro();
    smc.refuse("F0Md", 0x86);
    let mut w = World::wanting(smc, vec![(0, SLOW)]);
    for rpm in 0..3600 {
        w.second();
        w.set(0, Some(Want::Speed(2000.0 + f64::from(rpm))));
    }
    // Once more each time, before it is known to have failed.
    assert!(w.asked <= 2 * 8, "{} times in an hour", w.asked);
}

#[test]
fn a_speed_out_of_the_fans_range_is_held_at_its_end_and_asked_for_once() {
    let mut w = World::wanting(FakeSmc::m3_pro(), vec![(0, Want::Speed(0.0)), (1, Want::Speed(20_000.0))]);
    w.seconds(100);
    let status = w.control.status();
    assert_eq!((status.fixed(0), status.fixed(1), w.asked), (Some(1350.0), Some(5777.0), 2));
}

#[test]
fn a_fan_set_back_to_the_mac_and_away_from_it_again_is_asked_for_at_once() {
    let mut w = World::wanting(FakeSmc::m3_pro(), vec![(0, SLOW)]);
    w.seconds(10);
    w.set(0, None);
    assert_eq!(w.modes(), [Some(0); 2]);
    w.set(0, Some(Want::Speed(3000.0)));
    assert_eq!((w.fixed(), w.modes()), (Some(3000.0), [Some(1), Some(0)]));
    w.seconds(100);
    assert_eq!(w.fixed(), Some(3000.0));
}

#[test]
fn another_apps_fan_is_not_written_for_a_fixed_speed_either() {
    let smc = FakeSmc::m3_pro();
    smc.set_u8("F0Md", 1);
    smc.set_flt("F0Tg", 2500.0);
    let mut w = World::wanting(smc, vec![(1, SLOW)]);
    w.set(0, Some(SLOW));
    w.seconds(3600);
    assert!(w.smc.writes().iter().all(|(key, _)| !key.starts_with("F0")), "{:?}", w.smc.writes());
}

#[test]
fn a_try_that_was_asked_for_leaves_the_waits_as_they_were() {
    for tries in [false, true] {
        let mut r = Rig::new();
        let refused = FanControl::Failed(ControlError::Timeout);
        r.asks(refused, 70);
        for _ in 0..4 {
            r.asks(refused, 10);
            let now = r.start + Duration::from_secs(r.at);
            assert!(!tries || r.refollow.try_now(0, now).is_some());
        }
        // The second wait is of 120 s, from when the first is known to have failed.
        assert_eq!(r.asks(refused, 200)[0], 190, "{tries}");
    }
    let mut r = Rig::new();
    let blind = r.blind.clone();
    r.asks_seeing(BLIND, 10, &blind);
    assert_eq!(r.refollow.try_now(0, r.start + Duration::from_secs(r.at)), None);
}

#[test]
fn a_fan_that_is_to_be_taken_only_later_is_so_then() {
    let mut r = Rig::new();
    r.refollow = Refollow::new(Vec::<(u8, Want)>::new(), r.start);
    let later = r.start + Duration::from_secs(600);
    assert_eq!(r.refollow.set(0, Some(Preset::Balanced.curve().into()), Some(later), r.start), None);
    assert_eq!(r.refollow.set(0, Some(Preset::Cool.curve().into()), Some(later), r.start), None);
    assert_eq!(r.asks(FanControl::System, 601), [600]);
}
