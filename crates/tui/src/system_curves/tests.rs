use std::os::unix::fs::{PermissionsExt as _, symlink};

use super::*;
use crate::config::FanCurve;

/// A folder that stands for `/`, and goes when this is dropped.
struct Scratch {
    top: PathBuf,
    place: Place,
}

impl Scratch {
    fn new(name: &str) -> Scratch {
        let top = std::env::temp_dir().join(format!("anemo-system-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&top);
        fs::create_dir_all(top.join("Support")).unwrap();
        let owner = fs::metadata(&top).unwrap().uid();
        Scratch { place: Place::below(&top, owner), top }
    }

    /// With curves already written.
    fn written(name: &str) -> Scratch {
        let s = Scratch::new(name);
        s.place.write(&curves()).unwrap();
        s
    }

    fn refused(&self) -> String {
        self.place.read().unwrap_err()
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.top);
    }
}

fn curves() -> Curves {
    Curves { fans: [(1, FanCurve { follow: true, ..FanCurve::default() })].into() }
}

fn chmod(path: &Path, mode: u32) {
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
}

#[test]
fn curves_survive_a_write_and_a_read() {
    let s = Scratch::new("round");
    assert_eq!(s.place.read(), Ok(None), "no folder yet");
    s.place.write(&curves()).unwrap();
    assert_eq!(s.place.read(), Ok(Some(curves())));
    let mode = |path: &Path| fs::metadata(path).unwrap().mode() & 0o777;
    assert_eq!(mode(&s.place.file()) & !0o644, 0);
    assert_eq!(mode(&s.place.dir) & !0o755, 0);
    s.place.write(&Curves::default()).unwrap();
    assert_eq!(s.place.read(), Ok(Some(Curves::default())), "replaced whole");
    assert_eq!(fs::read_dir(&s.place.dir).unwrap().count(), 1, "nothing is left beside it");
    fs::remove_file(s.place.file()).unwrap();
    assert_eq!(s.place.read(), Ok(None));
}

#[test]
fn the_real_one_is_roots_in_library() {
    let place = Place::system();
    assert_eq!(place.file(), Path::new("/Library/Application Support/anemo/curves.toml"));
    assert_eq!((place.top.as_path(), place.owner), (Path::new("/"), 0));
}

#[test]
fn a_folder_on_the_way_that_others_can_write_is_refused() {
    let s = Scratch::written("writable");
    for dir in [s.top.clone(), s.top.join("Support"), s.place.dir.clone()] {
        for mode in [0o775, 0o757] {
            chmod(&dir, mode);
            assert!(s.refused().contains("can be written by others"), "{dir:?} {mode:o}");
            assert!(s.place.write(&Curves::default()).is_err(), "{dir:?} {mode:o}");
        }
        chmod(&dir, 0o755);
    }
    assert_eq!(s.place.read(), Ok(Some(curves())), "and was not written meanwhile");
}

#[test]
fn a_folder_on_the_way_that_is_a_link_is_refused() {
    let s = Scratch::written("linked");
    for dir in [s.place.dir.clone(), s.top.join("Support")] {
        let moved = dir.with_extension("moved");
        fs::rename(&dir, &moved).unwrap();
        symlink(&moved, &dir).unwrap();
        assert!(s.refused().contains("is a link"), "{dir:?}");
        assert!(s.place.write(&Curves::default()).is_err(), "{dir:?}");
        fs::remove_file(&dir).unwrap();
        fs::rename(&moved, &dir).unwrap();
    }
    assert_eq!(s.place.read(), Ok(Some(curves())), "and was not written through the link");
}

#[test]
fn a_file_that_is_not_roots_alone_is_refused() {
    let s = Scratch::written("file");
    let file = s.place.file();
    chmod(&file, 0o664);
    assert!(s.refused().contains("can be written by others"));
    chmod(&file, 0o644);
    let other = Place { owner: s.place.owner + 1, ..s.place.clone() };
    assert!(other.read().unwrap_err().contains("does not belong to root"));
    assert!(other.write(&Curves::default()).is_err());
    // Only the file is another's: the folders are fine.
    let meta = fs::metadata(&file).unwrap();
    assert!(check(&file, true, &meta, other.owner).is_err());

    // A link, even to a file that would do.
    let target = s.top.join("target");
    fs::rename(&file, &target).unwrap();
    symlink(&target, &file).unwrap();
    s.refused();
    // Writing replaces the link, not what it leads to.
    let before = fs::read_to_string(&target).unwrap();
    s.place.write(&Curves::default()).unwrap();
    assert_eq!(fs::read_to_string(&target).unwrap(), before);
    assert!(fs::symlink_metadata(&file).unwrap().is_file());

    fs::remove_file(&file).unwrap();
    fs::create_dir(&file).unwrap();
    assert!(s.refused().contains("something else"));
    assert!(s.place.write(&Curves::default()).is_err());
}

#[test]
fn a_broken_file_is_refused_without_quoting_it() {
    let s = Scratch::written("broken");
    for text in ["secret [", "secret = 1\nfans = 2", "[fans.secret]\npoints = []", "[fans.0]\npoints = [[9.0, 0.5]]"] {
        fs::write(s.place.file(), text).unwrap();
        let why = s.refused();
        assert!(why.contains("does not hold valid curves") && !why.contains("secret"), "{why}");
    }
    fs::write(s.place.file(), [0xff, 0xfe]).unwrap();
    assert!(s.refused().contains("is not text"));
}

#[test]
fn a_file_too_large_is_not_read() {
    let s = Scratch::written("large");
    let text = fs::read_to_string(s.place.file()).unwrap();
    let padded = |len: u64| format!("{text}#{}", "x".repeat(len as usize - text.len() - 1));
    fs::write(s.place.file(), padded(MAX_BYTES)).unwrap();
    assert_eq!(s.place.read(), Ok(Some(curves())), "what fits is read");
    fs::write(s.place.file(), padded(MAX_BYTES + 1)).unwrap();
    assert!(s.refused().contains("too large"));
}
