use std::fs;
use std::os::unix::fs::MetadataExt as _;
use std::path::PathBuf;
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use anemo_core::control::{Controller, FanControl, Request};
use anemo_core::sample::Sampler;
use anemo_core::smc::fake::FakeSmc;
use anemo_core::smc::{Key, KeyInfo, SmcError};

use super::*;
use crate::lease::Refused;
use crate::tests::Folder;

/// A lease in a temporary folder of its own, which goes when this is dropped.
struct Place(Folder);

impl Place {
    fn new() -> Place {
        Place(Folder::new())
    }

    fn take<S: SmcIo>(&self, smc: &S) -> Result<Lease, Refused> {
        let owner = fs::metadata(&self.0).unwrap().uid();
        Lease::take(smc, &self.0.join("anemo"), owner, Some("boot".into()), |_| {}).map(|taken| {
            assert!(taken.stuck.is_empty());
            taken.lease
        })
    }

    /// What a device waits with for the lease in this place.
    fn taker(&self) -> Take<Arc<FakeSmc>> {
        let (dir, owner) = (self.0.join("anemo"), fs::metadata(&self.0).unwrap().uid());
        Box::new(move |smc| Lease::take(smc, &dir, owner, Some("boot".into()), |_| {}))
    }

    fn marker(&self) -> PathBuf {
        self.0.join("anemo").join("owned")
    }
}

/// A device thread on a fake SMC, with control, reading every 50 ms.
fn start(
    smc: FakeSmc,
) -> (Arc<FakeSmc>, mpsc::Sender<Command>, tokio::sync::mpsc::Receiver<Message>, thread::JoinHandle<bool>) {
    let smc = Arc::new(smc);
    let mut sampler = Sampler::discover(smc.clone()).unwrap();
    let now = Instant::now();
    let control = Controller::new(&*smc, &sampler.sample(now), now).unwrap();
    let place = Place::new();
    let device = Device::new(sampler, Some(control), Some(place.take(&*smc).unwrap()));
    let (commands, rx) = mpsc::channel();
    let (out, messages) = tokio::sync::mpsc::channel(64);
    let handle = thread::spawn(move || {
        let _place = place;
        device.run(Duration::from_millis(50), rx, out)
    });
    (smc, commands, messages, handle)
}

/// How long anything may take: only what never comes takes so long, however slow the machine.
const NEVER: Duration = Duration::from_secs(60);

/// Waits for the thread to report `want` for fan `index`.
fn wait_for(messages: &mut tokio::sync::mpsc::Receiver<Message>, index: u8, want: FanControl) {
    let deadline = Instant::now() + NEVER;
    while Instant::now() < deadline {
        let status = match messages.blocking_recv() {
            Some(Message::Control(status)) | Some(Message::Sample { control: Some(status), .. }) => status,
            _ => continue,
        };
        if status.fan(index) == Some(want) {
            return;
        }
    }
    panic!("fan {index} never reported {want:?}");
}

#[test]
fn readings_flow_and_requests_are_carried_out() {
    let (smc, commands, mut messages, handle) = start(FakeSmc::m3_pro());
    assert!(matches!(messages.blocking_recv(), Some(Message::Sample { .. })));
    commands.send(Command::Control(Request::Hold { fan: 0, rpm: 2500.0 })).unwrap();
    wait_for(&mut messages, 0, FanControl::Held { target: 2500.0 });
    assert_eq!(smc.u8_of("F0Md"), Some(1));
    commands.send(Command::Quit).unwrap();
    assert!(handle.join().unwrap());
}

#[test]
fn quitting_hands_the_fans_back() {
    let smc = FakeSmc::m3_pro();
    smc.lock_manual(2);
    let (smc, commands, mut messages, handle) = start(smc);
    commands.send(Command::Control(Request::Hold { fan: 1, rpm: 3000.0 })).unwrap();
    wait_for(&mut messages, 1, FanControl::Taking { target: 3000.0 });
    // Taken by the retries.
    wait_for(&mut messages, 1, FanControl::Held { target: 3000.0 });
    commands.send(Command::Quit).unwrap();
    assert!(handle.join().unwrap(), "everything came back");
    assert_eq!((smc.u8_of("F1Md"), smc.u8_of("Ftst")), (Some(3), Some(0)), "back with the firmware");
}

#[test]
fn the_ui_going_away_hands_the_fans_back_too() {
    let (smc, commands, mut messages, handle) = start(FakeSmc::m3_pro());
    commands.send(Command::Control(Request::Hold { fan: 0, rpm: 2000.0 })).unwrap();
    wait_for(&mut messages, 0, FanControl::Held { target: 2000.0 });
    drop(commands);
    assert!(handle.join().unwrap());
    assert_eq!(smc.u8_of("F0Md"), Some(0));
}

#[test]
fn a_full_channel_turns_lost_samples_into_missed_ones() {
    let smc = Arc::new(FakeSmc::m3_pro());
    let sampler = Sampler::discover(smc.clone()).unwrap();
    let device = Device::new(sampler, None, None);
    let (commands, rx) = mpsc::channel();
    let (out, mut messages) = tokio::sync::mpsc::channel(1);
    let handle = thread::spawn(move || device.run(Duration::from_millis(20), rx, out));
    // Let samples pile up behind a channel of one.
    thread::sleep(Duration::from_millis(200));
    // The first sample may count some itself: on a slow machine the thread starts late.
    let Some(Message::Sample { .. }) = messages.blocking_recv() else { panic!("a sample") };
    let Some(Message::Sample { missed, .. }) = messages.blocking_recv() else { panic!("a sample") };
    assert!(missed >= 3, "the samples dropped while the UI was away are counted: {missed}");
    commands.send(Command::Quit).unwrap();
    assert!(handle.join().unwrap());
}

#[test]
fn a_fan_that_will_not_go_back_is_reported_at_the_end() {
    let (smc, commands, mut messages, handle) = start(FakeSmc::m3_pro());
    commands.send(Command::Control(Request::Hold { fan: 0, rpm: 2000.0 })).unwrap();
    wait_for(&mut messages, 0, FanControl::Held { target: 2000.0 });
    smc.refuse("F0Md", 0x86);
    commands.send(Command::Quit).unwrap();
    assert!(!handle.join().unwrap(), "the end says not everything came back");
    assert_eq!(smc.u8_of("F0Md"), Some(1));
}

#[test]
fn a_request_is_followed_by_the_fans_read_again() {
    let (smc, commands, mut messages, handle) = start(FakeSmc::m3_pro());
    commands.send(Command::Control(Request::Hold { fan: 0, rpm: 2000.0 })).unwrap();
    let deadline = Instant::now() + NEVER;
    let fans = loop {
        assert!(Instant::now() < deadline, "no fans message");
        if let Some(Message::Fans(fans)) = messages.blocking_recv() {
            break fans;
        }
    };
    assert_eq!(fans[0].mode, Some(anemo_core::fan::FanMode::Manual));
    assert_eq!(fans[0].target, Some(2000.0));
    drop(smc);
    commands.send(Command::Quit).unwrap();
    assert!(handle.join().unwrap());
}

#[test]
fn while_a_fan_is_held_the_guard_looks_every_second_whatever_the_interval() {
    let smc = Arc::new(FakeSmc::m3_pro());
    let mut sampler = Sampler::discover(smc.clone()).unwrap();
    let now = Instant::now();
    let control = Controller::new(&*smc, &sampler.sample(now), now).unwrap();
    let place = Place::new();
    let device = Device::new(sampler, Some(control), Some(place.take(&*smc).unwrap()));
    let (commands, rx) = mpsc::channel();
    let (out, mut messages) = tokio::sync::mpsc::channel(64);
    let handle = thread::spawn(move || device.run(NEVER * 2, rx, out));
    commands.send(Command::Control(Request::Hold { fan: 0, rpm: 1400.0 })).unwrap();
    wait_for(&mut messages, 0, FanControl::Held { target: 1400.0 });
    smc.set_flt("Tp0b", 101.0);
    // Well before the first sample.
    wait_for(&mut messages, 0, FanControl::Held { target: 5349.0 });
    commands.send(Command::Quit).unwrap();
    assert!(handle.join().unwrap());
}

#[test]
fn sleep_shows_as_the_time_since_the_start_running_ahead() {
    let s = Duration::from_secs;
    let start = Instant::now();
    let mut clocks = Clocks::new(start, &Power { up: s(100), dark: false });
    // Seconds awake and in all, whether it is in the dark; whether it woke, and for its user.
    for (mono, up, dark, seen) in [
        (1, 101, false, (false, false)),
        // A late thread moves both clocks.
        (4, 104, false, (false, false)),
        (5, 200, false, (true, true)),
        (6, 201, false, (false, false)),
        (7, 300, true, (true, false)),
        (8, 301, true, (false, false)),
        (9, 400, true, (true, false)),
        // For its user with no sleep between.
        (10, 401, false, (false, true)),
        (11, 402, false, (false, false)),
        (12, 403, true, (true, false)),
        (13, 500, false, (true, true)),
    ] {
        assert_eq!(clocks.look(start + s(mono), &Power { up: s(up), dark }), seen, "at {mono}");
    }
}

#[test]
fn a_fan_the_mac_kept_in_a_dark_wake_is_taken_again_once_it_wakes_for_its_user() {
    let s = Duration::from_secs;
    let smc = FakeSmc::m3_pro();
    smc.lock_manual(0);
    let smc = Arc::new(smc);
    let mut sampler = Sampler::discover(smc.clone()).unwrap();
    let start = Instant::now();
    let control = Controller::new(&*smc, &sampler.sample(start), start).unwrap();
    let place = Place::new();
    let mut device = Device::new(sampler, Some(control), Some(place.take(&*smc).unwrap()));
    let power = Arc::new(Mutex::new(Power { up: s(0), dark: false }));
    let theirs = power.clone();
    device.power = Box::new(move || *theirs.lock().unwrap());
    let mut clocks = Clocks::new(start, &power.lock().unwrap());
    let mut at = 0;
    // So many seconds awake, after a sleep of so many.
    let mut run = |device: &mut Device<_>, slept: u64, secs: u64, dark: bool| {
        for second in 1..=secs {
            at += 1;
            let mut power = power.lock().unwrap();
            power.up += s(1 + if second == 1 { slept } else { 0 });
            power.dark = dark;
            drop(power);
            device.sample(&mut clocks, start + s(at));
            let control = device.control.as_ref().unwrap();
            if !control.owns_any() && !control.busy() {
                device.unmark();
            }
        }
        device.control.as_ref().unwrap().status().fan(0).unwrap()
    };
    device.mark_for(&Request::Hold { fan: 0, rpm: 2500.0 }).unwrap();
    device.control.as_mut().unwrap().request(&smc, Request::Hold { fan: 0, rpm: 2500.0 }, start);
    let held = FanControl::Held { target: 2500.0 };
    assert_eq!(run(&mut device, 0, 5, false), held);
    let taken_in_its_sleep = |tries| {
        ["Ftst", "F0Md", "F1Md"].iter().for_each(|key| smc.set_u8(key, 0));
        smc.lock_manual(tries);
    };
    taken_in_its_sleep(u32::MAX);
    assert!(matches!(run(&mut device, 600, 45, true), FanControl::Failed(_)));
    assert!(!place.marker().exists());
    // An hour in the dark is no reason to try.
    let written = smc.writes().len();
    assert!(matches!(run(&mut device, 600, 3600, true), FanControl::Failed(_)));
    assert_eq!(smc.writes().len(), written);
    taken_in_its_sleep(0);
    assert!(matches!(run(&mut device, 0, 29, false), FanControl::Failed(_)));
    assert_eq!(run(&mut device, 0, 5, false), held);
    assert!(place.marker().exists(), "a kill from here on is recovered");
}

/// What a kill at one moment leaves behind: the modes of both fans, `Ftst`, and the marker.
#[derive(Clone, Debug, PartialEq)]
struct Left {
    modes: [Option<u8>; 3],
    marker: bool,
}

/// An SMC that notes what a kill just before and just after each write would leave.
struct Watched {
    smc: FakeSmc,
    marker: PathBuf,
    left: Mutex<Vec<Left>>,
}

impl Watched {
    fn note(&self) {
        let modes = ["F0Md", "F1Md", "Ftst"].map(|key| self.smc.u8_of(key));
        self.left.lock().unwrap().push(Left { modes, marker: self.marker.exists() });
    }
}

impl SmcIo for Watched {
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
        self.note();
        let result = self.smc.write_with(key, info, bytes);
        self.note();
        result
    }
}

#[test]
fn a_curve_to_go_by_marks_no_fan_as_held() {
    let place = Place::new();
    let smc = Arc::new(FakeSmc::m3_pro());
    let lease = place.take(&smc).unwrap();
    let mut sampler = Sampler::discover(smc.clone()).unwrap();
    let now = Instant::now();
    let control = Controller::new(&smc, &sampler.sample(now), now).unwrap();
    // Nothing can be marked: a request that takes a fan is refused then.
    fs::create_dir_all(place.0.join("anemo").join("owned.partial").join("x")).unwrap();
    let (commands, rx) = mpsc::channel();
    let (out, mut messages) = tokio::sync::mpsc::channel(64);
    let device = Device::new(sampler, Some(control), Some(lease));
    let handle = thread::spawn(move || device.run(Duration::from_secs(10), rx, out));
    let curve = anemo_core::curve::Preset::Cool.curve();
    commands.send(Command::Control(Request::Curve { fan: 1, curve })).unwrap();
    assert!(matches!(messages.blocking_recv(), Some(Message::Control(_))));
    assert!(matches!(messages.blocking_recv(), Some(Message::Fans(_))));
    commands.send(Command::Control(Request::Hold { fan: 1, rpm: 2000.0 })).unwrap();
    assert!(matches!(messages.blocking_recv(), Some(Message::Refused(_))));
    drop(commands);
    assert!(handle.join().unwrap() && smc.writes().is_empty());
}

#[test]
fn an_anemo_that_ends_leaves_word_of_the_unlock_it_wrote_back_and_only_of_that() {
    for locks in [true, false] {
        let place = Place::new();
        let smc = FakeSmc::m3_pro();
        if locks {
            smc.lock_manual(0);
        }
        let smc = Arc::new(smc);
        let lease = place.take(&smc).unwrap();
        let mut sampler = Sampler::discover(smc.clone()).unwrap();
        let now = Instant::now();
        let control = Controller::new(&smc, &sampler.sample(now), now).unwrap();
        let (commands, rx) = mpsc::channel();
        let (out, mut messages) = tokio::sync::mpsc::channel(64);
        let device = Device::new(sampler, Some(control), Some(lease));
        let handle = thread::spawn(move || device.run(Duration::from_millis(50), rx, out));
        commands.send(Command::Control(Request::Hold { fan: 0, rpm: 3000.0 })).unwrap();
        wait_for(&mut messages, 0, FanControl::Held { target: 3000.0 });
        commands.send(Command::Quit).unwrap();
        assert!(handle.join().unwrap());
        let said = fs::read_to_string(place.0.join("anemo").join("control.lock")).unwrap();
        assert_eq!(!said.is_empty(), locks, "{said:?}");
    }
}

#[test]
fn a_kill_at_any_step_is_recovered_by_the_next_anemo() {
    let place = Place::new();
    let smc = FakeSmc::m3_pro();
    smc.lock_manual(1);
    let smc = Arc::new(Watched { smc, marker: place.marker(), left: Mutex::default() });
    let lease = place.take(&smc).unwrap();
    let mut sampler = Sampler::discover(smc.clone()).unwrap();
    let now = Instant::now();
    let control = Controller::new(&smc, &sampler.sample(now), now).unwrap();
    // The lease is taken, no fan is: nothing is marked yet.
    smc.note();
    assert!(!place.marker().exists());
    let (commands, rx) = mpsc::channel();
    let (out, mut messages) = tokio::sync::mpsc::channel(64);
    let device = Device::new(sampler, Some(control), Some(lease));
    let handle = thread::spawn(move || device.run(Duration::from_millis(50), rx, out));
    for fan in [0, 1] {
        commands.send(Command::Control(Request::Hold { fan, rpm: 3000.0 })).unwrap();
        wait_for(&mut messages, fan, FanControl::Held { target: 3000.0 });
    }
    commands.send(Command::Quit).unwrap();
    assert!(handle.join().unwrap());
    // Every fan is back and the marker is gone.
    smc.note();

    let mut left = smc.left.lock().unwrap().clone();
    let (first, last) = (left[0].clone(), left[left.len() - 1].clone());
    assert_eq!(first, Left { modes: [Some(3), Some(3), Some(0)], marker: false });
    assert_eq!(last, first);
    assert!(left[1..left.len() - 1].iter().all(|l| l.marker), "no write without the marker: {left:?}");
    left.dedup();
    // The firmware lets go of fan 1 first, taken along with the one asked for.
    for held in [[Some(3), Some(1), Some(1)], [Some(1); 3], [Some(0), Some(1), Some(1)], [Some(3), Some(3), Some(1)]] {
        assert!(left.iter().any(|l| l.modes == held), "a kill with {held:?} is among them: {left:?}");
    }
    for l in left {
        let next = Place::new();
        if l.marker {
            next.take(&FakeSmc::m3_pro()).unwrap().mark().unwrap();
        }
        let smc = FakeSmc::m3_pro();
        for (key, mode) in ["F0Md", "F1Md", "Ftst"].iter().zip(l.modes) {
            smc.set_u8(key, mode.unwrap());
        }
        let _lease = next.take(&smc).unwrap();
        assert!([smc.u8_of("F0Md"), smc.u8_of("F1Md")].iter().all(|m| *m != Some(1)), "fans left held after {l:?}");
        assert_eq!(smc.u8_of("Ftst"), Some(0), "after {l:?}");
        assert!(!next.marker().exists());
    }
}

/// A device on `smc` that ran the requests and quit. Whether all came back, and what it said.
fn run_with(
    smc: &Arc<FakeSmc>,
    lease: Option<Lease>,
    requests: impl IntoIterator<Item = Request>,
) -> (bool, Vec<Message>) {
    let mut sampler = Sampler::discover(smc.clone()).unwrap();
    let now = Instant::now();
    let control = Controller::new(smc, &sampler.sample(now), now).unwrap();
    let (commands, rx) = mpsc::channel();
    let (out, mut messages) = tokio::sync::mpsc::channel(64);
    for request in requests {
        commands.send(Command::Control(request)).unwrap();
    }
    commands.send(Command::Quit).unwrap();
    let back = Device::new(sampler, Some(control), lease).run(Duration::from_secs(1), rx, out);
    let mut said = Vec::new();
    while let Ok(message) = messages.try_recv() {
        said.push(message);
    }
    (back, said)
}

#[test]
fn a_fan_that_does_not_go_back_as_anemo_ends_leaves_the_marker() {
    let place = Place::new();
    let smc = Arc::new(FakeSmc::m3_pro());
    let lease = place.take(&smc).unwrap();
    let mut sampler = Sampler::discover(smc.clone()).unwrap();
    let now = Instant::now();
    let control = Controller::new(&smc, &sampler.sample(now), now).unwrap();
    let (commands, rx) = mpsc::channel();
    let (out, mut messages) = tokio::sync::mpsc::channel(64);
    let device = Device::new(sampler, Some(control), Some(lease));
    let handle = thread::spawn(move || device.run(Duration::from_millis(50), rx, out));
    commands.send(Command::Control(Request::Hold { fan: 0, rpm: 2000.0 })).unwrap();
    wait_for(&mut messages, 0, FanControl::Held { target: 2000.0 });
    smc.refuse("F0Md", 0x86);
    commands.send(Command::Quit).unwrap();
    assert!(!handle.join().unwrap());
    assert!(place.marker().exists(), "the next anemo tries again");
    smc.allow("F0Md");
    let _lease = place.take(&smc).unwrap();
    assert_eq!(smc.u8_of("F0Md"), Some(0));
    assert!(!place.marker().exists());
}

#[test]
fn a_fan_that_cannot_be_marked_is_not_taken() {
    let hold = || Request::Hold { fan: 0, rpm: 2000.0 };
    let place = Place::new();
    let smc = Arc::new(FakeSmc::m3_pro());
    let lease = place.take(&smc).unwrap();
    // The marker cannot be written once its folder is gone.
    fs::remove_dir_all(place.marker().parent().unwrap()).unwrap();
    for lease in [Some(lease), None] {
        let (back, said) = run_with(&smc, lease, [hold()]);
        assert!(back);
        assert!(smc.writes().is_empty(), "the SMC is not written");
        assert!(matches!(&said[..], [Message::Refused(why)] if why.starts_with("fans left as they are: ")));
    }
}

#[test]
fn handing_back_needs_no_marker() {
    let place = Place::new();
    let smc = Arc::new(FakeSmc::m3_pro());
    let mut device = Device::new(
        Sampler::discover(smc.clone()).unwrap(),
        Controller::new(&smc, &Sampler::discover(smc.clone()).unwrap().sample(Instant::now()), Instant::now()),
        Some(place.take(&smc).unwrap()),
    );
    device.mark_for(&Request::Release { fan: 0 }).unwrap();
    device.mark_for(&Request::ReleaseAll).unwrap();
    assert!(!place.marker().exists());
    device.mark_for(&Request::StepAll { by: 100.0 }).unwrap();
    assert!(place.marker().exists());
}

#[test]
fn a_mac_without_fans_needs_no_lease() {
    let smc = FakeSmc::new();
    smc.set_u8("FNum", 0);
    smc.set_flt("Tp0a", 50.0);
    let smc = Arc::new(smc);
    let (back, said) = run_with(&smc, None, [Request::HoldAll { rpm: 2000.0 }, Request::FixAll, Request::ReleaseAll]);
    assert!(back);
    assert!(smc.writes().is_empty());
    assert!(!said.iter().any(|m| matches!(m, Message::Refused(_))), "nothing to refuse, as before");
}

/// The next message that `want` picks something from.
fn next<T>(messages: &mut tokio::sync::mpsc::Receiver<Message>, want: impl Fn(Message) -> Option<T>) -> T {
    let until = Instant::now() + NEVER;
    while Instant::now() < until {
        if let Some(found) = want(messages.blocking_recv().expect("the device runs")) {
            return found;
        }
    }
    panic!("it never came");
}

fn status_of(message: Message) -> Option<ControlStatus> {
    match message {
        Message::Control(status) | Message::Sample { control: Some(status), .. } => Some(status),
        _ => None,
    }
}

/// Fan 0 at a slow speed as a killed anemo leaves it.
fn left_slow() -> Arc<FakeSmc> {
    let smc = FakeSmc::m3_pro();
    smc.set_u8("F0Md", 1);
    smc.set_flt("F0Tg", 1500.0);
    Arc::new(smc)
}

#[test]
fn a_second_anemo_takes_over_from_a_killed_one_and_keeps_at_a_stuck_fan() {
    let place = Place::new();
    let smc = left_slow();
    smc.refuse("F0Md", 0x86);
    let mut first = place.take(&FakeSmc::m3_pro()).unwrap();
    first.mark().unwrap();
    let device = Device::new(Sampler::discover(smc.clone()).unwrap(), None, None).waiting(place.taker());
    let (commands, rx) = mpsc::channel();
    let (out, mut messages) = tokio::sync::mpsc::channel(64);
    let handle = thread::spawn(move || device.run(Duration::from_millis(50), rx, out));
    let why = next(&mut messages, |m| if let Message::ReadOnly(why) = m { Some(why) } else { None });
    assert_eq!(why, ReadOnly::OtherAnemo);
    assert!(smc.writes().is_empty(), "the fans are the first one's");
    // Killed: the lock goes, the marker stays.
    drop(first);
    let status = next(&mut messages, status_of);
    assert_eq!(status.fan(0), Some(FanControl::NotBack), "on screen");
    assert_eq!(smc.flt_of("F0Tg"), Some(5349.0), "fast, not slow");
    assert!(place.marker().exists());
    assert!(matches!(place.take(&*smc), Err(Refused::Busy)), "the lease is kept");
    // It goes back at a later try, is watched, and the marker goes while anemo runs on.
    smc.allow("F0Md");
    next(&mut messages, |m| status_of(m).filter(|s| s.fan(0) == Some(FanControl::System)));
    assert_eq!(smc.u8_of("F0Md"), Some(0));
    thread::sleep(Duration::from_millis(500));
    assert!(place.marker().exists(), "still watched");
    next(&mut messages, |_| (!place.marker().exists()).then_some(()));
    // Control is offered then, the marker first.
    commands.send(Command::Control(Request::Hold { fan: 0, rpm: 3000.0 })).unwrap();
    wait_for(&mut messages, 0, FanControl::Held { target: 3000.0 });
    assert!(place.marker().exists());
    commands.send(Command::Quit).unwrap();
    assert!(handle.join().unwrap());
    assert!(!place.marker().exists());
}

#[test]
fn quitting_while_a_fan_is_stuck_leaves_the_marker() {
    let place = Place::new();
    let smc = left_slow();
    smc.refuse("F0Md", 0x86);
    place.take(&FakeSmc::m3_pro()).unwrap().mark().unwrap();
    let mut sampler = Sampler::discover(smc.clone()).unwrap();
    let taken = place.taker()(&smc).unwrap();
    let now = Instant::now();
    let (control, lease) = taken.control(&smc, &sampler.sample(now), now).unwrap();
    let (commands, rx) = mpsc::channel();
    let (out, _messages) = tokio::sync::mpsc::channel(64);
    commands.send(Command::Quit).unwrap();
    assert!(!Device::new(sampler, Some(control), Some(lease)).run(Duration::from_secs(1), rx, out));
    assert!(place.marker().exists());
    assert_eq!(smc.flt_of("F0Tg"), Some(5349.0));
}

#[test]
fn the_lease_of_an_anemo_that_ended_is_taken_without_touching_the_fans() {
    let place = Place::new();
    // Another app's fan: no marker says otherwise.
    let smc = left_slow();
    let first = place.take(&FakeSmc::m3_pro()).unwrap();
    let mut device = Device::new(Sampler::discover(smc.clone()).unwrap(), None, None).waiting(place.taker());
    let (out, mut messages) = tokio::sync::mpsc::channel(64);
    device.try_lease(&out);
    assert!(device.control.is_none() && device.waiting.is_some());
    drop(first);
    device.try_lease(&out);
    assert!(device.control.is_some() && device.lease.is_some() && device.waiting.is_none());
    assert!(matches!(messages.try_recv(), Ok(Message::ReadOnly(ReadOnly::OtherAnemo))));
    assert!(matches!(messages.try_recv(), Ok(Message::Control(_))));
    assert!(smc.writes().is_empty());
}

#[test]
fn a_lease_that_cannot_be_taken_says_why() {
    let place = Place::new();
    let smc = left_slow();
    // A file where the lease's folder should be.
    fs::write(place.0.join("anemo"), "").unwrap();
    let mut device = Device::new(Sampler::discover(smc.clone()).unwrap(), None, None).waiting(place.taker());
    let (out, mut messages) = tokio::sync::mpsc::channel(64);
    device.try_lease(&out);
    assert!(matches!(messages.try_recv(), Ok(Message::NoLease(why)) if why.contains("is not what anemo made")));
    assert!(device.waiting.is_some() && smc.writes().is_empty());
}
