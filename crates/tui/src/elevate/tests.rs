use super::*;

fn os(args: &[&str]) -> Vec<OsString> {
    args.iter().map(OsString::from).collect()
}

/// Every combination of root, asked, fans and terminal.
fn every() -> impl Iterator<Item = [bool; 4]> {
    (0..16u8).map(|n| [n & 1 != 0, n & 2 != 0, n & 4 != 0, n & 8 != 0])
}

#[test]
fn a_user_is_asked_once_for_what_needs_root() {
    assert_eq!(step(Want::Control, false, false, true, true), Step::Ask);
    // Recovery does not hang on the fans being counted.
    for fans in [true, false] {
        assert_eq!(step(Want::Restore, false, false, fans, true), Step::Ask);
    }
    for [root, asked, fans, terminal] in every() {
        for want in [Want::Control, Want::View, Want::Restore] {
            let ask = step(want, root, asked, fans, terminal) == Step::Ask;
            assert!(!ask || (!root && !asked && terminal && want != Want::View), "{want:?}");
        }
    }
}

#[test]
fn root_is_never_asked_for() {
    for [_, asked, fans, terminal] in every() {
        for want in [Want::Control, Want::Restore] {
            assert_eq!(step(want, true, asked, fans, terminal), Step::Go);
        }
    }
}

#[test]
fn a_view_only_reads_whoever_starts_it() {
    for [root, asked, fans, terminal] in every() {
        assert_eq!(step(Want::View, root, asked, fans, terminal), Step::View);
    }
}

#[test]
fn a_mac_without_fans_opens_without_asking() {
    for terminal in [true, false] {
        assert_eq!(step(Want::Control, false, false, false, terminal), Step::NoFans);
    }
}

#[test]
fn where_asking_cannot_work_it_says_so() {
    for want in [Want::Control, Want::Restore] {
        assert_eq!(step(want, false, false, true, false), Step::NoTerminal);
        for terminal in [true, false] {
            assert_eq!(step(want, false, true, true, terminal), Step::StillNotRoot, "no loop");
        }
    }
}

#[test]
fn sudo_gets_the_arguments_as_they_were_given() {
    let given = os(&["--interval", "0.5", "--no-icons", "-x", "A=b", "a b", "$(id)", "--"]);
    let all = sudo_args(Path::new("/opt/x=y/anemo"), OsStr::new("/Users/me"), &given, |_| false);
    assert_eq!(all[..4], os(&["--", "/opt/x=y/anemo", "--from-user", "/Users/me"]));
    assert_eq!(all[4..], given);
    // And anemo, run by it, finds them again.
    assert_eq!(asked(all[2..].to_vec()), (Some("/Users/me".into()), given));
}

#[test]
fn what_the_screen_depends_on_is_named_only_when_set() {
    let first = |set: &[&str]| sudo_args(Path::new("/a"), OsStr::new(""), &[], |n| set.contains(&n))[0].clone();
    assert_eq!(first(&[]), "--");
    assert_eq!(first(&["NO_COLOR", "HOME"]), "--preserve-env=NO_COLOR");
    assert_eq!(first(&["NO_COLOR", "COLORTERM"]), "--preserve-env=COLORTERM,NO_COLOR");
}

#[test]
fn only_a_flag_in_front_says_that_sudo_was_asked() {
    for args in [&[][..], &["--from-user"], &["--no-icons", "--from-user", "/Users/me"]] {
        assert_eq!(asked(os(args)), (None, os(args)));
    }
    // An unknown home still says that sudo was asked.
    assert_eq!(asked(os(&["--from-user", ""])), (Some("".into()), vec![]));
}
