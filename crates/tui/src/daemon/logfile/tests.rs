use super::*;

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("anemo-log-{}-{name}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir(&dir).unwrap();
    dir.join("anemo.log")
}

#[test]
fn it_never_takes_more_than_two_files_of_its_length() {
    let path = scratch("bounded");
    let mut log = LogFile::up_to(&path, 100).unwrap();
    for n in 0..1000 {
        log.line(&format!("line {n:04}"));
        let sizes = [&path, &before(&path)].map(|p| fs::metadata(p).map_or(0, |m| m.len()));
        assert!(sizes.iter().all(|size| *size <= 100), "{sizes:?}");
    }
    let kept = fs::read_to_string(before(&path)).unwrap() + &fs::read_to_string(&path).unwrap();
    assert!(kept.ends_with("line 0999\n") && kept.lines().count() >= 10, "the last lines are there: {kept}");
    // Opened again it goes on where it was, its length known.
    let mut log = LogFile::up_to(&path, 100).unwrap();
    assert!(log.bytes > 0);
    for _ in 0..20 {
        log.line("again....");
    }
    assert!(fs::metadata(&path).unwrap().len() <= 100);
    fs::remove_dir_all(path.parent().unwrap()).unwrap();
}

#[test]
fn it_is_not_written_through_a_link() {
    let path = scratch("link");
    std::os::unix::fs::symlink(path.with_extension("target"), &path).unwrap();
    assert!(LogFile::open(&path).is_err());
    fs::remove_dir_all(path.parent().unwrap()).unwrap();
}
