use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use anemo_core::sample::Sampler;
use anemo_core::sensor::Group;
use anemo_core::smc::{Key, SmcError, SmcIo};

use super::{LOCKED, Sim};

/// A folder of its own, and a clock the test moves.
struct Rig {
    dir: PathBuf,
    now: Arc<AtomicU64>,
    sim: Arc<Sim>,
}

impl Rig {
    fn new(name: &str) -> Rig {
        let dir = std::env::temp_dir().join(format!("anemo-sim-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let now = Arc::new(AtomicU64::new(0));
        let sim = Arc::new(Rig::open(&dir, &now));
        Rig { dir, now, sim }
    }

    fn open(dir: &std::path::Path, now: &Arc<AtomicU64>) -> Sim {
        let now = now.clone();
        Sim::open(dir, Box::new(move || Duration::from_millis(now.load(Ordering::SeqCst)))).unwrap()
    }

    /// The same Mac as an anemo started anew finds it.
    fn reopen(&mut self) {
        self.sim = Arc::new(Rig::open(&self.dir, &self.now));
    }

    fn at(&self, seconds: f64) {
        self.now.store((seconds * 1000.0) as u64, Ordering::SeqCst);
    }

    fn u8_of(&self, key: &str) -> u8 {
        self.sim.read(Key::from_static(key)).unwrap().1[0]
    }

    fn flt_of(&self, key: &str) -> f32 {
        f32::from_le_bytes(self.sim.read(Key::from_static(key)).unwrap().1.try_into().unwrap())
    }

    fn write(&self, key: &'static str, bytes: &[u8]) -> Result<(), SmcError> {
        let key = Key::from_static(key);
        self.sim.write_with(key, self.sim.key_info(key).unwrap(), bytes)
    }

    fn modes(&self) -> (u8, u8) {
        (self.u8_of("F0Md"), self.u8_of("F1Md"))
    }

    /// Both fans taken at 2000 rpm, as anemo takes them, at 20 s.
    fn take_both(&self) {
        self.write("Ftst", &[1]).unwrap();
        self.at(20.0);
        for (mode, target) in [("F0Md", "F0Tg"), ("F1Md", "F1Tg")] {
            self.write(mode, &[1]).unwrap();
            self.write(target, &2000.0f32.to_le_bytes()).unwrap();
        }
    }
}

impl Drop for Rig {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

#[test]
fn at_rest_the_system_holds_fans_that_stand() {
    let rig = Rig::new("rest");
    assert_eq!(rig.modes(), (3, 3));
    assert_eq!((rig.flt_of("F0Ac"), rig.flt_of("F1Tg")), (0.0, 0.0));
    assert_eq!(rig.write("F0Md", &[1]), Err(SmcError::Result(LOCKED)));
}

#[test]
fn an_unlock_takes_as_long_as_it_was_measured_to() {
    let rig = Rig::new("unlock");
    rig.write("Ftst", &[1]).unwrap();
    rig.at(2.0);
    assert_eq!(rig.modes(), (3, 3));
    rig.at(2.2);
    assert_eq!(rig.modes(), (0, 0));
    rig.at(7.9);
    assert_eq!(rig.write("F0Md", &[1]), Err(SmcError::Result(LOCKED)));
    rig.at(8.1);
    assert_eq!(rig.write("F0Md", &[1]), Ok(()));
    // The other fan is nobody's: at its minimum while the unlock is on.
    rig.at(12.0);
    assert_eq!(rig.modes(), (1, 0));
    assert_eq!(rig.flt_of("F1Ac"), 1458.0);
}

#[test]
fn the_system_takes_the_fans_back_a_moment_after_the_unlock_is_cleared() {
    let rig = Rig::new("reclaim");
    rig.take_both();
    rig.write("F0Md", &[0]).unwrap();
    rig.write("F1Md", &[0]).unwrap();
    rig.write("Ftst", &[0]).unwrap();
    // A mode write in between succeeds, and is undone.
    rig.at(21.0);
    assert_eq!(rig.write("F0Md", &[1]), Ok(()));
    assert_eq!(rig.modes(), (1, 0));
    rig.at(22.2);
    assert_eq!(rig.modes(), (3, 3));
}

#[test]
fn held_fans_turn_at_their_target_and_stay_so_in_an_anemo_started_after() {
    let mut rig = Rig::new("kept");
    rig.take_both();
    rig.at(30.0);
    assert_eq!(rig.flt_of("F0Ac"), 2000.0);
    rig.reopen();
    assert_eq!((rig.u8_of("Ftst"), rig.modes()), (1, (1, 1)));
    assert_eq!((rig.flt_of("F1Tg"), rig.flt_of("F1Ac")), (2000.0, 2000.0));
    // The unlock is an old one: a mode write is taken at once.
    rig.write("F0Md", &[0]).unwrap();
    assert_eq!(rig.write("F0Md", &[1]), Ok(()));
    let log = fs::read_to_string(rig.dir.join("smc.log")).unwrap();
    assert!(log.contains("Ftst 1 ok\n") && log.contains("F0Md 1 ok\n") && log.contains("F1Tg 2000 ok\n"), "{log}");
}

#[test]
fn a_sag_leaves_a_held_fan_manual_with_no_target() {
    let rig = Rig::new("sag");
    rig.take_both();
    fs::write(rig.dir.join("sag"), "").unwrap();
    rig.at(30.0);
    assert_eq!(rig.modes(), (1, 1));
    assert_eq!((rig.flt_of("F0Tg"), rig.flt_of("F0Ac")), (0.0, 0.0));
    assert!(!rig.dir.join("sag").exists());
}

#[test]
fn the_heat_moves_with_the_load_and_stays_below_the_guard() {
    let rig = Rig::new("heat");
    let cpu = |at: f64| {
        rig.at(at);
        rig.flt_of("Tp0c")
    };
    let seen: Vec<f32> = (0..1800).map(|tenth| cpu(f64::from(tenth) / 10.0)).collect();
    let (low, high) = seen.iter().fold((f32::MAX, f32::MIN), |(low, high), &t| (low.min(t), high.max(t)));
    // No fan is held here: the hottest it gets.
    assert!(low > 40.0 && high < 95.0 && high - low > 20.0, "{low} to {high}");
}

#[test]
fn a_warm_mac_runs_its_fans_and_lets_one_be_taken_at_once() {
    let rig = Rig::new("warm");
    // Where the recording takes its fan (docs/demo): a build into the second minute.
    rig.at(86.0);
    assert_eq!((rig.u8_of("Ftst"), rig.modes()), (0, (0, 0)));
    assert!(rig.flt_of("F0Tg") >= 1350.0 && rig.flt_of("F1Ac") >= 1458.0);
    assert_eq!(rig.write("F0Md", &[1]), Ok(()));
    rig.write("F0Tg", &4000.0f32.to_le_bytes()).unwrap();
    rig.at(92.0);
    assert_eq!(rig.modes(), (1, 0));
    assert_eq!(rig.flt_of("F0Ac"), 4000.0);
    assert!(rig.flt_of("F1Ac") >= 1458.0);
    // Handed back while warm: the system's at once, and it stays running.
    rig.write("F0Md", &[0]).unwrap();
    rig.at(95.0);
    assert_eq!(rig.modes(), (0, 0));
}

#[test]
fn a_cooling_mac_rests_its_fans_and_a_held_one_with_them() {
    let rig = Rig::new("cooling");
    rig.at(86.0);
    rig.write("F0Md", &[1]).unwrap();
    rig.write("F0Tg", &4000.0f32.to_le_bytes()).unwrap();
    // The build is over 105 s in; the targets go first, the modes a second later.
    let mut at = 105.0;
    while rig.flt_of("F0Tg") != 0.0 {
        at += 0.1;
        assert!(at < 120.0, "the fans are never rested");
        rig.at(at);
    }
    assert_eq!(rig.modes(), (1, 0));
    rig.at(at + 1.1);
    assert_eq!(rig.modes(), (3, 3));
    assert_eq!(rig.write("F0Md", &[1]), Err(SmcError::Result(LOCKED)));
}

#[test]
fn it_has_as_many_sensors_of_each_group_as_an_m3_pro() {
    let rig = Rig::new("sensors");
    rig.at(86.0);
    let mut sampler = Sampler::discover(rig.sim.clone()).unwrap();
    let snapshot = sampler.sample(Instant::now());
    let count = |group| snapshot.sensors.iter().filter(|s| s.group == group).count();
    assert_eq!(Group::ALL.map(count), [48, 13, 18, 3, 9, 152]);
    assert!(snapshot.sensors.iter().all(|s| s.celsius.is_some()));
    // The hottest is one of those the simulation heats.
    assert_eq!(snapshot.hottest(), Some(f64::from(rig.flt_of("Tp0c"))));
}

#[test]
fn two_that_have_the_folder_have_the_same_mac() {
    let rig = Rig::new("two");
    let other = Rig::open(&rig.dir, &rig.now);
    let read = |key| other.read(Key::from_static(key)).unwrap().1;
    // One looks often, the other hardly ever: they come to the same.
    for second in 0..80 {
        rig.at(f64::from(second));
        rig.flt_of("Tp0c");
    }
    assert_eq!(read("Tp0c"), rig.flt_of("Tp0c").to_le_bytes());
    rig.at(86.0);
    rig.write("F0Md", &[1]).unwrap();
    rig.write("F0Tg", &4000.0f32.to_le_bytes()).unwrap();
    assert_eq!((read("F0Md"), read("F0Tg")), (vec![1], 4000.0f32.to_le_bytes().to_vec()));
    // Nor is what the other writes lost on the first.
    let key = Key::from_static("F1Md");
    other.write_with(key, other.key_info(key).unwrap(), &[1]).unwrap();
    assert_eq!(rig.modes(), (1, 1));
}

#[test]
fn a_mac_nobody_looked_at_for_days_is_there_at_once() {
    let mut rig = Rig::new("days");
    rig.take_both();
    let began = Instant::now();
    // Three weeks: worked out step by step it would take minutes.
    rig.at(f64::from(21 * 86_400));
    rig.reopen();
    assert_eq!((rig.modes(), rig.flt_of("F0Ac")), ((1, 1), 2000.0));
    assert!(began.elapsed() < Duration::from_secs(10), "{:?}", began.elapsed());
}
