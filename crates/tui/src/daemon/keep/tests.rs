use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
use std::path::Path;

use super::*;
use crate::tests::Folder;

#[test]
fn only_more_than_six_takes_in_ten_minutes_are_too_many_and_only_for_ten() {
    let start = Instant::now();
    let at = |secs: u64| start + Duration::from_secs(secs);
    let mut takes = Takes::default();
    for n in 0..100 {
        takes.count(at(n * 101));
        assert_eq!(takes.left(at(n * 101)), None, "six within any ten minutes");
    }
    let mut takes = Takes::default();
    for n in 0..MAX_TAKES as u64 {
        takes.count(at(n));
        assert_eq!(takes.left(at(n)), None);
    }
    takes.count(at(10));
    assert_eq!(takes.left(at(10)), Some(TAKES_WITHIN));
    assert_eq!(takes.left(at(609)), Some(Duration::from_secs(1)));
    assert_eq!(takes.left(at(610)), None);
    takes.count(at(611));
    assert_eq!(takes.left(at(611)), None, "counted anew");
}

/// Its settings in a folder of its own, and none in it yet.
fn kept() -> (Folder, SettingsFile, Keep) {
    let top = Folder::new();
    std::fs::create_dir_all(top.join("Support")).unwrap();
    let (file, keep) = load(&top);
    (top, file, keep)
}

fn load(top: &Path) -> (SettingsFile, Keep) {
    let owner = std::fs::metadata(top).unwrap().uid();
    let file = SettingsFile::below(top, owner);
    let keep = Keep::load(&file, &Place::below(top, owner), owner, &mut Log::new(|_| {}));
    (file, keep)
}

fn fixed(fan: u8, rpm: f64) -> Request {
    Request::Set { fan, setting: Setting::Fixed(crate::settings::Rpm::new(rpm).unwrap()), edit: None }
}

#[test]
fn what_hands_fans_back_is_followed_before_it_is_written_and_the_rest_after() {
    let (_top, file, mut keep) = kept();
    let mut log = Log::new(|_| {});
    let set = |fan, setting| Request::Set { fan, setting, edit: None };
    let written = || file.read().unwrap().unwrap();
    assert_eq!(keep.change(&set(0, Setting::Custom), &mut log), Ok(Change::Taken));
    assert_eq!(&written(), keep.settings());
    assert_eq!(keep.change(&set(0, Setting::Mac), &mut log), Ok(Change::HandedBack));
    assert_eq!((keep.wants_any(), written().fan(0).setting), (false, Setting::Custom));
    assert!(keep.handed_back(&mut log));
    assert_eq!(&written(), keep.settings());
    assert_eq!(keep.change(&Request::AllMac, &mut log), Ok(Change::Nothing));
}

#[tokio::test(start_paused = true)]
async fn a_speed_that_never_rests_is_written_every_few_seconds() {
    let (_top, file, mut keep) = kept();
    let mut log = Log::new(|_| {});
    keep.change(&fixed(0, 1400.0), &mut log).unwrap();
    let mut writes = 0;
    for step in 1..=100 {
        tokio::time::advance(Duration::from_millis(300)).await;
        assert_eq!(keep.change(&fixed(0, 1400.0 + f64::from(step)), &mut log), Ok(Change::Speeds));
        if keep.save_at().unwrap() <= Instant::now() {
            keep.save(&mut log);
            writes += 1;
            assert_eq!(&file.read().unwrap().unwrap(), keep.settings());
        }
    }
    assert!((5..=6).contains(&writes), "{writes} times in 30 s");
}

#[test]
fn settings_that_do_not_read_are_never_gone_while_they_are_replaced() {
    let (top, file, _) = kept();
    std::fs::create_dir_all(file.path().parent().unwrap()).unwrap();
    std::fs::write(file.path(), "broken [").unwrap();
    let (_, mut keep) = load(&top);
    let mut log = Log::new(|_| {});
    // What the new one is written to first cannot be made: it stops halfway.
    let partial = crate::config::partial_path(&file.path());
    std::fs::create_dir(&partial).unwrap();
    assert_eq!(keep.change(&fixed(0, 1400.0), &mut log), Err(Refusal::NotSaved));
    let aside = file.path().with_extension("toml.unreadable");
    for path in [&file.path(), &aside] {
        assert_eq!(std::fs::read_to_string(path).unwrap(), "broken [");
    }
    assert!(keep.unknown() && load(&top).1.unknown());
    std::fs::remove_dir(partial).unwrap();
    assert_eq!(keep.change(&fixed(0, 1400.0), &mut log), Ok(Change::Taken));
    assert_eq!(&file.read().unwrap().unwrap(), keep.settings());
    assert_eq!(std::fs::read_to_string(aside).unwrap(), "broken [");
}

#[test]
fn only_for_a_fan_whose_return_is_not_written_is_that_said() {
    let (_top, file, mut keep) = kept();
    let mut log = Log::new(|_| {});
    let mac = |fan| Request::Set { fan, setting: Setting::Mac, edit: None };
    keep.change(&fixed(0, 1400.0), &mut log).unwrap();
    let partial = crate::config::partial_path(&file.path());
    std::fs::create_dir(&partial).unwrap();
    assert_eq!(keep.change(&mac(0), &mut log), Ok(Change::HandedBack));
    assert!(!keep.handed_back(&mut log));
    assert_eq!(keep.change(&mac(1), &mut log), Ok(Change::Nothing));
    for request in [mac(0), Request::AllMac] {
        assert_eq!(keep.change(&request, &mut log), Ok(Change::HandedBack));
        assert!(!keep.handed_back(&mut log));
    }
    std::fs::remove_dir(partial).unwrap();
    keep.save(&mut log);
    assert_eq!(keep.change(&mac(0), &mut log), Ok(Change::Nothing), "written since");
}

#[tokio::test(start_paused = true)]
async fn what_is_asked_while_the_mac_has_the_fans_does_not_make_that_longer() {
    let (_top, _, mut keep) = kept();
    let mut log = Log::new(|_| {});
    for _ in 0..3 * MAX_TAKES {
        tokio::time::advance(Duration::from_secs(1)).await;
        keep.change(&fixed(0, 1400.0), &mut log).unwrap();
        keep.change(&Request::AllMac, &mut log).unwrap();
        keep.handed_back(&mut log);
    }
    // From the one too many on.
    let since = Duration::from_secs(2 * MAX_TAKES as u64 - 1);
    assert_eq!(keep.left_to_wait(), Some(TAKES_WITHIN - since));
    tokio::time::advance(TAKES_WITHIN).await;
    assert_eq!(keep.left_to_wait(), None);
}

/// Settings with fan 0 at 1,400 rpm and fan 1 at 1,500, which others can write: so they do not read.
fn unread() -> (Folder, SettingsFile, Keep) {
    let (top, file, mut keep) = kept();
    let mut log = Log::new(|_| {});
    keep.change(&fixed(0, 1400.0), &mut log).unwrap();
    keep.change(&fixed(1, 1500.0), &mut log).unwrap();
    allow(&file, 0o666);
    let (_, keep) = load(&top);
    assert!(keep.unknown() && !keep.wants_any());
    (top, file, keep)
}

fn allow(file: &SettingsFile, mode: u32) {
    std::fs::set_permissions(file.path(), std::fs::Permissions::from_mode(mode)).unwrap();
}

fn settings(keep: &Keep) -> [Setting; 2] {
    [0, 1].map(|fan| keep.settings().fan(fan).setting)
}

fn speed(rpm: f64) -> Setting {
    Setting::Fixed(crate::settings::Rpm::new(rpm).unwrap())
}

#[test]
fn settings_that_did_not_read_are_used_once_they_do_and_a_request_goes_on_top() {
    let mut log = Log::new(|_| {});
    let (_top, file, mut keep) = unread();
    let first = keep.reread_at().unwrap();
    keep.reread(&mut log);
    assert!(keep.reread_at().unwrap() > first && !keep.read_since(), "again a minute later");
    allow(&file, 0o644);
    keep.reread(&mut log);
    assert_eq!(settings(&keep), [speed(1400.0), speed(1500.0)]);
    assert!(keep.read_since() && !keep.read_since() && !keep.unknown() && keep.reread_at().is_none());

    let (_top, file, mut keep) = unread();
    allow(&file, 0o644);
    assert_eq!(keep.change(&fixed(1, 3000.0), &mut log), Ok(Change::Speeds));
    assert_eq!(settings(&keep), [speed(1400.0), speed(3000.0)]);
    assert!(keep.read_since() && !keep.replaced());
}

#[test]
fn settings_that_still_do_not_read_are_put_aside_for_a_request_and_that_is_said() {
    let mut log = Log::new(|_| {});
    let (_top, file, mut keep) = unread();
    let old = std::fs::read_to_string(file.path()).unwrap();
    assert_eq!(keep.change(&fixed(1, 3000.0), &mut log), Ok(Change::Taken));
    assert!(keep.replaced() && !keep.replaced() && !keep.unknown());
    assert_eq!(settings(&keep), [Setting::Mac, speed(3000.0)]);
    assert_eq!(&file.read().unwrap().unwrap(), keep.settings());
    assert_eq!(std::fs::read_to_string(file.path().with_extension("toml.unreadable")).unwrap(), old);
}

#[test]
fn a_fan_set_to_the_mac_while_they_do_not_read_stays_the_macs_once_they_do() {
    let mut log = Log::new(|_| {});
    let mac = |fan| Request::Set { fan, setting: Setting::Mac, edit: None };
    for (request, then) in [(mac(0), [Setting::Mac, speed(1500.0)]), (Request::AllMac, [Setting::Mac; 2])] {
        let (_top, file, mut keep) = unread();
        assert_eq!(keep.change(&request, &mut log), Ok(Change::HandedBack));
        assert!(!keep.handed_back(&mut log), "a daemon started anew would not know");
        assert!(keep.unknown() && !file.path().with_extension("toml.unreadable").exists());
        allow(&file, 0o644);
        keep.reread(&mut log);
        assert_eq!(settings(&keep), then);
        assert!(keep.save_at().is_some_and(|at| at <= Instant::now()));
        assert!(keep.handed_back(&mut log));
        assert_eq!(&file.read().unwrap().unwrap(), keep.settings());
    }
}

#[test]
fn what_reads_and_is_no_settings_is_not_tried_again() {
    let (top, file, _) = kept();
    std::fs::create_dir_all(file.path().parent().unwrap()).unwrap();
    std::fs::write(file.path(), "broken [").unwrap();
    let (_, keep) = load(&top);
    assert!(keep.unknown() && keep.reread_at().is_none());
}

#[test]
fn only_what_goes_over_the_limit_waits_and_what_is_the_macs_again_does_not() {
    let (_top, _, mut keep) = kept();
    let mut log = Log::new(|_| {});
    keep.change(&fixed(1, 1500.0), &mut log).unwrap();
    for _ in 1..MAX_TAKES {
        keep.change(&fixed(0, 1400.0), &mut log).unwrap();
        assert!(!keep.late());
        keep.change(&Request::Set { fan: 0, setting: Setting::Mac, edit: None }, &mut log).unwrap();
    }
    keep.change(&fixed(0, 1400.0), &mut log).unwrap();
    assert!(keep.late() && keep.waits(0) && !keep.waits(1) && keep.wants_now());
    // A try for one that failed is refused as well, and that one is none of those that wait.
    assert!(!keep.try_now(&fixed(1, 1500.0), Change::Nothing, &mut log));
    assert!(keep.late() && !keep.waits(1));
    keep.change(&Request::AllMac, &mut log).unwrap();
    assert!(!keep.waits(0) && !keep.late());
}

#[test]
fn settings_that_read_again_count_as_a_take() {
    let mut log = Log::new(|_| {});
    let (_top, file, mut keep) = unread();
    allow(&file, 0o644);
    keep.reread(&mut log);
    for take in 2..=MAX_TAKES + 1 {
        keep.change(&Request::Set { fan: 0, setting: Setting::Mac, edit: None }, &mut log).unwrap();
        keep.change(&fixed(0, 1400.0), &mut log).unwrap();
        assert_eq!(keep.late(), take > MAX_TAKES, "take {take}");
    }
}
