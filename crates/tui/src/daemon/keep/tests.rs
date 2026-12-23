use std::os::unix::fs::MetadataExt as _;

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

#[test]
fn what_hands_fans_back_is_followed_before_it_is_written_and_the_rest_after() {
    let top = Folder::new();
    std::fs::create_dir_all(top.join("Support")).unwrap();
    let owner = std::fs::metadata(&*top).unwrap().uid();
    let file = SettingsFile::below(&top, owner);
    let mut log = Log::new(|_| {});
    let mut keep = Keep::load(&file, &Place::below(&top, owner), owner, &mut log);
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
