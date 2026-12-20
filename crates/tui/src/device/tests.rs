use std::sync::Arc;
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use anemo_core::control::{Controller, FanControl, Request};
use anemo_core::sample::Sampler;
use anemo_core::smc::fake::FakeSmc;

use super::*;

/// A device thread on a fake SMC, with control, reading every 50 ms.
fn start(
    smc: FakeSmc,
) -> (Arc<FakeSmc>, mpsc::Sender<Command>, tokio::sync::mpsc::Receiver<Message>, thread::JoinHandle<bool>) {
    let smc = Arc::new(smc);
    let mut sampler = Sampler::discover(smc.clone()).unwrap();
    let now = Instant::now();
    let control = Controller::new(&*smc, &sampler.sample(now), now).unwrap();
    let device = Device::new(sampler, Some(control));
    let (commands, rx) = mpsc::channel();
    let (out, messages) = tokio::sync::mpsc::channel(64);
    let handle = thread::spawn(move || device.run(Duration::from_millis(50), rx, out));
    (smc, commands, messages, handle)
}

/// Waits up to two seconds for the thread to report `want` for fan `index`.
fn wait_for(messages: &mut tokio::sync::mpsc::Receiver<Message>, index: u8, want: FanControl) {
    let deadline = Instant::now() + Duration::from_secs(2);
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
    let device = Device::new(sampler, None);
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
    let deadline = Instant::now() + Duration::from_secs(2);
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
    let device = Device::new(sampler, Some(control));
    let (commands, rx) = mpsc::channel();
    let (out, mut messages) = tokio::sync::mpsc::channel(64);
    let handle = thread::spawn(move || device.run(Duration::from_secs(10), rx, out));
    commands.send(Command::Control(Request::Hold { fan: 0, rpm: 1400.0 })).unwrap();
    wait_for(&mut messages, 0, FanControl::Held { target: 1400.0 });
    smc.set_flt("Tp0b", 101.0);
    // Well before the 10 s sample.
    wait_for(&mut messages, 0, FanControl::Held { target: 5349.0 });
    commands.send(Command::Quit).unwrap();
    assert!(handle.join().unwrap());
}

#[test]
fn sleep_shows_as_the_wall_clock_running_ahead() {
    let s = Duration::from_secs;
    assert!(!slept_between(s(1), s(1)));
    assert!(!slept_between(s(3), s(3)), "a late thread moves both clocks");
    assert!(slept_between(s(1), s(60)));
    assert!(!slept_between(s(5), s(2)), "a clock set back is not a sleep");
}
