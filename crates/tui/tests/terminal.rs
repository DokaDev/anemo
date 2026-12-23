//! The demo build of anemo in a terminal of its own, as a user runs it. With a daemon, windows are a
//! remote control: what one changes the others show, and the fans stay as set whatever becomes of a
//! window or of the daemon. Holding the fans itself, as `sudo anemo` does without one, every plain
//! way of leaving hands them back and puts the terminal right. Run with
//! `cargo test -p anemo-tui --features demo --test terminal`. The unlock takes as long as on the
//! machine it copies, so each of these takes some seconds; nothing here sleeps for a fixed time.

use std::fs;
use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::process::{self, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use portable_pty::{Child, CommandBuilder, ExitStatus, MasterPty, PtySize, native_pty_system};

const ANEMO: &str = env!("CARGO_BIN_EXE_anemo");
/// How often anything is looked for, and how long between: far longer than an unlock and the
/// controller's own limits. Looks are counted, not seconds: a slow machine is slow at both.
const LOOKS: u32 = 1800;
const BETWEEN: Duration = Duration::from_millis(50);

/// The highest speed of fan 0, and 500 rpm less, as the SMC is told and as a window shows it.
const MAX: u16 = 5349;
const AT_MAX: &str = "→ 5,349";
const LESS: u16 = 4849;
const AT_LESS: &str = "→ 4,849";
const PAGE_DOWN: &str = "\x1b[6~";

/// The folder of one demo Mac, gone when the test is.
struct Folder(PathBuf);

impl Folder {
    fn new(name: &str) -> Folder {
        let dir = std::env::temp_dir().join(format!("anemo-pty-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Folder(dir)
    }

    fn read(&self, name: &str) -> String {
        fs::read_to_string(self.0.join(name)).unwrap_or_default()
    }

    /// What the anemo started last wrote to the SMC.
    fn log(&self) -> Vec<String> {
        self.log_of(&self.pid())
    }

    /// What the process `pid` wrote to the SMC.
    fn log_of(&self, pid: &str) -> Vec<String> {
        let its = format!("{pid} ");
        let log = self.read("smc.log");
        log.lines().filter_map(|l| l.strip_prefix(&its)).filter(|l| *l != "open").map(str::to_owned).collect()
    }

    fn pid(&self) -> String {
        let log = self.read("smc.log");
        log.lines().rev().find_map(|l| l.strip_suffix(" open")).expect("no anemo has started").to_owned()
    }

    fn marked(&self) -> bool {
        self.0.join("lease/owned").exists()
    }

    /// `smc.state`: `Ftst`, then the mode of each fan.
    fn state(&self) -> (u8, u8, u8) {
        let ([ftst, first, second], _) = self.fans();
        (ftst, first, second)
    }

    /// The same, and the speed each fan is held at, 0 for one that is not.
    fn fans(&self) -> ([u8; 3], [u16; 2]) {
        let state = self.read("smc.state");
        let words: Vec<u16> = state.lines().next().unwrap_or_default().split(' ').flat_map(str::parse).collect();
        match words[..] {
            [ftst, first, a, second, b] => ([ftst, first, second].map(|w| w as u8), [a, b]),
            _ => panic!("smc.state says {state:?}"),
        }
    }

    /// Starts a daemon for this Mac, and waits until windows can reach it.
    #[track_caller]
    fn daemon(&self) -> Daemon {
        let mut command = Command::new(ANEMO);
        // Its input closes with this process, however that ends, and it goes too.
        command.args(["daemon", "run"]).env("ANEMO_DEMO_DIR", &self.0).env("ANEMO_DEMO_TIED", "1");
        let daemon = Daemon(command.stdin(Stdio::piped()).stderr(Stdio::null()).spawn().unwrap());
        let socket = self.0.join("lease/anemo.sock");
        wait_for("daemon", || UnixStream::connect(&socket).is_ok(), String::new);
        daemon
    }

    /// Fan 0 is held at this speed, and the other goes along.
    #[track_caller]
    fn holds_first_at(&self, rpm: u16) {
        let holds = || matches!(self.fans(), ([1, 1, 1], [first, _]) if first == rpm);
        wait_for(&format!("fan 0 at {rpm} rpm"), holds, || self.read("smc.log"));
    }

    /// The process `pid` handed back all that was held before it took a fan.
    #[track_caller]
    fn assert_back_before_taken(&self, pid: &str) {
        let log = self.log_of(pid);
        let taken = log.iter().position(|l| l.ends_with("Md 1 ok")).unwrap();
        for back in ["F0Md 0 ok", "F1Md 0 ok", "Ftst 0 ok"] {
            let at = log.iter().position(|l| l == back);
            assert!(at.is_some_and(|at| at < taken), "{back} does not come before a fan is taken:\n{log:#?}");
        }
    }

    /// The fans are the system's, as far as the SMC and anemo's own files tell.
    #[track_caller]
    fn assert_handed_back(&self) {
        let (ftst, first, second) = self.state();
        let log = self.log();
        assert!(ftst == 0 && [first, second].iter().all(|m| [0, 3].contains(m)), "{ftst} {first} {second}\n{log:#?}");
        for key in ["F0Md ", "F1Md ", "Ftst "] {
            let last = log.iter().rfind(|l| l.starts_with(key));
            assert_eq!(last, Some(&format!("{key}0 ok")), "{log:#?}");
        }
        assert!(!self.marked(), "the marker is still there");
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[track_caller]
fn wait_for(what: &str, mut done: impl FnMut() -> bool, say: impl Fn() -> String) {
    for _ in 0..LOOKS {
        if done() {
            return;
        }
        thread::sleep(BETWEEN);
    }
    panic!("no {what} in {LOOKS} looks\n{}", say());
}

/// The daemon of a demo Mac, as launchd would run it. It ends with the test.
struct Daemon(process::Child);

impl Daemon {
    fn pid(&self) -> String {
        self.0.id().to_string()
    }

    fn kill(mut self) {
        self.0.kill().unwrap();
        self.0.wait().unwrap();
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        // Nothing once it was waited for.
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// anemo in a pseudo-terminal it is the session of. But for a `window` it holds the fans itself.
struct Demo {
    child: Box<dyn Child + Send + Sync>,
    master: Option<Box<dyn MasterPty + Send>>,
    keys: Option<Box<dyn Write + Send>>,
    screen: Arc<Mutex<vt100::Parser>>,
    bytes: Arc<Mutex<Vec<u8>>>,
    closing: Arc<AtomicBool>,
    reader: Option<JoinHandle<()>>,
}

impl Demo {
    /// Under a shell, which says how anemo ended and how it left the terminal.
    fn start(folder: &Folder, args: &[&str]) -> Demo {
        Demo::sized(folder, args, (40, 140))
    }

    fn sized(folder: &Folder, args: &[&str], size: (u16, u16)) -> Demo {
        let mut command = CommandBuilder::new("/bin/sh");
        command.args(["-c", r#""$0" "$@"; echo "exit=$?"; stty -a"#, ANEMO]);
        Demo::spawn(folder, command, args, size)
    }

    /// With nothing between it and the terminal.
    fn alone(folder: &Folder) -> Demo {
        Demo::spawn(folder, CommandBuilder::new(ANEMO), &[], (40, 140))
    }

    fn spawn(folder: &Folder, mut command: CommandBuilder, args: &[&str], size: (u16, u16)) -> Demo {
        command.args(args);
        command.env("ANEMO_DEMO_DIR", &folder.0);
        command.env("ANEMO_DEMO_SUDO", "1");
        Demo::open(command, size)
    }

    /// A remote control for the daemon of that Mac.
    fn window(folder: &Folder, args: &[&str]) -> Demo {
        let mut command = CommandBuilder::new(ANEMO);
        command.args(args);
        command.env("ANEMO_DEMO_DIR", &folder.0);
        Demo::open(command, (40, 140))
    }

    fn open(mut command: CommandBuilder, (rows, cols): (u16, u16)) -> Demo {
        command.env("TERM", "xterm-256color");
        command.env_remove("NO_COLOR");
        let size = PtySize { rows, cols, pixel_width: 0, pixel_height: 0 };
        let pty = native_pty_system().openpty(size).unwrap();
        let child = pty.slave.spawn_command(command).unwrap();
        drop(pty.slave);
        let screen = Arc::new(Mutex::new(vt100::Parser::new(rows, cols, 0)));
        let bytes = Arc::new(Mutex::new(Vec::new()));
        let closing = Arc::new(AtomicBool::new(false));
        let mut output = pty.master.try_clone_reader().unwrap();
        let reader = {
            let (screen, bytes, closing) = (screen.clone(), bytes.clone(), closing.clone());
            thread::spawn(move || {
                let mut buffer = [0; 4096];
                while !closing.load(Ordering::SeqCst) {
                    let Ok(n @ 1..) = output.read(&mut buffer) else { break };
                    screen.lock().unwrap_or_else(PoisonError::into_inner).process(&buffer[..n]);
                    bytes.lock().unwrap_or_else(PoisonError::into_inner).extend_from_slice(&buffer[..n]);
                }
            })
        };
        let keys = Some(pty.master.take_writer().unwrap());
        Demo { child, master: Some(pty.master), keys, screen, bytes, closing, reader: Some(reader) }
    }

    fn screen(&self) -> String {
        self.screen.lock().unwrap_or_else(PoisonError::into_inner).screen().contents()
    }

    #[track_caller]
    fn shows(&self, text: &str) {
        wait_for(text, || self.screen().contains(text), || self.screen());
    }

    fn press(&mut self, keys: &str) {
        let out = self.keys.as_mut().unwrap();
        out.write_all(keys.as_bytes()).and_then(|()| out.flush()).unwrap();
    }

    /// Has fan 0 held at its maximum by the daemon.
    #[track_caller]
    fn sets_maximum(&mut self, folder: &Folder) {
        // The keys of a window that has reached the daemon.
        self.shows("x max");
        self.press("x");
        folder.holds_first_at(MAX);
        self.shows(AT_MAX);
    }

    fn pid(&self) -> String {
        self.child.process_id().unwrap().to_string()
    }

    /// Leaves by `q`, and waits for the end.
    #[track_caller]
    fn quits(&mut self) {
        self.press("q");
        let mut status = None;
        wait_for(
            "end of the window",
            || {
                status = self.child.try_wait().unwrap();
                status.is_some()
            },
            String::new,
        );
        assert!(status.is_some_and(|status| status.success()), "{}", self.screen());
    }

    /// Follows the curve of a fan, and with it anemo holds both.
    #[track_caller]
    fn take_the_fans(&mut self, folder: &Folder) {
        self.shows("Overview");
        self.press("3");
        self.shows("Balanced");
        self.press("\r");
        self.holds_both(folder);
    }

    #[track_caller]
    fn holds_both(&self, folder: &Folder) {
        let taken = |key: &str| folder.log().iter().any(|l| l == &format!("{key} 1 ok"));
        wait_for("fans taken", || taken("F0Md") && taken("F1Md"), || format!("{:#?}", folder.log()));
    }

    /// Waits for anemo to have ended under its shell with status 0, having put the terminal right.
    #[track_caller]
    fn ended_well(&mut self) {
        self.shows("exit=");
        wait_for("end of the shell", || matches!(self.child.try_wait(), Ok(Some(_))), String::new);
        let screen = self.screen();
        assert!(screen.contains("exit=0"), "{screen}");
        assert!(screen.contains(" icanon") && !screen.contains("-icanon"), "raw mode stays on:\n{screen}");
        let bytes = String::from_utf8_lossy(&self.bytes.lock().unwrap_or_else(PoisonError::into_inner)).into_owned();
        let after = &bytes[bytes.rfind("\x1b[?1049h").expect("no full screen was opened")..];
        for (what, code) in [("full screen", "\x1b[?1049l"), ("mouse", "\x1b[?1000l"), ("cursor", "\x1b[?25h")] {
            assert!(after.contains(code), "the {what} is not given back");
        }
    }

    /// Closes the terminal, as a closed window does, and gives how anemo ended.
    fn close(mut self) -> ExitStatus {
        self.closing.store(true, Ordering::SeqCst);
        // The reader goes first: its end of the terminal would keep it open. anemo draws every
        // second at least, which ends its read.
        self.reader.take().unwrap().join().unwrap();
        self.keys = None;
        self.master = None;
        let mut status = None;
        wait_for(
            "end of anemo",
            || {
                status = self.child.try_wait().unwrap();
                status.is_some()
            },
            String::new,
        );
        status.unwrap()
    }
}

impl Drop for Demo {
    fn drop(&mut self) {
        // Only ever this test's own child.
        if matches!(self.child.try_wait(), Ok(None)) {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

fn send(signal: &str, pid: &str) {
    assert!(Command::new("/bin/kill").args([signal, pid]).status().unwrap().success());
}

/// Holds both fans, leaves by `leave`, and looks that all is as it was.
#[track_caller]
fn leaves(name: &str, leave: impl FnOnce(&mut Demo, &Folder)) {
    let folder = Folder::new(name);
    let mut demo = Demo::start(&folder, &[]);
    demo.take_the_fans(&folder);
    assert!(folder.marked(), "a fan is held with no marker");
    leave(&mut demo, &folder);
    demo.ended_well();
    folder.assert_handed_back();
}

#[test]
fn q_hands_the_fans_back() {
    leaves("q", |demo, _| demo.press("q"));
}

#[test]
fn ctrl_c_hands_the_fans_back() {
    leaves("ctrl-c", |demo, _| demo.press("\x03"));
}

#[test]
fn sigterm_hands_the_fans_back() {
    leaves("term", |_, folder| send("-TERM", &folder.pid()));
}

#[test]
fn sighup_hands_the_fans_back() {
    leaves("hup", |_, folder| send("-HUP", &folder.pid()));
}

#[test]
fn sigint_hands_the_fans_back() {
    leaves("int", |_, folder| send("-INT", &folder.pid()));
}

#[test]
fn sigquit_hands_the_fans_back() {
    leaves("quit", |_, folder| send("-QUIT", &folder.pid()));
}

#[test]
fn a_closed_terminal_hands_the_fans_back() {
    let folder = Folder::new("closed");
    let mut demo = Demo::alone(&folder);
    demo.take_the_fans(&folder);
    demo.press("1");
    demo.shows("Fan 0");
    let status = demo.close();
    // The hangup, or a screen that could not be drawn before it came: 0 or 1, and no signal or
    // panic.
    assert!(format!("{status:?}").contains("signal: None") && status.exit_code() <= 1, "{status:?}");
    folder.assert_handed_back();
}

#[test]
fn the_next_anemo_hands_back_what_a_killed_one_held() {
    let folder = Folder::new("killed");
    let mut first = Demo::start(&folder, &[]);
    first.take_the_fans(&folder);
    // What this test is about is there to be undone.
    wait_for("both fans in mode 1", || folder.state() == (1, 1, 1), || folder.read("smc.state"));
    assert!(folder.marked(), "a fan is held with no marker");
    send("-KILL", &folder.pid());
    first.shows("exit=137");
    assert_eq!(folder.state(), (1, 1, 1));
    assert!(folder.marked(), "the marker went with the anemo that was killed");
    let killed = folder.pid();

    let mut second = Demo::start(&folder, &[]);
    wait_for("a second anemo", || folder.pid() != killed, || folder.read("smc.log"));
    // It follows the saved curve again, so what counts is that the fans went back first.
    second.holds_both(&folder);
    folder.assert_back_before_taken(&folder.pid());
    second.press("q");
    second.ended_well();
    folder.assert_handed_back();
}

#[test]
fn view_writes_nothing_and_demo_shows_on_every_page_of_a_small_terminal() {
    let folder = Folder::new("view");
    let mut demo = Demo::sized(&folder, &["--view"], (24, 80));
    for (keys, title) in [("1", "Fans"), ("2", "Sensors · 243"), ("3", "Balanced"), ("?", "quit")] {
        demo.press(keys);
        demo.shows(title);
        let screen = demo.screen();
        let first = screen.lines().next().unwrap_or_default();
        assert!(first.starts_with(" DEMO "), "{screen}");
    }
    demo.press("qq");
    demo.shows("exit=0");
    assert_eq!(folder.log(), Vec::<String>::new());
    assert!(!folder.marked());
}

#[test]
fn demo_shows_in_a_wide_and_low_pane() {
    let folder = Folder::new("low");
    let mut demo = Demo::sized(&folder, &["--view"], (6, 200));
    demo.shows("Fan 1");
    demo.shows("DEMO");
    demo.press("q");
    // Six rows: what the shell says after it scrolls the status away.
    wait_for("exit=0", || String::from_utf8_lossy(&demo.bytes.lock().unwrap()).contains("exit=0"), || demo.screen());
}

#[test]
fn what_one_window_changes_the_other_shows_and_it_stays_with_none_open() {
    let folder = Folder::new("two");
    let daemon = folder.daemon();
    let (mut one, mut other) = (Demo::window(&folder, &[]), Demo::window(&folder, &[]));
    other.shows("x max");
    one.sets_maximum(&folder);
    other.shows(AT_MAX);
    other.press(PAGE_DOWN);
    folder.holds_first_at(LESS);
    one.shows(AT_LESS);

    one.quits();
    other.quits();
    // Whoever comes later finds it so, and the fan turning at that speed.
    let mut later = Demo::window(&folder, &[]);
    later.shows(AT_LESS);
    later.shows("4,849 rpm");
    folder.holds_first_at(LESS);
    assert!(folder.marked(), "a fan is held with no marker");
    let log = folder.log_of(&daemon.pid());
    assert!(!log.iter().any(|l| l.ends_with("Md 0 ok") || l == "Ftst 0 ok"), "a fan was let go of:\n{log:#?}");
    for window in [&one, &other, &later] {
        assert_eq!(folder.log_of(&window.pid()), Vec::<String>::new(), "a window wrote to the SMC");
    }

    // The Mac has them again once a window says so.
    later.press("A");
    wait_for("fans handed back", || !folder.marked(), || folder.read("smc.log"));
    assert_eq!(folder.state().0, 0);
    assert_eq!(folder.fans().1, [0, 0]);
}

#[test]
fn a_window_that_is_killed_leaves_the_fans_as_set() {
    let folder = Folder::new("window");
    let daemon = folder.daemon();
    let (mut killed, mut other) = (Demo::window(&folder, &[]), Demo::window(&folder, &[]));
    killed.sets_maximum(&folder);
    send("-KILL", &killed.pid());
    wait_for("end of the window", || matches!(killed.child.try_wait(), Ok(Some(_))), String::new);
    // The daemon goes on, and does what another window asks.
    other.shows(AT_MAX);
    folder.holds_first_at(MAX);
    other.press(PAGE_DOWN);
    folder.holds_first_at(LESS);
    let log = folder.log_of(&daemon.pid());
    assert!(!log.iter().any(|l| l.ends_with("Md 0 ok") || l == "Ftst 0 ok"), "a fan was let go of:\n{log:#?}");
}

#[test]
fn the_next_daemon_hands_back_what_a_killed_one_held_and_holds_it_again() {
    let folder = Folder::new("daemon");
    let daemon = folder.daemon();
    let mut window = Demo::window(&folder, &[]);
    window.sets_maximum(&folder);
    let killed = daemon.pid();
    daemon.kill();
    // Nobody has the fans, and they are as they were.
    assert_eq!(folder.state(), (1, 1, 1));
    assert!(folder.marked(), "the marker went with the daemon that was killed");

    let next = folder.daemon();
    assert_ne!(next.pid(), killed);
    let taken = || folder.log_of(&next.pid()).iter().any(|l| l == "F0Md 1 ok");
    wait_for("fan taken again", taken, || folder.read("smc.log"));
    folder.assert_back_before_taken(&next.pid());
    folder.holds_first_at(MAX);
    // The window has found it by itself: its keys count again.
    let set = || {
        window.press(PAGE_DOWN);
        folder.fans().1[0] < MAX
    };
    wait_for("window that controls the fans again", set, || folder.read("smc.log"));
}

#[test]
fn a_view_changes_nothing_the_daemon_does() {
    let folder = Folder::new("looks");
    let _daemon = folder.daemon();
    let mut window = Demo::window(&folder, &[]);
    window.sets_maximum(&folder);
    let settings = || folder.read("Support/anemo/settings.toml");
    let before = settings();
    assert!(before.contains("5349"), "{before}");

    let mut view = Demo::window(&folder, &["--view"]);
    view.shows(AT_MAX);
    // Every key that sets a fan, on both pages that have some.
    view.press(&format!("{PAGE_DOWN}-+ a"));
    view.press("j xA3");
    view.shows("Balanced");
    view.press("\ra1");
    view.shows("Fan 1");
    view.quits();
    assert_eq!(settings(), before);
    // What the window asks after all that is the first change the daemon hears of.
    window.press(PAGE_DOWN);
    folder.holds_first_at(LESS);
    window.shows(AT_LESS);
    assert_eq!(folder.log_of(&view.pid()), Vec::<String>::new());
}

#[test]
fn a_mac_of_its_own_goes_with_the_window_however_that_ends() {
    let folder = Folder::new("own");
    let mut command = CommandBuilder::new(ANEMO);
    command.env("TMPDIR", &folder.0);
    command.env_remove("ANEMO_DEMO_DIR");
    let mut window = Demo::open(command, (40, 140));
    window.shows("x max");
    let its = fs::read_dir(&folder.0).unwrap().next().unwrap().unwrap().path();
    assert!(its.join("lease/anemo.sock").exists(), "{}", its.display());
    send("-KILL", &window.pid());
    wait_for("end of the window", || matches!(window.child.try_wait(), Ok(Some(_))), String::new);
    wait_for("end of its Mac", || !its.exists(), String::new);
}

#[test]
fn a_daemon_goes_with_who_started_it_and_leaves_a_folder_it_was_given() {
    let folder = Folder::new("given");
    fs::write(folder.0.join("mine"), "").unwrap();
    let mut daemon = folder.daemon();
    drop(daemon.0.stdin.take());
    let mut status = None;
    let ended = || {
        status = daemon.0.try_wait().unwrap();
        status.is_some()
    };
    wait_for("end of the daemon", ended, String::new);
    assert!(status.is_some_and(|status| status.success()), "{status:?}");
    assert!(folder.0.join("mine").exists(), "the folder was taken away");
}

#[test]
fn what_would_need_root_is_not_done() {
    let folder = Folder::new("root");
    for args in [&["daemon", "install"][..], &["daemon", "uninstall"], &["daemon", "apply"], &["--restore"]] {
        let mut command = Command::new(ANEMO);
        let out = command.args(args).env("ANEMO_DEMO_DIR", &folder.0).stdin(Stdio::null()).output().unwrap();
        let said = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(2), "{args:?}: {said}");
        assert!(said.contains("the demo only opens the screen"), "{args:?}: {said}");
    }
    assert_eq!(folder.read("smc.log"), "");
}

#[test]
fn a_window_without_a_daemon_never_comes_to_sudo() {
    let folder = Folder::new("none");
    // Its input is a terminal, in which the real one offers the install.
    let mut window = Demo::window(&folder, &[]);
    // It says how to come by a daemon once it takes it that there is none.
    window.shows("daemon install");
    // An offer would take the next key for its answer, and the page would stay.
    window.press("x2");
    window.shows("Sensors · 243");
    window.press("1xy2");
    window.shows("Sensors · 243");
    let bytes = String::from_utf8_lossy(&window.bytes.lock().unwrap_or_else(PoisonError::into_inner)).into_owned();
    assert!(!bytes.contains("\x1b[?1049l"), "it left the screen, as for sudo");
    assert_eq!(folder.log_of(&window.pid()), Vec::<String>::new());
}
