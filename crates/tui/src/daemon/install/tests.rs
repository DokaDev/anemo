use std::cell::{Cell, RefCell};
use std::os::unix::fs::{MetadataExt as _, symlink};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;

use anemo_core::smc::fake::FakeSmc;
use tokio::sync::mpsc::unbounded_channel;

use super::*;
use crate::config::FanCurve;
use crate::daemon::aside::{Ask, Server};

/// A Mac of temporary folders, with a launchd that notes what it is told. An anemo there is a file
/// that says `anemo` and its version.
struct Mac {
    root: PathBuf,
    places: Places,
    /// The daemon it runs: a socket that answers.
    runs: RefCell<Option<Server>>,
    has: Cell<bool>,
    /// What goes wrong.
    does_not_stop: Cell<bool>,
    does_not_start: Cell<bool>,
    does_not_answer: Cell<bool>,
    /// It does not say whether it has the daemon.
    does_not_say: Cell<bool>,
    /// The fans, as the daemon left them.
    smc: RefCell<Arc<FakeSmc>>,
    /// What was asked of it, and what was in place then.
    asked: RefCell<Vec<String>>,
    /// How often its daemons were asked to step aside.
    asides: Arc<AtomicUsize>,
}

impl Drop for Mac {
    fn drop(&mut self) {
        self.runs.take();
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn anemo(version: &str) -> Vec<u8> {
    format!("anemo {version}\n").into_bytes()
}

impl Launchd for Mac {
    fn has_it(&self) -> Option<bool> {
        (!self.does_not_say.get()).then(|| self.has.get())
    }

    fn start(&self, plist: &Path) -> Result<(), String> {
        assert!(plist.exists() && self.places.anemo.exists() && self.places.curves.file().exists(), "all is in place");
        self.asked.borrow_mut().push(format!("start {}", self.there()));
        if self.does_not_start.get() {
            return Err("launchctl bootstrap: no".into());
        }
        assert!(!self.has.replace(true), "it has it already");
        if !self.does_not_answer.get() {
            let (tell, mut asks) = unbounded_channel();
            *self.runs.borrow_mut() = Some(Server::start(&self.places.lease_dir, self.places.owner, tell).unwrap());
            let asides = self.asides.clone();
            thread::spawn(move || {
                while let Some(ask) = asks.blocking_recv() {
                    if let Ask::Aside { done, .. } = ask {
                        asides.fetch_add(1, Ordering::SeqCst);
                        let _ = done.send(());
                    }
                }
            });
        }
        Ok(())
    }

    fn stop(&self) -> Result<(), String> {
        self.asked.borrow_mut().push(format!("stop {}", self.there()));
        if self.does_not_stop.get() {
            return Err("launchctl bootout: busy".into());
        }
        self.runs.take();
        if self.has.replace(false) { Ok(()) } else { Err("launchctl bootout: no such process".into()) }
    }

    fn version(&self, anemo: &Path) -> Option<String> {
        fs::read_to_string(anemo).ok()?.trim().strip_prefix("anemo ").map(String::from)
    }
}

fn curves(follow: &[u8]) -> Curves {
    let fan = |i: u8| (i, FanCurve { follow: follow.contains(&i), ..FanCurve::default() });
    Curves { fans: [fan(0), fan(1)].into() }
}

impl Mac {
    fn new(name: &str) -> Mac {
        let root = std::env::temp_dir().join(format!("anemo-in-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        for dir in ["Support", "LaunchDaemons", "log", "brew"] {
            fs::create_dir_all(root.join(dir)).unwrap();
        }
        let owner = fs::metadata(&root).unwrap().uid();
        let places = Places {
            top: root.clone(),
            owner,
            anemo: root.join("Support/anemo/anemo"),
            plist: root.join("LaunchDaemons").join(format!("{LABEL}.plist")),
            log: root.join("log/anemo.log"),
            lease_dir: root.join("run"),
            curves: Place::below(&root, owner),
            ends_within: Duration::from_millis(200),
            starts_within: Duration::from_millis(500),
        };
        Mac {
            root,
            places,
            runs: RefCell::default(),
            has: Cell::default(),
            does_not_stop: Cell::default(),
            does_not_start: Cell::default(),
            does_not_answer: Cell::default(),
            does_not_say: Cell::default(),
            smc: RefCell::new(smc()),
            asked: RefCell::default(),
            asides: Arc::default(),
        }
    }

    /// The version in place.
    fn there(&self) -> String {
        self.version(&self.places.anemo).unwrap_or_else(|| "none".into())
    }

    fn install_with(&self, version: &str, own: &Curves) -> Result<String, String> {
        let source = self.root.join("brew/anemo");
        fs::write(&source, anemo(version)).unwrap();
        let mut said = Vec::new();
        install(&self.places, self, (&source, version), own, || self.back(), &mut |line| said.push(line))
            .map(|()| said.join("\n"))
    }

    fn install(&self, version: &str) -> Result<String, String> {
        self.install_with(version, &curves(&[1]))
    }

    fn uninstall(&self, smc: &Arc<FakeSmc>) -> (Vec<String>, String) {
        let mut said = Vec::new();
        *self.smc.borrow_mut() = smc.clone();
        let done = uninstall(&self.places, self, || self.back(), &mut |line| said.push(line));
        (done.err().unwrap_or_default(), said.join("\n"))
    }

    fn back(&self) -> Result<Back, String> {
        hand_back(&self.places, Some("boot".into()), || Ok(self.smc.borrow().clone()))
    }

    /// It was killed as it held fan 0, which is as `smc` has it.
    fn killed(&self, smc: &Arc<FakeSmc>) {
        self.acquire().unwrap().mark().unwrap();
        smc.set_u8("F0Md", 1);
        *self.smc.borrow_mut() = smc.clone();
    }

    fn asked(&self) -> Vec<String> {
        self.asked.take()
    }

    /// Every file and folder, below the root.
    fn all(&self) -> Vec<String> {
        fn walk(dir: &Path, root: &Path, all: &mut Vec<String>) {
            for entry in fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                all.push(path.strip_prefix(root).unwrap().display().to_string());
                if path.symlink_metadata().unwrap().is_dir() {
                    walk(&path, root, all);
                }
            }
        }
        let mut all = Vec::new();
        walk(&self.root, &self.root, &mut all);
        all.retain(|path| !path.starts_with("brew"));
        all.sort();
        all
    }

    fn acquire(&self) -> Result<Lease, Refused> {
        Lease::acquire(&self.places.lease_dir, self.places.owner, Some("boot".into()))
    }
}

/// What a Mac has that never had a daemon, or has none any more.
const EMPTY: [&str; 3] = ["LaunchDaemons", "Support", "log"];

fn smc() -> Arc<FakeSmc> {
    Arc::new(FakeSmc::m3_pro())
}

#[test]
fn it_puts_a_copy_in_place_with_the_users_curves_and_has_launchd_run_it() {
    let mac = Mac::new("fresh");
    let said = mac.install("1.0.0").unwrap();
    assert!(said.contains("installed: anemo 1.0.0") && said.contains("follows your curves: fan 1"), "{said}");
    assert_eq!(mac.asked(), ["start 1.0.0"], "nothing was there to stop");
    assert_eq!(fs::read(&mac.places.anemo).unwrap(), anemo("1.0.0"));
    assert_eq!(mac.places.installed(), Some(Some("1.0.0".into())));
    let mode = |path: &Path| fs::symlink_metadata(path).unwrap().mode() & 0o7777;
    assert_eq!(mode(&mac.places.anemo), 0o755);
    assert_eq!(mode(&mac.places.plist), 0o644, "launchd takes no other");
    assert_eq!(mode(mac.places.folder()) & 0o022, 0);
    assert_eq!(mac.places.curves.read(), Ok(Some(curves(&[1]))));
    assert!(!mac.all().iter().any(|path| path.ends_with(".new") || path.ends_with(".copy")), "{:?}", mac.all());
}

#[test]
fn launchd_is_told_what_the_daemon_needs() {
    let mac = Mac::new("plist");
    fs::write(&mac.places.plist, plist(Path::new("/A & B/<anemo>"))).unwrap();
    let plutil = |args: &[&str]| {
        let out = Command::new("/usr/bin/plutil").args(args).arg(&mac.places.plist).output().unwrap();
        assert!(out.status.success(), "{args:?}: {out:?}");
        String::from_utf8(out.stdout).unwrap().trim().to_owned()
    };
    plutil(&["-lint"]);
    for (key, value) in [
        ("Label", LABEL),
        ("ProgramArguments.0", "/A & B/<anemo>"),
        ("ProgramArguments.1", "daemon"),
        ("ProgramArguments.2", "run"),
        ("ProgramArguments.3", "--log"),
        ("RunAtLoad", "true"),
        ("KeepAlive.SuccessfulExit", "false"),
        ("ExitTimeOut", "60"),
        ("ThrottleInterval", "10"),
        ("Umask", "18"),
    ] {
        assert_eq!(plutil(&["-extract", key, "raw", "-o", "-"]), value, "{key}");
    }
    let real = Places::system();
    assert!(real.ends_within > Duration::from_secs(60), "longer than launchd waits itself");
    assert_eq!(real.anemo.file_name().unwrap(), "anemo", "the name every anemo is looked for by");
}

#[test]
fn installed_again_it_is_replaced_and_keeps_its_curves() {
    let mac = Mac::new("again");
    mac.install("1.0.0").unwrap();
    mac.asked();
    // The same, a newer one and an older one.
    for (version, before) in [("1.0.0", "1.0.0"), ("2.0.0", "1.0.0"), ("0.9.0", "2.0.0")] {
        let said = mac.install_with(version, &curves(&[0])).unwrap();
        assert_eq!(
            mac.asked(),
            [format!("stop {before}"), format!("start {version}")],
            "the old one is there as it ends"
        );
        assert_eq!(said.contains(&format!("in place of {before}")), version != before, "{said}");
        assert!(said.contains("goes on with the curves it had: fan 1"), "{said}");
        assert_eq!(mac.places.curves.read(), Ok(Some(curves(&[1]))));
    }
}

#[test]
fn what_cannot_be_installed_leaves_the_daemon_that_runs_as_it_is() {
    let mac = Mac::new("refused");
    mac.install("1.0.0").unwrap();
    mac.asked();
    let as_it_was = |mac: &Mac| {
        assert_eq!((mac.asked(), mac.there(), mac.has.get()), (vec![], "1.0.0".into(), true));
        assert_eq!(
            mac.all().iter().filter(|p| p.contains(".new") || p.contains(".copy")).count(),
            0,
            "{:?}",
            mac.all()
        );
    };
    let chmod = |path: &Path, mode| fs::set_permissions(path, Permissions::from_mode(mode)).unwrap();
    for dir in ["Support", "Support/anemo", "LaunchDaemons"] {
        chmod(&mac.root.join(dir), 0o777);
        let why = mac.install("2.0.0").unwrap_err();
        assert!(why.contains("can be written by others") && !why.contains("remove it"), "{dir}: {why}");
        chmod(&mac.root.join(dir), 0o755);
        as_it_was(&mac);
    }
    let moved = mac.root.join("moved");
    fs::rename(mac.root.join("LaunchDaemons"), &moved).unwrap();
    symlink(&moved, mac.root.join("LaunchDaemons")).unwrap();
    assert!(mac.install("2.0.0").unwrap_err().contains("is a link"));
    fs::remove_file(mac.root.join("LaunchDaemons")).unwrap();
    fs::rename(&moved, mac.root.join("LaunchDaemons")).unwrap();
    as_it_was(&mac);
    // Curves that do not read: not written over.
    let file = mac.places.curves.file();
    fs::write(&file, "broken [").unwrap();
    assert!(mac.install("2.0.0").unwrap_err().contains("remove it, and install again"));
    assert_eq!(fs::read_to_string(&file).unwrap(), "broken [");
    as_it_was(&mac);
    mac.places.curves.write(&curves(&[1])).unwrap();
    // The one to copy was replaced by another just now.
    let source = mac.root.join("brew/anemo");
    fs::write(&source, anemo("6.6.6")).unwrap();
    let why =
        install(&mac.places, &mac, (&source, "2.0.0"), &curves(&[]), || panic!("nothing was stopped"), &mut |_| {})
            .unwrap_err();
    assert!(why.contains("says it is 6.6.6, not 2.0.0"), "{why}");
    as_it_was(&mac);
}

#[test]
fn a_daemon_that_does_not_end_is_not_replaced() {
    let mac = Mac::new("no-stop");
    mac.install("1.0.0").unwrap();
    mac.does_not_stop.set(true);
    assert!(mac.install("2.0.0").unwrap_err().contains("could not be stopped: launchctl bootout: busy"));
    assert_eq!((mac.there(), mac.has.get()), ("1.0.0".into(), true));
    mac.does_not_stop.set(false);
    mac.install("2.0.0").unwrap();
    assert_eq!(mac.there(), "2.0.0");
}

#[test]
fn one_that_does_not_start_or_answer_is_told_of_and_can_be_installed_again() {
    let mac = Mac::new("no-start");
    mac.does_not_start.set(true);
    assert_eq!(mac.install("1.0.0").unwrap_err(), "launchctl bootstrap: no · no fan is held by the daemon");
    mac.does_not_start.set(false);
    mac.does_not_answer.set(true);
    assert!(mac.install("1.0.0").unwrap_err().contains("it does not answer: see "));
    mac.does_not_answer.set(false);
    mac.install("1.0.0").unwrap();
    // One in a terminal, which launchd knows nothing of.
    let mac = Mac::new("foreground");
    let (tell, _asks) = unbounded_channel();
    let _other = Server::start(&mac.places.lease_dir, mac.places.owner, tell).unwrap();
    assert!(mac.install("1.0.0").unwrap_err().contains("which launchd did not start"));
}

#[test]
fn an_install_cut_short_anywhere_is_finished_by_another_and_taken_away_by_uninstall() {
    // What there is after each step, on top of the one before.
    let steps: [&str; 8] = ["", "Support/anemo", "copy.new", "copy", "anemo", "version", "curves", "plist"];
    for cut in 0..steps.len() {
        for uninstalls in [false, true] {
            let mac = Mac::new(&format!("cut-{cut}-{uninstalls}"));
            for step in &steps[1..=cut] {
                let folder = mac.places.folder().to_owned();
                match *step {
                    "Support/anemo" => fs::create_dir(&folder).unwrap(),
                    "copy.new" => fs::write(folder.join("anemo.copy.new"), "ane").unwrap(),
                    "copy" => fs::write(folder.join("anemo.copy"), anemo("0.5.0")).unwrap(),
                    "anemo" => fs::write(&mac.places.anemo, anemo("0.5.0")).unwrap(),
                    "version" => fs::write(mac.places.version(), "0.5.0").unwrap(),
                    "curves" => mac.places.curves.write(&curves(&[0])).unwrap(),
                    _ => fs::write(&mac.places.plist, "half a pl").unwrap(),
                }
            }
            if uninstalls {
                assert_eq!(mac.uninstall(&smc()).0, Vec::<String>::new(), "after {:?}", steps[cut]);
                assert_eq!(mac.all(), EMPTY, "after {:?}", steps[cut]);
            } else {
                mac.install("1.0.0").unwrap();
                assert_eq!((mac.there(), mac.has.get()), ("1.0.0".into(), true));
                assert!(!mac.all().iter().any(|p| p.contains(".new") || p.contains(".copy")), "{:?}", mac.all());
            }
        }
    }
}

#[test]
fn uninstall_takes_all_of_it_away_and_can_be_run_again() {
    let mac = Mac::new("gone");
    mac.install("1.0.0").unwrap();
    for file in ["run/status.toml", "run/starts", "run/hangs", "log/anemo.log", "log/anemo.log.0"] {
        fs::write(mac.root.join(file), "").unwrap();
    }
    mac.acquire().unwrap();
    mac.asked();
    let (wrong, said) = mac.uninstall(&smc());
    assert_eq!(wrong, Vec::<String>::new());
    assert!(said.contains("no fan is held by the daemon"), "{said}");
    assert_eq!(mac.asked(), ["stop 1.0.0"], "before anything is removed");
    // The lock stays: an anemo may have it open.
    assert_eq!(mac.all(), ["LaunchDaemons", "Support", "log", "run", "run/control.lock"]);
    let (wrong, _) = mac.uninstall(&smc());
    assert!(wrong.is_empty() && mac.asked().is_empty(), "nothing to do is no failure");
}

#[test]
fn uninstall_makes_sure_that_the_fans_are_back() {
    let held = || {
        let smc = FakeSmc::m3_pro();
        smc.set_u8("F0Md", 1);
        Arc::new(smc)
    };
    // Killed as it was stopped: its mark is there.
    let mac = Mac::new("back");
    mac.install("1.0.0").unwrap();
    mac.acquire().unwrap().mark().unwrap();
    let smc = held();
    let (wrong, said) = mac.uninstall(&smc);
    assert!(wrong.is_empty() && said.contains("handed back, and read so"), "{wrong:?} {said}");
    assert_eq!(smc.u8_of("F0Md"), Some(0));
    assert!(!mac.root.join("run/owned").exists());
    // Without one a held fan is another app's.
    let smc = held();
    assert!(mac.uninstall(&smc).0.is_empty() && smc.writes().is_empty());
    // One that refuses: said, and the rest is kept for another try. It does not start again.
    mac.install("1.0.0").unwrap();
    let smc = held();
    mac.killed(&smc);
    smc.refuse("F0Md", 0x86);
    let (wrong, _) = mac.uninstall(&smc);
    assert!(wrong[0].contains("F0Md") && wrong[0].contains("anemo --restore"), "{wrong:?}");
    assert!(wrong[1].contains("anemo daemon uninstall"), "{wrong:?}");
    assert!(!mac.places.plist.exists() && !mac.has.get());
    assert!(mac.root.join("run/owned").exists() && mac.places.anemo.exists() && mac.places.curves.file().exists());
    smc.allow("F0Md");
    assert_eq!(mac.uninstall(&smc).0, Vec::<String>::new());
    assert_eq!((smc.u8_of("F0Md"), mac.places.folder().exists()), (Some(0), false));
    // An anemo with a screen controls them: they are its own.
    let mut app = mac.acquire().unwrap();
    app.mark().unwrap();
    let smc = held();
    let (wrong, said) = mac.uninstall(&smc);
    assert!(wrong.is_empty() && said.contains("an anemo controls the fans"), "{wrong:?} {said}");
    assert!(smc.writes().is_empty());
}

#[test]
fn a_daemon_that_does_not_stop_is_told_of_and_does_not_start_again() {
    let mac = Mac::new("stays");
    mac.install("1.0.0").unwrap();
    mac.does_not_stop.set(true);
    let (wrong, _) = mac.uninstall(&smc());
    assert!(wrong[0].contains("could not be stopped") && wrong[1].contains("anemo daemon uninstall"), "{wrong:?}");
    assert!(!mac.places.plist.exists() && mac.places.anemo.exists(), "it runs still, but not after a restart");
    mac.does_not_stop.set(false);
    assert_eq!(mac.uninstall(&smc()).0, Vec::<String>::new());
    assert!(!mac.places.folder().exists());
}

#[test]
fn uninstall_leaves_what_is_not_its_own() {
    let mac = Mac::new("others");
    mac.install("1.0.0").unwrap();
    fs::write(mac.places.folder().join("notes.txt"), "mine").unwrap();
    let (wrong, said) = mac.uninstall(&smc());
    assert!(wrong.is_empty() && said.contains("there is something else in it"), "{wrong:?} {said}");
    assert_eq!(mac.all().iter().filter(|p| p.starts_with("Support/")).count(), 2, "{:?}", mac.all());
    // A folder that somebody else could have put there: nothing is removed through it.
    let mac = Mac::new("planted");
    let target = mac.root.join("target");
    fs::create_dir(&target).unwrap();
    for file in ["anemo", "curves.toml", "status.toml", "starts"] {
        fs::write(target.join(file), "").unwrap();
    }
    symlink(&target, mac.places.folder()).unwrap();
    symlink(&target, &mac.places.lease_dir).unwrap();
    assert_eq!(mac.places.installed(), Some(None), "nor is it asked who it is");
    let (wrong, _) = mac.uninstall(&smc());
    assert!(wrong.iter().any(|why| why.contains("its folder is not root's alone")), "{wrong:?}");
    assert_eq!(fs::read_dir(&target).unwrap().count(), 4);
}

#[test]
fn apply_gives_the_daemon_the_curves_of_the_user_and_has_it_read_them() {
    let mac = Mac::new("apply");
    let apply = |own: &Curves| {
        let mut said = String::new();
        apply(&mac.places, own, Duration::from_secs(5), &mut |line| said = line).map(|()| said)
    };
    assert!(apply(&curves(&[0])).unwrap_err().contains("anemo daemon install"));
    assert!(!mac.places.curves.file().exists(), "none is made without a daemon");
    mac.install("1.0.0").unwrap();
    assert_eq!(apply(&curves(&[0])).unwrap(), "the daemon follows your curves: fan 0");
    assert_eq!(mac.places.curves.read(), Ok(Some(curves(&[0]))));
    assert_eq!(mac.asides.load(Ordering::SeqCst), 1, "it steps aside, and reads them as it goes on");
    // Not running now.
    mac.stop().unwrap();
    assert!(apply(&curves(&[])).unwrap().contains("follows no curve once it runs"));
    // What does not read is not written over.
    fs::write(mac.places.curves.file(), "broken [").unwrap();
    assert!(apply(&curves(&[0])).is_err());
    assert_eq!(fs::read_to_string(mac.places.curves.file()).unwrap(), "broken [");
}

#[test]
fn status_says_what_there_is_and_what_to_run() {
    let mac = Mac::new("status");
    let status = |version: &str, told: Option<Status>| {
        let (words, runs) = status(&mac.places, &mac, version, told);
        (words.join("\n"), runs)
    };
    assert_eq!(status("1.0.0", None), ("not installed: anemo daemon install".into(), false));
    mac.install("1.0.0").unwrap();
    let told = |state: &str| Status {
        version: "1.0.0".into(),
        pid: 42,
        state: state.into(),
        hot: false,
        fans: [("1".into(), "following its curve".into())].into(),
    };
    let (words, runs) = status("1.0.0", Some(told("running")));
    assert!(runs && !words.contains("install\n") && !words.contains("this anemo is"), "{words}");
    for part in
        ["installed: anemo 1.0.0", "runs, pid 42: following curves", "fan 1: following its curve", "followed by fan 1"]
    {
        assert!(words.contains(part), "{part}: {words}");
    }
    assert!(status("1.0.0", Some(told("aside"))).0.contains("standing aside"));
    // After an upgrade of the other.
    let (words, _) = status("2.0.0", Some(told("running")));
    assert!(
        words.contains("this anemo is 2.0.0, and works with it") && words.contains("anemo daemon install"),
        "{words}"
    );
    // launchd has it, but it says nothing of itself: it waits for the lease, say.
    let (words, runs) = status("1.0.0", None);
    assert!(runs && words.contains("does nothing with the fans now"), "{words}");
    mac.stop().unwrap();
    let (words, runs) = status("1.0.0", None);
    assert!(!runs && words.contains("does not run: anemo daemon install starts it"), "{words}");
    fs::remove_file(&mac.places.plist).unwrap();
    fs::write(mac.places.curves.file(), "broken [").unwrap();
    let (words, _) = status("1.0.0", None);
    assert!(words.contains("not finished") && words.contains("its curves are not used"), "{words}");
}

#[test]
fn what_the_daemon_says_counts_only_while_it_lives_and_is_its_own() {
    let mac = Mac::new("told");
    let dir = &mac.places.lease_dir;
    let read = |alive: &[u32]| Status::read(dir, mac.places.owner, alive);
    assert_eq!(read(&[42]), None);
    lease::folder(dir, mac.places.owner).unwrap();
    let file = dir.join("status.toml");
    fs::write(&file, "version = \"1\"\npid = 42\nstate = \"idle\"\nhot = false\n[fans]\n").unwrap();
    assert_eq!(read(&[7, 42]).unwrap().state, "idle");
    assert_eq!(read(&[7]), None, "it was killed");
    assert_eq!(Status::read(dir, mac.places.owner + 1, &[42]), None);
    fs::set_permissions(&file, Permissions::from_mode(0o666)).unwrap();
    assert_eq!(read(&[42]), None);
    fs::remove_file(&file).unwrap();
    fs::write(&file, "pid = 42").unwrap();
    assert_eq!(read(&[42]), None);
}

#[test]
fn whoever_asks_for_its_version_runs_nothing_and_trusts_only_a_safe_folder() {
    let mac = Mac::new("version");
    assert_eq!(mac.places.installed(), None);
    // A trial build is told from the release.
    mac.install("0.4.0-test.1").unwrap();
    assert_eq!(mac.places.installed(), Some(Some("0.4.0-test.1".into())));
    // Not what the copy itself says: it is not run.
    fs::write(&mac.places.anemo, anemo("6.6.6")).unwrap();
    assert_eq!(mac.places.installed(), Some(Some("0.4.0-test.1".into())));
    let chmod = |path: &Path, mode| fs::set_permissions(path, Permissions::from_mode(mode)).unwrap();
    for path in [mac.root.join("Support"), mac.places.folder().to_owned(), mac.places.version()] {
        let mode = path.metadata().unwrap().mode() & 0o777;
        chmod(&path, mode | 0o022);
        assert_eq!(mac.places.installed(), Some(None), "{path:?}");
        chmod(&path, mode);
    }
    chmod(mac.places.folder(), 0o777);
    let (words, _) = status(&mac.places, &mac, "1.0.0", None);
    assert!(words.iter().any(|w| w.starts_with("not safe: ")), "{words:?}");
    chmod(mac.places.folder(), 0o755);
    for odd in ["", "1.0\u{1b}[31m", "a version", &"9".repeat(50)] {
        fs::write(mac.places.version(), odd).unwrap();
        assert_eq!(mac.places.installed(), Some(None), "{odd:?}");
    }
}

#[test]
fn an_install_that_fails_after_the_old_daemon_ended_hands_back_what_that_one_held() {
    let mac = Mac::new("fails-held");
    mac.install("1.0.0").unwrap();
    let smc = smc();
    mac.killed(&smc);
    mac.does_not_start.set(true);
    let why = mac.install("2.0.0").unwrap_err();
    assert!(why.contains("bootstrap: no") && why.contains("handed back, and read so"), "{why}");
    assert_eq!(smc.u8_of("F0Md"), Some(0));
    mac.killed(&smc);
    smc.refuse("F0Md", 0x86);
    let why = mac.install("2.0.0").unwrap_err();
    assert!(why.contains("F0Md") && why.contains("anemo --restore"), "{why}");
}

#[test]
fn only_what_launchd_says_it_cannot_find_is_not_there() {
    let not_found = "Bad request.\nCould not find service \"io.github.dokadev.anemo\" in domain for system\n";
    assert_eq!(found(true, ""), Some(true));
    assert_eq!(found(false, not_found), Some(false));
    for other in ["", "Operation not permitted", "Input/output error"] {
        assert_eq!(found(false, other), None, "{other:?}");
    }
}

#[test]
fn when_launchd_does_not_say_the_daemon_is_taken_to_be_there_and_its_socket_tells() {
    let mac = Mac::new("unknown");
    mac.does_not_say.set(true);
    // On a Mac without one it goes on: none answers.
    mac.install("1.0.0").unwrap();
    assert_eq!(mac.asked(), ["stop none", "start 1.0.0"]);
    let (words, runs) = status(&mac.places, &mac, "1.0.0", None);
    assert!(!runs && words.iter().any(|w| w.contains("does not say whether it has it")), "{words:?}");
    // One that answers still is not replaced, nor taken away.
    mac.does_not_stop.set(true);
    assert!(mac.install("2.0.0").unwrap_err().contains("could not be stopped"));
    assert_eq!(mac.there(), "1.0.0");
    assert!(mac.uninstall(&smc()).0[0].contains("could not be stopped"));
    assert!(mac.places.anemo.exists());
    mac.does_not_stop.set(false);
    assert_eq!(mac.uninstall(&smc()).0, Vec::<String>::new());
    assert!(!mac.places.folder().exists());
}

#[test]
fn a_daemon_that_may_be_there_still_with_the_fans_is_not_taken_for_an_anemo() {
    let mac = Mac::new("maybe");
    mac.install("1.0.0").unwrap();
    // launchd says nothing and stops nothing, and the socket is gone; the daemon has the fans.
    mac.does_not_say.set(true);
    mac.does_not_stop.set(true);
    mac.runs.take();
    let mut lease = mac.acquire().unwrap();
    lease.mark().unwrap();
    let (wrong, _) = mac.uninstall(&smc());
    assert!(
        wrong[0].contains("not certain that the daemon ended") && wrong[0].contains("restart the Mac"),
        "{wrong:?}"
    );
    assert!(wrong[1].contains("anemo daemon uninstall"), "{wrong:?}");
    assert!(!mac.places.plist.exists() && mac.places.anemo.exists(), "the rest is kept");
    // Stopped for certain, whoever has the fans is an anemo with a screen.
    mac.does_not_stop.set(false);
    assert_eq!(mac.uninstall(&smc()).0, Vec::<String>::new());
    drop(lease);
}

#[test]
fn the_fans_of_an_anemo_that_dies_just_then_are_handed_back() {
    let mac = Mac::new("dies");
    mac.install("1.0.0").unwrap();
    let mut lease = mac.acquire().unwrap();
    lease.mark().unwrap();
    let smc = smc();
    smc.set_u8("F0Md", 1);
    // Its lock is held a moment longer.
    let child = thread::spawn(move || {
        sleep(lease::LOOK_EVERY * 3 / 2);
        drop(lease);
    });
    let (wrong, said) = mac.uninstall(&smc);
    child.join().unwrap();
    assert!(wrong.is_empty() && said.contains("handed back, and read so"), "{wrong:?} {said}");
    assert_eq!(smc.u8_of("F0Md"), Some(0));
}
