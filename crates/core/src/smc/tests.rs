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
    assert_eq!(err.to_string(), "SMC result 0x84");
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

#[test]
fn writes_are_recorded_and_need_the_right_size() {
    let smc = FakeSmc::m3_pro();
    let k = Key::from_static("F0Tg");
    let info = smc.key_info(k).unwrap();
    smc.write_with(k, info, &2683.0f32.to_le_bytes()).unwrap();
    assert_eq!(smc.flt_of("F0Tg"), Some(2683.0));
    assert!(matches!(smc.write_with(k, info, &[1]), Err(SmcError::Size { .. })));
    assert_eq!(smc.writes(), [("F0Tg".to_string(), 2683.0f32.to_le_bytes().to_vec())]);
}

#[test]
fn a_read_only_smc_refuses_writes_as_without_root() {
    let smc = FakeSmc::m3_pro();
    smc.read_only();
    let k = Key::from_static("F0Md");
    let err = smc.write_with(k, smc.key_info(k).unwrap(), &[1]).unwrap_err();
    assert!(err.is_not_permitted());
    assert_eq!(smc.u8_of("F0Md"), Some(0));
}

#[test]
fn a_locked_smc_wants_the_unlock_then_some_tries() {
    let smc = FakeSmc::m3_pro();
    smc.lock_manual(2);
    let (md, ftst) = (Key::from_static("F0Md"), Key::from_static("Ftst"));
    let (md_info, ftst_info) = (smc.key_info(md).unwrap(), smc.key_info(ftst).unwrap());
    assert_eq!(smc.write_with(md, md_info, &[1]), Err(SmcError::Result(RESULT_LOCKED)));
    smc.write_with(ftst, ftst_info, &[1]).unwrap();
    assert!(smc.write_with(md, md_info, &[1]).is_err());
    assert!(smc.write_with(md, md_info, &[1]).is_err());
    smc.write_with(md, md_info, &[1]).unwrap();
    assert_eq!(smc.u8_of("F0Md"), Some(1));
    // Handing back is never refused.
    smc.write_with(md, md_info, &[0]).unwrap();
    // The system may take its time to have the fan again.
    smc.reclaim_late();
    smc.write_with(ftst, ftst_info, &[0]).unwrap();
    assert_eq!(smc.u8_of("F0Md"), Some(0));
    assert_eq!(smc.write_with(md, md_info, &[1]), Err(SmcError::Result(RESULT_LOCKED)));
    smc.reclaim();
    assert_eq!(smc.u8_of("F0Md"), Some(3));
}
