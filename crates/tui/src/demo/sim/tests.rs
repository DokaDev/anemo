use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use anemo_core::smc::{Key, SmcError, SmcIo};

use super::{LOCKED, Sim};

/// A folder of its own, and a clock the test moves.
struct Rig {
    dir: PathBuf,
    now: Arc<AtomicU64>,
    sim: Sim,
}

impl Rig {
    fn new(name: &str) -> Rig {
        let dir = std::env::temp_dir().join(format!("anemo-sim-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let now = Arc::new(AtomicU64::new(0));
        let sim = Rig::open(&dir, &now);
        Rig { dir, now, sim }
    }

    fn open(dir: &std::path::Path, now: &Arc<AtomicU64>) -> Sim {
        let now = now.clone();
        Sim::open(dir, Box::new(move || Duration::from_millis(now.load(Ordering::SeqCst)))).unwrap()
    }

    /// The same Mac as an anemo started anew finds it.
    fn reopen(&mut self) {
        self.sim = Rig::open(&self.dir, &self.now);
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
