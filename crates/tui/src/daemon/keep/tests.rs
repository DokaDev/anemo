use std::os::unix::fs::MetadataExt as _;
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
    assert!(keep.broken() && load(&top).1.broken());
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
    assert_eq!(keep.left_to_mac(), Some(TAKES_WITHIN - since));
    tokio::time::advance(TAKES_WITHIN).await;
    assert_eq!(keep.left_to_mac(), None);
}
