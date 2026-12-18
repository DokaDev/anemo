use super::fake::FakeSmc;
use super::*;

#[test]
fn keys_parse_print_and_order_like_their_bytes() {
    let k = Key::parse("F0Ac").unwrap();
    assert_eq!(k, Key::from_static("F0Ac"));
    assert_eq!(k.to_string(), "F0Ac");
    assert_eq!(format!("{k:?}"), "Key(\"F0Ac\")");
    assert_eq!(k.bytes(), *b"F0Ac");
    assert!(Key::from_static("F0Ac") < Key::from_static("F1Ac"));
    assert_eq!(Key::from_static("flt ").to_string(), "flt ");
}

#[test]
fn keys_that_are_not_four_ascii_bytes_do_not_parse() {
    assert_eq!(Key::parse("F0A"), None);
    assert_eq!(Key::parse("F0Acc"), None);
    assert_eq!(Key::parse("F0é"), None);
    assert_eq!(Key::from_code(0x0102_0304).to_string(), "????");
}

#[test]
fn fan_keys_stop_at_fan_nine() {
    assert_eq!(Key::fan(0, "Ac"), Some(Key::from_static("F0Ac")));
    assert_eq!(Key::fan(9, "Md"), Some(Key::from_static("F9Md")));
    assert_eq!(Key::fan(10, "Ac"), None);
}

#[test]
fn a_missing_key_is_result_0x84() {
    let smc = FakeSmc::new();
    let err = smc.key_info(Key::from_static("F0Ac")).unwrap_err();
    assert!(err.is_missing_key());
    assert_eq!(err.to_string(), "no such SMC key");
    assert!(!SmcError::Result(0x82).is_missing_key());
}

#[test]
fn read_goes_through_key_info() {
    let smc = FakeSmc::new();
    smc.set_u8("FNum", 2);
    let (info, bytes) = smc.read(Key::from_static("FNum")).unwrap();
    assert_eq!(info.size, 1);
    assert_eq!(info.ty, Key::from_static("ui8 "));
    assert_eq!(bytes, vec![2]);
}

#[test]
fn reading_with_a_stale_size_fails() {
    let smc = FakeSmc::new();
    smc.set_u8("FNum", 2);
    let info = smc.key_info(Key::from_static("FNum")).unwrap();
    smc.set_raw("FNum", "ui16", &[0, 2]);
    assert!(matches!(smc.read_with(Key::from_static("FNum"), info), Err(SmcError::Size { want: 1, got: 2, .. })));
}

#[test]
fn keys_are_listed_by_index() {
    let smc = FakeSmc::new();
    smc.set_u8("FNum", 2);
    smc.set_flt("F0Ac", 1.0);
    assert_eq!(smc.key_count().unwrap(), 2);
    assert_eq!(smc.key_at(0).unwrap(), Key::from_static("F0Ac"));
    assert_eq!(smc.key_at(1).unwrap(), Key::from_static("FNum"));
    assert!(smc.key_at(2).unwrap_err().is_missing_key());
}
