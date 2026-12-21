use std::os::unix::fs::{PermissionsExt as _, symlink};
use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};
use std::sync::atomic::{AtomicUsize, Ordering};

use anemo_core::control::{FanControl, Request};
use anemo_core::sample::Sampler;
use anemo_core::smc::KeyInfo;
use anemo_core::smc::fake::FakeSmc;

use super::*;

/// A folder of its own to put the lease's in, and the user it belongs to.
struct Scratch {
    root: PathBuf,
    owner: u32,
}

impl Scratch {
    fn new(name: &str) -> Scratch {
        let root = std::env::temp_dir().join(format!("anemo-lease-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir(&root).unwrap();
        let owner = fs::metadata(&root).unwrap().uid();
        Scratch { root, owner }
    }

    fn dir(&self) -> PathBuf {
        self.root.join("anemo")
    }

    fn marker(&self) -> PathBuf {
        self.dir().join("owned")
    }

    fn acquire(&self, boot: &str) -> Result<Lease, Refused> {
        Lease::acquire(&self.dir(), self.owner, Some(boot.into()))
    }

    fn take(&self, smc: &FakeSmc, boot: &str) -> Result<Taken, Refused> {
        Lease::take(smc, &self.dir(), self.owner, Some(boot.into()), |_| {})
    }

    /// An anemo of `boot` that marked the fans and was killed.
    fn killed(&self, boot: &str) {
        self.acquire(boot).unwrap().mark().unwrap();
        assert!(self.marker().exists(), "a lease dropped without clearing leaves its marker");
    }

    fn unusable(&self) -> String {
        match self.acquire("a") {
            Err(Refused::Unusable(e)) => e.to_string(),
            other => panic!("{other:?}"),
        }
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

/// The fans as a killed anemo leaves them.
fn held() -> FakeSmc {
    let smc = FakeSmc::m3_pro();
    smc.set_u8("F0Md", 1);
    smc.set_u8("F1Md", 1);
    smc.set_u8("Ftst", 1);
    smc
}

fn modes(smc: &FakeSmc) -> [Option<u8>; 3] {
    [smc.u8_of("F0Md"), smc.u8_of("F1Md"), smc.u8_of("Ftst")]
}

#[test]
fn the_next_anemo_knows_when_an_unlock_was_written_back() {
    let s = Scratch::new("relocked");
    let ago = |s: &Scratch| s.acquire("a").unwrap().relocked();
    assert_eq!(ago(&s), None, "a lock file made just now says nothing");
    s.acquire("a").unwrap().note_relocked(Duration::from_secs(100));
    s.acquire("a").unwrap().note_relocked(Duration::from_secs(2));
    let known = ago(&s).unwrap();
    assert!((2.0..5.0).contains(&known.as_secs_f64()), "{known:?}");
    // It is what the controller goes by, which takes no fan meanwhile.
    let smc = std::sync::Arc::new(FakeSmc::m3_pro());
    let mut sampler = Sampler::discover(smc.clone()).unwrap();
    let now = Instant::now();
    s.acquire("a").unwrap().note_relocked(Duration::ZERO);
    let (mut control, lease) = s.take(&smc, "a").unwrap().control(&smc, &sampler.sample(now), now).unwrap();
    control.request(&smc, Request::Hold { fan: 0, rpm: 2000.0 }, now);
    assert_eq!(control.status().fan(0), Some(FanControl::Taking { target: 2000.0 }));
    assert!(smc.writes().is_empty());
    drop(lease);
    // A clock set back, or what no anemo wrote, is as good as nothing.
    for text in ["99999999999999\n", "", "soon", "-1", "1\n"] {
        fs::write(s.dir().join("control.lock"), text).unwrap();
        assert!(ago(&s).is_none_or(|ago| ago > Duration::from_secs(1000)), "{text:?}");
    }
}

#[test]
fn a_lock_held_a_moment_longer_than_its_anemo_does_not_refuse_the_next() {
    let s = Scratch::new("lingers");
    let lease = s.acquire("a").unwrap();
    // As by a process that was being started: it has the file open too, until it runs its program.
    let copy = lease.lock().unwrap();
    drop(lease);
    let child = std::thread::spawn(move || {
        sleep(LOOK_EVERY * 3 / 2);
        drop(copy);
    });
    s.acquire("a").expect("the anemo that had it is gone");
    child.join().unwrap();
    // One that lives is told from that.
    let _lives = s.acquire("a").unwrap();
    assert!(matches!(s.acquire("a"), Err(Refused::Busy)));
}

#[test]
fn a_killed_anemos_unlock_was_written_back_just_now() {
    for (ftst, known) in [(1, true), (0, false)] {
        let s = Scratch::new(&format!("killed-unlock-{ftst}"));
        s.killed("a");
        let smc = held();
        smc.set_u8("Ftst", ftst);
        assert_eq!(s.take(&smc, "a").unwrap().lease.relocked().is_some(), known, "Ftst was {ftst}");
    }
}

#[test]
fn a_second_anemo_is_refused_until_the_first_ends_and_touches_nothing() {
    let s = Scratch::new("second");
    let smc = held();
    let mut first = s.acquire("a").unwrap();
    first.mark().unwrap();
    assert!(matches!(s.take(&smc, "a"), Err(Refused::Busy)));
    assert!(smc.writes().is_empty(), "the fans are the first one's");
    assert!(s.marker().exists(), "and so is the marker");
    first.clear().unwrap();
    drop(first);
    assert!(s.take(&FakeSmc::m3_pro(), "a").is_ok());
}

#[test]
fn what_a_killed_anemo_held_is_handed_back_and_the_marker_removed() {
    let s = Scratch::new("killed");
    s.killed("a");
    let smc = held();
    let _lease = s.take(&smc, "a").unwrap();
    assert_eq!(modes(&smc), [Some(0); 3]);
    assert!(!s.marker().exists());
}

#[test]
fn without_a_marker_a_manual_fan_is_another_apps_and_left_alone() {
    let s = Scratch::new("other-app");
    let smc = held();
    let _lease = s.take(&smc, "a").unwrap();
    assert!(smc.writes().is_empty());
    assert_eq!(modes(&smc), [Some(1); 3]);
}

#[test]
fn a_marker_from_an_earlier_boot_is_removed_without_touching_the_fans() {
    let s = Scratch::new("boot");
    s.killed("before");
    let smc = held();
    let _lease = s.take(&smc, "now").unwrap();
    assert!(smc.writes().is_empty(), "the restart reset the SMC: these are another app's");
    assert!(!s.marker().exists());
}

#[test]
fn in_doubt_about_the_boot_the_fans_are_handed_back() {
    let s = Scratch::new("doubt");
    // Neither this boot nor the marker's is known, then only the marker's.
    for (written, now) in [("", Some("a")), ("a", None)] {
        s.killed(written);
        let smc = held();
        drop(Lease::take(&smc, &s.dir(), s.owner, now.map(String::from), |_| {}).unwrap());
        assert_eq!(modes(&smc), [Some(0); 3], "marker {written:?}, boot {now:?}");
    }
    // A marker that cannot be read counts as one.
    fs::create_dir(s.marker()).unwrap();
    let smc = held();
    assert!(matches!(s.take(&smc, "a"), Err(Refused::Unusable(_))), "a folder cannot be removed as a file");
    assert_eq!(modes(&smc), [Some(0); 3]);
}

#[test]
fn the_marker_stays_until_every_fan_is_back() {
    let s = Scratch::new("stuck");
    s.killed("a");
    let smc = held();
    smc.refuse("F1Md", 0x86);
    let taken = s.take(&smc, "a").unwrap();
    assert_eq!(taken.stuck.iter().map(|(k, _)| k.to_string()).collect::<Vec<_>>(), ["F1Md"]);
    assert!(taken.lease.marked() && s.marker().exists());
    assert!(matches!(s.acquire("a"), Err(Refused::Busy)), "the lease is kept, to try on");
    drop(taken);
    assert!(s.marker().exists());
    // The lock is free again, and the next try finishes the job.
    smc.allow("F1Md");
    let _lease = s.take(&smc, "a").unwrap();
    assert_eq!(modes(&smc), [Some(0); 3]);
    assert!(!s.marker().exists());
}

#[test]
fn a_write_of_the_killed_anemo_that_lands_late_is_handed_back_too() {
    let s = Scratch::new("late");
    s.killed("a");
    let smc = FakeSmc::m3_pro();
    // The mode write was answered, but the first read still shows automatic.
    smc.lag_writes("F0Md", 2);
    let (key, ty) = (Key::from_static("F0Md"), Key::from_static("ui8 "));
    smc.write_with(key, KeyInfo { size: 1, ty }, &[1]).unwrap();
    let _lease = s.take(&smc, "a").unwrap();
    smc.land_writes();
    assert_eq!(smc.u8_of("F0Md"), Some(0));
}

#[test]
fn the_folder_and_files_are_the_owners_alone() {
    let s = Scratch::new("modes");
    let mut lease = s.acquire("a").unwrap();
    lease.mark().unwrap();
    let mode = |path: PathBuf| fs::symlink_metadata(path).unwrap().mode() & 0o777;
    assert_eq!(mode(s.dir()) & !0o755, 0);
    assert_eq!(mode(s.dir().join("control.lock")), 0o600);
    assert_eq!(mode(s.marker()), 0o600);
    assert_eq!(fs::read_to_string(s.marker()).unwrap(), "a");
}

#[test]
fn a_planted_folder_or_lock_is_refused() {
    let s = Scratch::new("planted");
    // A link to a folder that would do.
    let elsewhere = s.root.join("elsewhere");
    fs::create_dir(&elsewhere).unwrap();
    symlink(&elsewhere, s.dir()).unwrap();
    assert!(s.unusable().contains("is not what anemo made"));
    assert_eq!(fs::read_dir(&elsewhere).unwrap().count(), 0, "nothing is written through the link");
    fs::remove_file(s.dir()).unwrap();
    // A folder others can write.
    fs::create_dir(s.dir()).unwrap();
    fs::set_permissions(s.dir(), fs::Permissions::from_mode(0o775)).unwrap();
    assert!(s.unusable().contains("can be written by other users"));
    fs::set_permissions(s.dir(), fs::Permissions::from_mode(0o755)).unwrap();
    // Someone else's folder.
    let other = Lease::acquire(&s.dir(), s.owner + 1, None);
    assert!(matches!(other, Err(Refused::Unusable(e)) if e.to_string().contains("belongs to another user")));
    // A lock that is a link.
    let target = elsewhere.join("target");
    symlink(&target, s.dir().join("control.lock")).unwrap();
    s.unusable();
    assert!(!target.exists(), "nor made through it");
}

#[test]
fn a_leftover_partial_marker_is_replaced_not_written_through() {
    let s = Scratch::new("partial");
    let mut lease = s.acquire("a").unwrap();
    let target = s.root.join("target");
    fs::write(&target, "untouched").unwrap();
    symlink(&target, s.dir().join("owned.partial")).unwrap();
    lease.mark().unwrap();
    assert_eq!(fs::read_to_string(&target).unwrap(), "untouched");
    assert!(fs::symlink_metadata(s.marker()).unwrap().is_file());
}

#[test]
fn a_partial_marker_does_not_count_as_one() {
    let s = Scratch::new("half");
    drop(s.acquire("a").unwrap());
    // Killed before the marker was whole: the SMC was not written yet.
    fs::write(s.dir().join("owned.partial"), "a").unwrap();
    let smc = held();
    let _lease = s.take(&smc, "a").unwrap();
    assert!(smc.writes().is_empty(), "these are another app's");
}

/// What a kill unwinds with: a lease dropped by it leaves what a killed process does, the lock
/// free and the marker as it was.
struct Killed;

/// An SMC whose user is killed at a write: before it lands, or just after.
struct KilledAt<'a> {
    smc: &'a FakeSmc,
    writes_left: AtomicUsize,
    lands: bool,
}

impl SmcIo for KilledAt<'_> {
    fn key_count(&self) -> Result<u32, SmcError> {
        self.smc.key_count()
    }

    fn key_at(&self, index: u32) -> Result<Key, SmcError> {
        self.smc.key_at(index)
    }

    fn key_info(&self, key: Key) -> Result<KeyInfo, SmcError> {
        self.smc.key_info(key)
    }

    fn read_with(&self, key: Key, info: KeyInfo) -> Result<Vec<u8>, SmcError> {
        self.smc.read_with(key, info)
    }

    fn write_with(&self, key: Key, info: KeyInfo, bytes: &[u8]) -> Result<(), SmcError> {
        let last = self.writes_left.fetch_sub(1, Ordering::Relaxed) == 0;
        if last && !self.lands {
            resume_unwind(Box::new(Killed));
        }
        let result = self.smc.write_with(key, info, bytes);
        if last {
            resume_unwind(Box::new(Killed));
        }
        result
    }
}

#[test]
fn a_kill_at_any_write_of_the_recovery_is_recovered_by_the_one_after() {
    let s = Scratch::new("again");
    // Recovery writes three keys: both modes and `Ftst`.
    for (writes_left, lands) in (0..3).flat_map(|n| [(n, false), (n, true)]) {
        s.killed("a");
        let smc = held();
        let killed = KilledAt { smc: &smc, writes_left: AtomicUsize::new(writes_left), lands };
        let ended = catch_unwind(AssertUnwindSafe(|| {
            Lease::take(&killed, &s.dir(), s.owner, Some("a".into()), |_| {}).is_ok()
        }));
        assert!(ended.is_err_and(|e| e.is::<Killed>()), "killed at write {writes_left}");
        assert!(s.marker().exists(), "killed at write {writes_left}, landed: {lands}");
        let _lease = s.take(&smc, "a").unwrap();
        assert_eq!(modes(&smc), [Some(0); 3], "killed at write {writes_left}, landed: {lands}");
        assert!(!s.marker().exists());
    }
}

#[test]
fn recovery_is_told_of_before_it_starts_and_only_when_there_is_any() {
    let s = Scratch::new("told");
    let smc = held();
    let take = |told: &mut bool| {
        Lease::take(&smc, &s.dir(), s.owner, Some("a".into()), |_| {
            assert_eq!(modes(&smc), [Some(1); 3], "before");
            *told = true;
        })
        .unwrap()
    };
    let mut told = false;
    drop(take(&mut told));
    assert!(!told);
    s.killed("a");
    drop(take(&mut told));
    assert!(told);
}
