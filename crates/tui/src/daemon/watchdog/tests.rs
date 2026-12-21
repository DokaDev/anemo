use std::sync::Mutex;

use anemo_core::smc::fake::FakeSmc;

use super::*;
use crate::daemon::tests::Gate;

fn quiet(_: &str) {}

/// Looks `n` times. Whether the last found it stuck; none before may.
fn looks(looks: &mut Looks, pulse: &Pulse, n: u32) -> bool {
    for _ in 1..n {
        assert!(!looks.look(pulse));
    }
    looks.look(pulse)
}

#[test]
fn a_call_that_does_not_end_is_stuck_after_five_looks_that_find_it_so() {
    let pulse = Pulse::default();
    let mut l = Looks::default();
    assert!(!looks(&mut l, &pulse, 100), "nothing is due: it waits, or idles");
    pulse.around(|| {
        // The first look sees that something moved.
        assert!(looks(&mut l, &pulse, LOOKS + 1));
    });
    assert!(!looks(&mut Looks::default(), &pulse, 100));
}

#[test]
fn a_session_that_makes_no_call_is_stuck_too_until_it_ends() {
    let pulse = Pulse::default();
    pulse.around(|| ());
    pulse.session(true);
    assert!(looks(&mut Looks::default(), &pulse, LOOKS + 1));
    pulse.session(false);
    assert!(!looks(&mut Looks::default(), &pulse, 100));
}

#[test]
fn one_call_between_looks_is_enough_however_long_ago_the_last_was() {
    let pulse = Pulse::default();
    pulse.session(true);
    let mut l = Looks::default();
    for _ in 0..50 {
        // As after a sleep, or a stop: it stood still with the daemon, and then looks first.
        pulse.around(|| ());
        assert!(!looks(&mut l, &pulse, LOOKS), "four looks that find nothing moved are not enough");
    }
}

#[test]
fn once_closed_nothing_is_written_and_reads_go_on() {
    let smc = Arc::new(FakeSmc::m3_pro());
    let pulse = Arc::new(Pulse::default());
    let open = || Ok(smc.clone());
    let link = Link::open(open, pulse.clone(), REOPEN_AFTER, quiet).unwrap();
    let key = Key::from_static("F0Md");
    let info = link.key_info(key).unwrap();
    let before = pulse.calls.load(Ordering::SeqCst);
    link.write_with(key, info, &[1]).unwrap();
    assert_eq!(pulse.calls.load(Ordering::SeqCst), before + 2, "a write is watched as well");
    pulse.close();
    assert!(link.write_with(key, info, &[0]).is_err());
    assert_eq!((link.read_with(key, info), smc.writes().len()), (Ok(vec![1]), 1));
}

/// A connection that a test can break.
struct Breaking(Arc<FakeSmc>, Arc<AtomicBool>);

impl Breaking {
    fn through<T>(&self, result: Result<T, SmcError>) -> Result<T, SmcError> {
        if self.1.load(Ordering::SeqCst) { Err(SmcError::Kern(-1)) } else { result }
    }
}

impl SmcIo for Breaking {
    fn key_count(&self) -> Result<u32, SmcError> {
        self.through(self.0.key_count())
    }

    fn key_at(&self, index: u32) -> Result<Key, SmcError> {
        self.through(self.0.key_at(index))
    }

    fn key_info(&self, key: Key) -> Result<KeyInfo, SmcError> {
        self.through(self.0.key_info(key))
    }

    fn read_with(&self, key: Key, info: KeyInfo) -> Result<Vec<u8>, SmcError> {
        self.through(self.0.read_with(key, info))
    }

    fn write_with(&self, key: Key, info: KeyInfo, bytes: &[u8]) -> Result<(), SmcError> {
        self.through(Ok(()))?;
        self.0.write_with(key, info, bytes)
    }
}

#[test]
fn a_connection_whose_reads_keep_failing_is_opened_anew() {
    let smc = Arc::new(FakeSmc::m3_pro());
    // Each connection breaks for itself; whether a new one can be had.
    let conns = Mutex::new(Vec::new());
    let refused = AtomicBool::new(false);
    let open = || {
        if refused.load(Ordering::SeqCst) {
            return Err(SmcError::NoService);
        }
        let broken = Arc::new(AtomicBool::new(false));
        conns.lock().unwrap().push(broken.clone());
        Ok(Breaking(smc.clone(), broken))
    };
    let opened = || conns.lock().unwrap().len();
    let after = Duration::from_millis(100);
    let link = Link::open(open, Arc::default(), after, quiet).unwrap();
    // A key the SMC does not have is an answer, not a failure.
    let missing = Key::from_static("ZZZZ");
    assert!(link.key_info(missing).is_err());
    thread::sleep(after);
    assert!(link.key_info(missing).is_err());
    assert_eq!(opened(), 1);

    conns.lock().unwrap()[0].store(true, Ordering::SeqCst);
    assert!(link.key_count().is_err() && link.key_count().is_err());
    assert_eq!(opened(), 1, "not for a moment's failure");
    refused.store(true, Ordering::SeqCst);
    thread::sleep(after);
    assert!(link.key_count().is_err());
    refused.store(false, Ordering::SeqCst);
    assert!(link.key_count().is_err());
    assert_eq!(opened(), 1, "nor at every call");
    thread::sleep(after);
    assert!(link.key_count().is_err());
    assert_eq!(opened(), 2);
    assert!(link.key_count().is_ok());
}

/// A folder for the lease, with or without the marker.
fn lease_dir(name: &str, marked: bool) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("anemo-watchdog-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir(&dir).unwrap();
    if marked {
        std::fs::write(dir.join(lease::MARKER), "").unwrap();
    }
    dir
}

#[test]
fn a_rescue_without_the_marker_touches_no_fan() {
    let dir = lease_dir("unmarked", false);
    let smc = Arc::new(FakeSmc::m3_pro());
    smc.set_u8("F0Md", 1);
    let (pulse, theirs) = (Pulse::default(), smc.clone());
    rescue(&pulse, &dir, move || Ok(theirs), RESCUE_WITHIN, quiet);
    assert!(smc.writes().is_empty(), "another app's");
    assert!(pulse.closed.load(Ordering::SeqCst));
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_rescue_that_gets_stuck_itself_is_given_up() {
    let dir = lease_dir("stuck", true);
    let gate = Arc::new(Gate::default());
    gate.set(true);
    let theirs = gate.clone();
    let open = move || -> Result<Arc<FakeSmc>, SmcError> {
        theirs.pass();
        Err(SmcError::NoService)
    };
    let (done, wait) = mpsc::channel();
    let theirs = dir.clone();
    thread::spawn(move || {
        rescue(&Pulse::default(), &theirs, open, Duration::from_millis(100), quiet);
        let _ = done.send(());
    });
    assert!(wait.recv_timeout(Duration::from_secs(5)).is_ok());
    gate.set(false);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn looks_and_rescue_together_are_over_before_launchd_kills_it() {
    let worst = LOOK_EVERY * (LOOKS + 1) + RESCUE_WITHIN;
    assert!(worst < Duration::from_secs(30), "{worst:?}");
}
