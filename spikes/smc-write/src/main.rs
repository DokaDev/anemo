//! anemo spike: can a plain root process take one fan of this Mac into manual mode, hold a fixed
//! speed, and give it back?
//!
//! Sequence (the one exelban/Stats and agoodkind/macos-smc-fan use on M1–M4, both MIT):
//!   1. write F{n}Md=1; if the SMC rejects it,
//!   2. write Ftst=1 and retry F{n}Md=1 every 100 ms,
//!   3. write F{n}Tg (f32, little-endian),
//!   4. hold and watch, then hand the fan back: F{n}Md=0, then Ftst=0.
//!
//! It writes only Ftst, F{n}Md and F{n}Tg. The fan is handed back on a normal end, on
//! SIGHUP/SIGINT/SIGQUIT/SIGTERM/SIGTSTP and on a panic; the hand-back writes come before any
//! output, and output never panics, so a closed terminal or pipe cannot stop them. `--restore`
//! hands every fan back, for recovery. Nothing helps after SIGKILL: run `--restore` then.

use std::ffi::{CString, c_char, c_void};
use std::fmt;
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::sleep;
use std::time::{Duration, Instant};

/// Prints a line, ignoring a closed or broken stdout: output must never stop a hand-back.
macro_rules! say {
    ($($arg:tt)*) => {{
        use std::io::Write as _;
        let _ = writeln!(std::io::stdout().lock(), $($arg)*);
    }};
}

// ---- AppleSMC user client ---------------------------------------------------------------

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct Vers {
    major: u8,
    minor: u8,
    build: u8,
    reserved: u8,
    release: u16,
}

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct PLimit {
    version: u16,
    length: u16,
    cpu: u32,
    gpu: u32,
    mem: u32,
}

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct KeyInfo {
    data_size: u32,
    data_type: u32,
    data_attributes: u8,
}

/// The 80-byte struct of AppleSMC's struct method (selector 2).
#[repr(C)]
#[derive(Default, Clone, Copy)]
struct KeyData {
    key: u32,
    vers: Vers,
    p_limit: PLimit,
    key_info: KeyInfo,
    result: u8,
    status: u8,
    data8: u8,
    data32: u32,
    bytes: [u8; 32],
}

const _: () = assert!(std::mem::size_of::<KeyData>() == 80);

#[link(name = "IOKit", kind = "framework")]
unsafe extern "C" {
    fn IOServiceMatching(name: *const c_char) -> *mut c_void;
    fn IOServiceGetMatchingService(main_port: u32, matching: *mut c_void) -> u32;
    fn IOServiceOpen(service: u32, owning_task: u32, typ: u32, connect: *mut u32) -> i32;
    fn IOServiceClose(connect: u32) -> i32;
    fn IOObjectRelease(obj: u32) -> i32;
    fn IOConnectCallStructMethod(
        conn: u32,
        selector: u32,
        input: *const c_void,
        input_cnt: usize,
        output: *mut c_void,
        output_cnt: *mut usize,
    ) -> i32;
}

unsafe extern "C" {
    static mach_task_self_: u32;
    fn geteuid() -> u32;
    fn signal(sig: i32, handler: extern "C" fn(i32)) -> usize;
}

const SELECTOR: u32 = 2;
const CMD_READ: u8 = 5;
const CMD_WRITE: u8 = 6;
const CMD_KEY_INFO: u8 = 9;
const KERN_NOT_PRIVILEGED: u32 = 0xe000_02c1;

#[derive(Debug, Clone, Copy)]
enum SmcError {
    /// IOKit refused the call itself (privileges, entitlements, a bad connection).
    Kern(i32),
    /// The SMC answered with a non-zero result byte.
    Smc(u8),
    Size { want: u32, got: usize },
    Type { key: u32, got: u32 },
    /// Writes were accepted but the key still reads this value.
    Stuck { key: u32, value: u8 },
}

impl fmt::Display for SmcError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match *self {
            SmcError::Kern(kr) if kr as u32 == KERN_NOT_PRIVILEGED => {
                write!(f, "kern {:#x} (not privileged)", kr as u32)
            }
            SmcError::Kern(kr) => write!(f, "kern {:#x}", kr as u32),
            SmcError::Smc(0x84) => write!(f, "smc 0x84 (key not found)"),
            SmcError::Smc(r) => write!(f, "smc {r:#04x}"),
            SmcError::Size { want, got } => write!(f, "size {got}, key wants {want}"),
            SmcError::Type { key, got } => write!(f, "{} has type '{}'", name(key), name(got)),
            SmcError::Stuck { key, value } => write!(f, "{} still reads {value}", name(key)),
        }
    }
}

fn fourcc(s: &str) -> u32 {
    let b = s.as_bytes();
    assert_eq!(b.len(), 4, "SMC keys are four bytes: {s:?}");
    u32::from_be_bytes([b[0], b[1], b[2], b[3]])
}

fn name(v: u32) -> String {
    String::from_utf8_lossy(&v.to_be_bytes()).into_owned()
}

struct Smc(u32);

impl Smc {
    fn open() -> Result<Smc, String> {
        let svc_name = CString::new("AppleSMC").expect("static name");
        // SAFETY: plain IOKit calls; the matching dictionary is consumed by the lookup.
        unsafe {
            let svc = IOServiceGetMatchingService(0, IOServiceMatching(svc_name.as_ptr()));
            if svc == 0 {
                return Err("AppleSMC service not found".into());
            }
            let mut conn = 0u32;
            let kr = IOServiceOpen(svc, mach_task_self_, 0, &mut conn);
            IOObjectRelease(svc);
            if kr != 0 {
                return Err(format!("IOServiceOpen: kern {:#x}", kr as u32));
            }
            Ok(Smc(conn))
        }
    }

    fn call(&self, input: &KeyData) -> Result<KeyData, SmcError> {
        let mut out = KeyData::default();
        let mut out_size = std::mem::size_of::<KeyData>();
        // SAFETY: both buffers are 80-byte KeyData values that live across the call.
        let kr = unsafe {
            IOConnectCallStructMethod(
                self.0,
                SELECTOR,
                (input as *const KeyData).cast(),
                std::mem::size_of::<KeyData>(),
                (&mut out as *mut KeyData).cast(),
                &mut out_size,
            )
        };
        if kr != 0 {
            return Err(SmcError::Kern(kr));
        }
        if out.result != 0 {
            return Err(SmcError::Smc(out.result));
        }
        Ok(out)
    }

    fn info(&self, key: u32) -> Result<KeyInfo, SmcError> {
        let input = KeyData { key, data8: CMD_KEY_INFO, ..Default::default() };
        Ok(self.call(&input)?.key_info)
    }

    fn read(&self, key: u32, want_type: &str) -> Result<Vec<u8>, SmcError> {
        let info = self.info(key)?;
        if info.data_type != fourcc(want_type) {
            return Err(SmcError::Type { key, got: info.data_type });
        }
        let mut input = KeyData { key, data8: CMD_READ, ..Default::default() };
        input.key_info.data_size = info.data_size;
        let out = self.call(&input)?;
        let n = (info.data_size as usize).min(out.bytes.len());
        if n == 0 {
            return Err(SmcError::Size { want: 0, got: 0 });
        }
        Ok(out.bytes[..n].to_vec())
    }

    fn write(&self, key: &str, want_type: &str, data: &[u8]) -> Result<(), SmcError> {
        let key = fourcc(key);
        let info = self.info(key)?;
        if info.data_type != fourcc(want_type) {
            return Err(SmcError::Type { key, got: info.data_type });
        }
        if info.data_size as usize != data.len() {
            return Err(SmcError::Size { want: info.data_size, got: data.len() });
        }
        let mut input = KeyData { key, data8: CMD_WRITE, ..Default::default() };
        input.key_info.data_size = info.data_size;
        input.bytes[..data.len()].copy_from_slice(data);
        self.call(&input).map(|_| ())
    }

    fn u8(&self, key: &str) -> Result<u8, SmcError> {
        Ok(self.read(fourcc(key), "ui8 ")?[0])
    }

    fn f32(&self, key: &str) -> Result<f32, SmcError> {
        let b = self.read(fourcc(key), "flt ")?;
        if b.len() != 4 {
            return Err(SmcError::Size { want: 4, got: b.len() });
        }
        Ok(f32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    fn set_u8(&self, key: &str, v: u8) -> Result<(), SmcError> {
        self.write(key, "ui8 ", &[v])
    }

    fn set_f32(&self, key: &str, v: f32) -> Result<(), SmcError> {
        self.write(key, "flt ", &v.to_le_bytes())
    }
}

impl Drop for Smc {
    fn drop(&mut self) {
        // SAFETY: closing the connection this value opened.
        unsafe {
            IOServiceClose(self.0);
        }
    }
}

/// A forward write, tried a few times on an SMC result byte (another client writing at the same
/// moment). An IOKit error comes back at once: the write path itself is refused.
fn forward(mut write: impl FnMut() -> Result<(), SmcError>) -> Result<(), SmcError> {
    let mut last = Ok(());
    for attempt in 0..5 {
        if attempt > 0 {
            sleep(Duration::from_millis(50));
        }
        match write() {
            Ok(()) => return Ok(()),
            Err(e @ SmcError::Kern(_)) => return Err(e),
            Err(e) => last = Err(e),
        }
    }
    last
}

/// Hands a ui8 key back: writes 0 until it reads one of `fine` (read back, not trusted from the
/// write's answer). Does nothing when it already reads a fine value. Retries every error for
/// about 2 s and ignores signals: this is the way out. Prints nothing.
fn hand_back(smc: &Smc, key: &str, fine: &[u8]) -> Result<u8, SmcError> {
    let reads_fine = || smc.u8(key).ok().filter(|v| fine.contains(v));
    if let Some(v) = reads_fine() {
        return Ok(v);
    }
    let mut last_err = None;
    for _ in 0..40 {
        if let Err(e) = smc.set_u8(key, 0) {
            last_err = Some(e);
        }
        sleep(Duration::from_millis(50));
        if let Some(v) = reads_fine() {
            return Ok(v);
        }
    }
    Err(match (last_err, smc.u8(key)) {
        (Some(e), _) => e,
        (None, Ok(value)) => SmcError::Stuck { key: fourcc(key), value },
        (None, Err(e)) => e,
    })
}

// ---- signals ----------------------------------------------------------------------------

static STOP: AtomicBool = AtomicBool::new(false);

extern "C" fn on_signal(_sig: i32) {
    STOP.store(true, Ordering::SeqCst);
}

fn install_signals() {
    // SIGHUP, SIGINT, SIGQUIT, SIGTERM end the run and hand the fan back. SIGTSTP (Ctrl-Z) does
    // the same instead of freezing the process with the fan held.
    for sig in [1, 2, 3, 15, 18] {
        // SAFETY: the handler only stores to an atomic, which is async-signal-safe.
        unsafe {
            signal(sig, on_signal);
        }
    }
}

fn stopped() -> bool {
    STOP.load(Ordering::SeqCst)
}

/// Sleeps in short slices so a signal ends the wait quickly. False when a signal came.
fn nap(d: Duration) -> bool {
    let end = Instant::now() + d;
    while Instant::now() < end {
        if stopped() {
            return false;
        }
        sleep(Duration::from_millis(20).min(end.saturating_duration_since(Instant::now())));
    }
    !stopped()
}

// ---- the spike --------------------------------------------------------------------------

struct Args {
    fan: u8,
    rpm: Option<f32>,
    hold: u64,
    force: bool,
    restore: bool,
}

const USAGE: &str = "usage: sudo smc-write [--fan N] [--rpm RPM] [--hold SECONDS] [--force]
       sudo smc-write --restore

  --fan N        fan to take (default 0)
  --rpm RPM      fixed target, within the fan's min..max and at least 1000 (default: a third of
                 the way from min to max)
  --hold SECS    how long to hold it before handing it back (default 10, at most 120)
  --force        run even when Macs Fan Control is running (or cannot be checked)
  --restore      hand every fan back (F{n}Md 1 -> 0) and set Ftst=0, then exit";

fn parse_args() -> Result<Args, String> {
    let mut args = Args { fan: 0, rpm: None, hold: 10, force: false, restore: false };
    let mut it = std::env::args().skip(1);
    while let Some(a) = it.next() {
        let mut value = |flag: &str| it.next().ok_or_else(|| format!("{flag} needs a value"));
        match a.as_str() {
            "--fan" => args.fan = value("--fan")?.parse().map_err(|_| "bad --fan")?,
            "--rpm" => args.rpm = Some(value("--rpm")?.parse().map_err(|_| "bad --rpm")?),
            "--hold" => args.hold = value("--hold")?.parse().map_err(|_| "bad --hold")?,
            "--force" => args.force = true,
            "--restore" => args.restore = true,
            "-h" | "--help" => return Err(String::new()),
            other => return Err(format!("unknown argument {other}")),
        }
    }
    if args.hold > 120 {
        return Err("--hold is at most 120".into());
    }
    Ok(args)
}

/// Some(true) when a process of exactly this name runs; None when pgrep could not tell.
fn process_running(exact_name: &str) -> Option<bool> {
    let out = std::process::Command::new("/usr/bin/pgrep").args(["-x", exact_name]).output().ok()?;
    match out.status.code() {
        Some(0) => Some(true),
        Some(1) => Some(false),
        _ => None,
    }
}

fn md_key(fan: u8) -> String {
    format!("F{fan}Md")
}

/// One line of the state of every fan.
fn state_line(smc: &Smc, fnum: u8) -> String {
    let show_u8 = |k: &str| smc.u8(k).map_or_else(|e| format!("?({e})"), |v| v.to_string());
    let show_f32 = |k: &str| smc.f32(k).map_or_else(|e| format!("?({e})"), |v| format!("{v:.0}"));
    let mut line = format!("Ftst={}", show_u8("Ftst"));
    for n in 0..fnum {
        line.push_str(&format!(
            "  | F{n} Md={} Tg={} Ac={}",
            show_u8(&format!("F{n}Md")),
            show_f32(&format!("F{n}Tg")),
            show_f32(&format!("F{n}Ac")),
        ));
    }
    line
}

/// Hands the fan back once: explicitly, or on drop (early return, panic). The mode goes to
/// automatic (0; the firmware may then show 3, its own mode), then Ftst to 0. Never to the
/// values read at the start: 3 is a state the firmware reports, not one to write. Both writes
/// happen before anything is printed. Tg is left alone: should the mode stay manual, the fan
/// keeps the spike's speed, which is above its minimum.
struct Restore<'a> {
    smc: &'a Smc,
    fan: u8,
    armed: bool,
    ok: bool,
}

impl Restore<'_> {
    fn run(&mut self) {
        if !self.armed {
            return;
        }
        let md = md_key(self.fan);
        let md_res = hand_back(self.smc, &md, &[0, 3]);
        let ftst_res = hand_back(self.smc, "Ftst", &[0]);
        self.armed = false;
        self.ok = md_res.is_ok() && ftst_res.is_ok();
        say!("hand back: {md} -> {}, Ftst -> {}", outcome(md_res), outcome(ftst_res));
        if !self.ok {
            say!("!! hand back did not finish: run `sudo smc-write --restore`, or reboot");
        }
    }
}

impl Drop for Restore<'_> {
    fn drop(&mut self) {
        self.run();
    }
}

fn outcome(r: Result<u8, SmcError>) -> String {
    match r {
        Ok(v) => format!("reads {v}"),
        Err(e) => format!("FAILED ({e})"),
    }
}

fn restore_all(smc: &Smc, fnum: u8) -> Result<(), String> {
    say!("before:  {}", state_line(smc, fnum));
    // Modes first, then Ftst: Ftst=0 is what lets the system take the fans back.
    let mut results: Vec<(String, Result<u8, SmcError>)> = (0..fnum)
        .map(|n| {
            let k = md_key(n);
            let r = hand_back(smc, &k, &[0, 3]);
            (k, r)
        })
        .collect();
    results.push(("Ftst".into(), hand_back(smc, "Ftst", &[0])));
    let mut failed = false;
    for (k, r) in results {
        failed |= r.is_err();
        say!("{k} -> {}", outcome(r));
    }
    for _ in 0..5 {
        if !nap(Duration::from_secs(1)) {
            break;
        }
        say!("after:   {}", state_line(smc, fnum));
    }
    if failed { Err("some keys did not come back".into()) } else { Ok(()) }
}

fn ctx(what: &'static str) -> impl Fn(SmcError) -> String {
    move |err| format!("{what}: {err}")
}

fn spike(smc: &Smc, fnum: u8, args: &Args) -> Result<(), String> {
    let fan = args.fan;
    if fan >= fnum {
        return Err(format!("this Mac has {fnum} fans; --fan {fan} does not exist"));
    }
    let md = md_key(fan);
    let tg = format!("F{fan}Tg");
    let mn = smc.f32(&format!("F{fan}Mn")).map_err(ctx("read Mn"))?;
    let mx = smc.f32(&format!("F{fan}Mx")).map_err(ctx("read Mx"))?;
    if !(mn >= 500.0 && mx > mn && mx <= 10_000.0) {
        return Err(format!("fan {fan} reports an implausible range {mn}..{mx}; not touching it"));
    }
    let floor = mn.max(1000.0);
    let rpm = args.rpm.unwrap_or(mn + (mx - mn) / 3.0).round();
    if !(rpm >= floor && rpm <= mx) {
        return Err(format!("--rpm {rpm} is outside {floor:.0}..{mx:.0} for fan {fan}"));
    }
    // Start only from a fan the system owns: Ftst=0 and mode automatic (0) or system (3).
    let ftst0 = smc.u8("Ftst").map_err(ctx("read Ftst"))?;
    let md0 = smc.u8(&md).map_err(ctx("read mode"))?;
    say!("fan {fan}: range {mn:.0}..{mx:.0} rpm, target {rpm:.0}, hold {}s", args.hold);
    say!("before:  {}", state_line(smc, fnum));
    if ftst0 != 0 || !(md0 == 0 || md0 == 3) {
        return Err(format!(
            "another controller holds the fans (Ftst={ftst0}, {md}={md0}): quit it, or run --restore"
        ));
    }
    if stopped() {
        return Err("stopped before any write".into());
    }

    let mut restore = Restore { smc, fan, armed: true, ok: false };
    let t0 = Instant::now();
    let ms = |t: Instant| t.elapsed().as_millis();

    // 1. Manual mode directly.
    match smc.set_u8(&md, 1) {
        Ok(()) => say!("[{:>5} ms] {md}=1 accepted directly (no unlock)", ms(t0)),
        Err(err @ SmcError::Kern(_)) => {
            return Err(format!("{md}=1 refused by IOKit, so writes are blocked here: {err}"));
        }
        Err(err) => {
            say!("[{:>5} ms] {md}=1 rejected: {err}", ms(t0));
            // 2. Unlock, then retry the mode.
            forward(|| smc.set_u8("Ftst", 1)).map_err(ctx("Ftst=1"))?;
            let t_unlock = Instant::now();
            say!("[{:>5} ms] Ftst=1 ok", ms(t0));
            let mut tries = 0u32;
            let mut seen: Vec<u8> = Vec::new();
            loop {
                if !nap(Duration::from_millis(100)) {
                    return Err("stopped by a signal while waiting for manual mode".into());
                }
                tries += 1;
                match smc.set_u8(&md, 1) {
                    Ok(()) => {
                        say!(
                            "[{:>5} ms] {md}=1 accepted after {tries} tries, {} ms after Ftst=1",
                            ms(t0),
                            ms(t_unlock)
                        );
                        break;
                    }
                    Err(e @ SmcError::Kern(_)) => {
                        return Err(format!("{md}=1 refused by IOKit after the unlock: {e}"));
                    }
                    Err(e) => {
                        if let SmcError::Smc(code) = e
                            && !seen.contains(&code)
                        {
                            seen.push(code);
                            say!("[{:>5} ms] {md}=1 rejected with {e} (still waiting)", ms(t0));
                        }
                        if t_unlock.elapsed() > Duration::from_secs(15) {
                            return Err(format!("{md}=1 still rejected 15 s after Ftst=1: {e}"));
                        }
                    }
                }
            }
        }
    }

    // 3. The target.
    if stopped() {
        return Err("stopped before writing the target".into());
    }
    forward(|| smc.set_f32(&tg, rpm)).map_err(ctx("write target"))?;
    say!("[{:>5} ms] {tg}={rpm:.0} ok", ms(t0));

    // 4. Hold and watch, every second. Someone else (another app, or the firmware taking the
    //    fan back) changing the mode or the target ends the hold.
    for s in 1..=args.hold {
        if !nap(Duration::from_secs(1)) {
            say!("signal: ending the hold early");
            break;
        }
        say!("hold {s:>3}s  {}", state_line(smc, fnum));
        let mode_now = smc.u8(&md);
        let target_now = smc.f32(&tg);
        if !matches!(mode_now, Ok(1)) {
            say!("{md} is no longer 1 ({mode_now:?}): the firmware or another app took the fan");
            break;
        }
        if !matches!(target_now, Ok(t) if (t - rpm).abs() <= 1.0) {
            say!("{tg} is no longer {rpm:.0} ({target_now:?}): someone else wrote it");
            break;
        }
    }

    // 5. Hand it back and watch it settle.
    restore.run();
    for s in 1..=8 {
        if !nap(Duration::from_secs(1)) {
            break;
        }
        say!("after {s}s   {}", state_line(smc, fnum));
    }
    if restore.ok { Ok(()) } else { Err("hand back failed".into()) }
}

fn main() -> ExitCode {
    let args = match parse_args() {
        Ok(a) => a,
        Err(msg) => {
            if !msg.is_empty() {
                eprintln!("{msg}\n");
            }
            eprintln!("{USAGE}");
            return ExitCode::from(2);
        }
    };
    // SAFETY: geteuid has no preconditions.
    if unsafe { geteuid() } != 0 {
        eprintln!("SMC writes need root: run it with sudo.\n\n{USAGE}");
        return ExitCode::from(2);
    }
    if !args.restore && !args.force {
        match process_running("Macs Fan Control") {
            Some(false) => {}
            Some(true) => {
                eprintln!("Macs Fan Control is running and writes the same keys: quit it first.");
                return ExitCode::from(2);
            }
            None => {
                eprintln!("could not check for Macs Fan Control (pgrep failed); --force to go on");
                return ExitCode::from(2);
            }
        }
    }
    if process_running("Stats") == Some(true) {
        say!("note: Stats is running; make sure its fan control is set to automatic.");
    }
    install_signals();
    let smc = match Smc::open() {
        Ok(s) => s,
        Err(e) => {
            say!("{e}");
            return ExitCode::FAILURE;
        }
    };
    let fnum = match smc.u8("FNum") {
        Ok(n) => n,
        Err(e) => {
            say!("read FNum: {e}");
            return ExitCode::FAILURE;
        }
    };
    let outcome = if args.restore { restore_all(&smc, fnum) } else { spike(&smc, fnum, &args) };
    match outcome {
        Ok(()) => {
            say!("done");
            ExitCode::SUCCESS
        }
        Err(msg) => {
            say!("error: {msg}");
            ExitCode::FAILURE
        }
    }
}
