//! Folders for the tests. Each is its own, and gone with it, when a test fails too. They lie in one
//! folder for this run of the tests, which goes with the last of them, and that in one for all runs.
//! A run that was killed leaves its own behind: the next one that needs a folder clears it away. It
//! knows a run that lives by a file that this keeps locked, and that no way to end leaves locked.

use std::fs::{self, File};
use std::ops::Deref;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

/// In the system's temporary folder. The names are short: so must a socket's path be.
const ALL: &str = "anemo-tests";
const LOCK: &str = "lock";
/// A run without its lock file is only being made, unless it is older than this.
const MADE_WITHIN: Duration = Duration::from_secs(60);

/// This run's, while there is any folder in it.
static RUN: Mutex<Option<Run>> = Mutex::new(None);

struct Run {
    path: PathBuf,
    _lock: File,
    made: usize,
    now: usize,
}

impl Run {
    fn begin() -> Run {
        let all = std::env::temp_dir().join(ALL);
        fs::create_dir_all(&all).unwrap();
        clear(&all);
        let path = all.join(std::process::id().to_string());
        let _ = fs::remove_dir_all(&path);
        // The lock file is only seen in the folder once it is locked.
        let new = path.with_extension("new");
        let lock = File::create(&new).unwrap();
        lock.lock().unwrap();
        fs::create_dir(&path).unwrap();
        fs::rename(&new, path.join(LOCK)).unwrap();
        Run { path, _lock: lock, made: 0, now: 0 }
    }
}

/// Clears away what runs that were killed left in `all`.
fn clear(all: &Path) {
    for left in fs::read_dir(all).unwrap().flatten().map(|entry| entry.path()) {
        let dead = match File::open(left.join(LOCK)) {
            Ok(lock) => lock.try_lock().is_ok(),
            Err(_) => fs::metadata(&left)
                .and_then(|meta| meta.modified())
                .is_ok_and(|made| made.elapsed().is_ok_and(|ago| ago > MADE_WITHIN)),
        };
        if dead {
            let _ = fs::remove_dir_all(&left).or_else(|_| fs::remove_file(&left));
        }
    }
}

/// A folder of a test's own, or a place in one, which stands for its path.
#[derive(Debug)]
pub struct Folder {
    folder: PathBuf,
    path: PathBuf,
}

impl Folder {
    pub fn new() -> Folder {
        let mut run = RUN.lock().unwrap_or_else(PoisonError::into_inner);
        let run = run.get_or_insert_with(Run::begin);
        (run.made, run.now) = (run.made + 1, run.now + 1);
        let folder = run.path.join(run.made.to_string());
        fs::create_dir(&folder).unwrap();
        Folder { path: folder.clone(), folder }
    }

    /// `place` in a new folder. It is not made.
    pub fn with(place: &str) -> Folder {
        let mut folder = Folder::new();
        folder.path = folder.folder.join(place);
        folder
    }
}

impl Deref for Folder {
    type Target = Path;

    fn deref(&self) -> &Path {
        &self.path
    }
}

impl AsRef<Path> for Folder {
    fn as_ref(&self) -> &Path {
        self
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.folder);
        let mut run = RUN.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(ends) = run.as_mut() {
            ends.now -= 1;
        }
        if let Some(ends) = run.take_if(|run| run.now == 0) {
            let _ = fs::remove_dir_all(&ends.path);
        }
    }
}

#[test]
fn a_folder_goes_with_its_test_also_when_that_fails() {
    let folder = Folder::new();
    let (this, other) = (folder.to_path_buf(), Folder::with("not/made"));
    assert!(this.is_dir() && !other.exists() && other.folder != this);
    let failed = std::panic::catch_unwind(move || {
        fs::write(folder.join("file"), "").unwrap();
        std::panic::resume_unwind(Box::new("the test fails"));
    });
    assert!(failed.is_err() && !this.exists());
}

#[test]
fn what_a_killed_run_left_is_cleared_and_what_a_live_one_has_is_not() {
    let all = Folder::new();
    let made = |name: &str, lock: bool| {
        let run = all.join(name);
        fs::create_dir_all(run.join("1")).unwrap();
        lock.then(|| File::create(run.join(LOCK)).unwrap())
    };
    let lives = made("lives", true).unwrap();
    lives.lock().unwrap();
    made("killed", true);
    made("only-being-made", false);
    let old = made("never-made", false);
    assert!(old.is_none());
    let long_ago = std::time::SystemTime::now() - MADE_WITHIN * 2;
    File::open(all.join("never-made")).unwrap().set_modified(long_ago).unwrap();
    // A process that is just being started may have a copy of the lock for a moment.
    std::thread::sleep(Duration::from_millis(100));
    clear(&all);
    let left = ["lives", "killed", "only-being-made", "never-made"].map(|name| all.join(name).exists());
    assert_eq!(left, [true, false, true, false]);
}
