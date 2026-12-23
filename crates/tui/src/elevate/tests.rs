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
        assert_eq!(step(Want::Root, false, false, fans, true), Step::Ask);
    }
    for [root, asked, fans, terminal] in every() {
        for want in [Want::Control, Want::View, Want::Root] {
            let ask = step(want, root, asked, fans, terminal) == Step::Ask;
            assert!(!ask || (!root && !asked && terminal && want != Want::View), "{want:?}");
        }
    }
}

#[test]
fn root_is_never_asked_for() {
    for [_, asked, fans, terminal] in every() {
        for want in [Want::Control, Want::Root] {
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
    for want in [Want::Control, Want::Root] {
        assert_eq!(step(want, false, false, true, false), Step::NoTerminal);
        for terminal in [true, false] {
            assert_eq!(step(want, false, true, true, terminal), Step::StillNotRoot, "no loop");
        }
    }
}

#[test]
fn sudo_gets_the_arguments_as_they_were_given() {
    let given = os(&["--interval", "0.5", "--no-icons", "-x", "A=b", "a b", "$(id)", "--"]);
    let screen = Screen { truecolor: true, no_color: false };
    let all = sudo_args(Path::new("/opt/x=y/anemo"), OsStr::new("/Users/me"), screen, &given);
    // No option of sudo's own: a sudoers file can refuse those.
    assert_eq!(all[..5], os(&["--", "/opt/x=y/anemo", "--from-user", "/Users/me", "truecolor"]));
    assert_eq!(all[5..], given);
    // And anemo, run by it, finds them again.
    assert_eq!(asked(all[2..].to_vec()), (Some(Asked { home: "/Users/me".into(), screen }), given));
}

#[test]
fn the_colours_come_along_and_nothing_else_does() {
    for truecolor in [true, false] {
        for no_color in [true, false] {
            let screen = Screen { truecolor, no_color };
            assert_eq!(Screen::of_word(OsStr::new(screen.word())), screen);
            assert_eq!(screen.depth() == Depth::TrueColor, truecolor);
        }
    }
    for word in ["", "TRUECOLOR", "--restore", "truecolor;id"] {
        assert_eq!(Screen::of_word(OsStr::new(word)), Screen::default(), "{word:?}");
    }
}

#[test]
fn only_a_flag_in_front_says_that_sudo_was_asked() {
    for args in
        [&[][..], &["--from-user"], &["--from-user", "/Users/me"], &["-x", "--from-user", "/Users/me", "indexed"]]
    {
        assert_eq!(asked(os(args)), (None, os(args)));
    }
    // An unknown home still says that sudo was asked.
    let unknown = Asked { home: "".into(), screen: Screen::default() };
    assert_eq!(asked(os(&["--from-user", "", "indexed"])), (Some(unknown), vec![]));
}

#[test]
fn root_runs_anemo_itself_so_the_user_who_asked_stays_known() {
    let args = ["daemon", "install"].map(OsString::from);
    let root = as_root(Path::new("/x/anemo"), &args, true);
    assert_eq!(
        (root.get_program(), root.get_args().collect::<Vec<_>>()),
        (OsStr::new("/x/anemo"), args.iter().map(|a| a.as_os_str()).collect())
    );
    assert_eq!(as_root(Path::new("/x/anemo"), &args, false).get_program(), SUDO);
}

#[test]
fn ctrl_z_stops_nothing_while_sudo_has_the_terminal() {
    let pty = portable_pty::native_pty_system().openpty(portable_pty::PtySize::default()).unwrap();
    let tty = pty.master.tty_name().unwrap();
    let key = || {
        let all = String::from_utf8(stty(&tty, &["-a"]).unwrap()).unwrap();
        all.split([';', '\n']).find(|part| part.trim().starts_with("susp =")).unwrap().trim().to_owned()
    };
    let before = key();
    assert_ne!(before, "susp = <undef>");
    let off = NoSuspend::on(tty.clone()).unwrap();
    assert_eq!(key(), "susp = <undef>");
    drop(off);
    assert_eq!(key(), before);
    assert!(NoSuspend::on("/dev/null".into()).is_none());
}
