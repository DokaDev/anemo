use std::time::Duration;

use super::*;

fn parse_str(args: &[&str]) -> Parsed {
    parse(args.iter().map(|a| a.to_string()))
}

fn interval(secs: f64) -> Parsed {
    Parsed::Run(Opts { interval: Duration::from_secs_f64(secs), view: false, icons: true })
}

#[test]
fn no_arguments_read_every_second() {
    assert_eq!(parse_str(&[]), interval(1.0));
}

#[test]
fn the_interval_takes_its_bounds() {
    assert_eq!(parse_str(&["--interval", "0.25"]), interval(0.25));
    assert_eq!(parse_str(&["--interval", "10"]), interval(10.0));
    assert_eq!(parse_str(&["--interval", "2.5"]), interval(2.5));
}

#[test]
fn an_interval_out_of_range_or_not_a_number_fails() {
    for bad in ["0.24", "10.5", "-1", "NaN", "inf", "soon"] {
        assert!(matches!(parse_str(&["--interval", bad]), Parsed::Fail(_)), "{bad}");
    }
    assert!(matches!(parse_str(&["--interval"]), Parsed::Fail(_)), "a missing value");
}

#[test]
fn unknown_arguments_fail() {
    assert_eq!(parse_str(&["--fast"]), Parsed::Fail("unknown argument --fast".into()));
}

#[test]
fn help_and_version_exit() {
    assert_eq!(parse_str(&["-h"]), Parsed::Exit(USAGE.into()));
    assert_eq!(parse_str(&["--help", "--fast"]), Parsed::Exit(USAGE.into()));
    assert!(matches!(parse_str(&["-V"]), Parsed::Exit(v) if v.starts_with("anemo ")));
}

#[test]
fn restore_is_its_own_command() {
    assert_eq!(parse_str(&["--restore"]), Parsed::Restore);
}

#[test]
fn the_curves_file_flags_take_a_path() {
    assert_eq!(parse_str(&["--curves-read", "/tmp/c.toml"]), Parsed::CurvesRead("/tmp/c.toml".into()));
    assert_eq!(parse_str(&["--curves-write", "/tmp/c.toml"]), Parsed::CurvesWrite("/tmp/c.toml".into()));
    assert!(matches!(parse_str(&["--curves-write"]), Parsed::Fail(_)));
}

#[test]
fn view_only_reads() {
    assert_eq!(
        parse_str(&["--view", "--interval", "2"]),
        Parsed::Run(Opts { interval: Duration::from_secs(2), view: true, icons: true })
    );
}

#[test]
fn no_icons_turns_the_icons_off() {
    assert_eq!(
        parse(["--no-icons".to_owned(), "--interval".to_owned(), "2".to_owned()]),
        Parsed::Run(Opts { interval: Duration::from_secs(2), view: false, icons: false })
    );
}

#[test]
fn a_view_does_not_restore() {
    for args in [&["--view", "--restore"][..], &["--restore", "--view"], &["--restore", "--no-icons", "--view"]] {
        assert!(matches!(parse_str(args), Parsed::Fail(why) if why.contains("pick one")), "{args:?}");
    }
    assert!(matches!(parse_str(&["--restore", "--fast"]), Parsed::Fail(_)));
    assert!(matches!(parse_str(&["--restore", "--help"]), Parsed::Exit(_)));
}

#[test]
fn the_daemon_has_commands_of_its_own_which_the_usage_tells_of() {
    for (words, daemon) in [
        (&["run"][..], Daemon::Run { log: false }),
        (&["run", "--log"], Daemon::Run { log: true }),
        (&["install"], Daemon::Install),
        (&["uninstall"], Daemon::Uninstall),
        (&["apply"], Daemon::Apply),
        (&["status"], Daemon::Status),
    ] {
        assert_eq!(parse_str(&[&["daemon"], words].concat()), Parsed::Daemon(daemon));
        assert!(matches!(parse_str(&[&["daemon"], words, &["more"]].concat()), Parsed::Fail(_)), "{words:?}");
        assert!(matches!(parse_str(&[&["--view", "daemon"], words].concat()), Parsed::Fail(_)), "{words:?}");
    }
    for help in [&["daemon"][..], &["daemon", "--help"], &["daemon", "-h"]] {
        assert_eq!(parse_str(help), Parsed::Exit(DAEMON_USAGE.into()));
    }
    assert!(matches!(parse_str(&["daemon", "stop"]), Parsed::Fail(_)));
    assert!(USAGE.contains("anemo daemon install|status|apply|uninstall"));
}
