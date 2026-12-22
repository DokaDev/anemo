//! The demo build of anemo in a terminal of its own, as a user runs it: every plain way of leaving
//! hands the simulated fans back and puts the terminal right. Run with
//! `cargo test -p anemo-tui --features demo --test terminal`. The unlock takes as long as on the
//! machine it copies, so each of these takes some seconds; nothing here sleeps for a fixed time.

use std::fs;
use std::io::{Read, Write};
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use portable_pty::{Child, CommandBuilder, ExitStatus, MasterPty, PtySize, native_pty_system};

const ANEMO: &str = env!("CARGO_BIN_EXE_anemo");
/// How long anything may take: far longer than an unlock and the controller's own limits, however slow
/// the machine.
const WAIT: Duration = Duration::from_secs(90);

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

    /// The log of the anemo started last: what follows its `pid` line.
    fn log(&self) -> Vec<String> {
        let log = self.read("smc.log");
        let lines: Vec<&str> = log.lines().collect();
        let from = lines.iter().rposition(|l| l.starts_with("pid ")).map_or(0, |at| at + 1);
        lines[from..].iter().map(|l| (*l).to_owned()).collect()
    }

    fn pid(&self) -> String {
        let log = self.read("smc.log");
        log.lines().rev().find_map(|l| l.strip_prefix("pid ")).expect("no anemo has started").to_owned()
    }

    fn marked(&self) -> bool {
        self.0.join("lease/owned").exists()
    }

    /// `smc.state`: `Ftst`, then the mode of each fan.
    fn state(&self) -> (u8, u8, u8) {
        let state = self.read("smc.state");
        let words: Vec<u8> = state.split_whitespace().map(|w| w.parse().unwrap_or(0)).collect();
        match words[..] {
            [ftst, first, _, second, _] => (ftst, first, second),
            _ => panic!("smc.state says {state:?}"),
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
    let until = Instant::now() + WAIT;
    while !done() {
        assert!(Instant::now() < until, "no {what} within {WAIT:?}\n{}", say());
        thread::sleep(Duration::from_millis(50));
    }
}

/// anemo in a pseudo-terminal it is the session of.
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

    fn spawn(folder: &Folder, mut command: CommandBuilder, args: &[&str], (rows, cols): (u16, u16)) -> Demo {
        command.args(args);
        command.env("ANEMO_DEMO_DIR", &folder.0);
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
    let log = folder.log();
    let taken = log.iter().position(|l| l.ends_with("Md 1 ok")).unwrap();
    for back in ["F0Md 0 ok", "F1Md 0 ok", "Ftst 0 ok"] {
        let at = log.iter().position(|l| l == back);
        assert!(at.is_some_and(|at| at < taken), "{back} does not come before a fan is taken:\n{log:#?}");
    }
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
