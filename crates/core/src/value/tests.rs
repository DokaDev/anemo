use super::*;

#[test]
fn flt_is_a_little_endian_f32() {
    // F0Mn as read on an M3 Pro.
    assert_eq!(decode(FLT, &[0x00, 0xc0, 0xa8, 0x44]), Some(1350.0));
}

#[test]
fn ioft_is_16_16_fixed_point_little_endian() {
    // TG0B on an M3 Pro, which equals the battery's TB0T.
    let c = decode(IOFT, &[0x99, 0x99, 0x21, 0, 0, 0, 0, 0]).unwrap();
    assert!((c - 33.6).abs() < 0.01, "{c}");
}

#[test]
fn intel_fixed_point_types_are_big_endian() {
    assert_eq!(decode(SP78, &[0x20, 0x80]), Some(32.5));
    assert_eq!(decode(SP78, &[0xff, 0x00]), Some(-1.0));
    // 1350 rpm in fpe2: 1350 << 2.
    assert_eq!(decode(FPE2, &(1350u16 << 2).to_be_bytes()), Some(1350.0));
}

#[test]
fn integers_are_big_endian() {
    assert_eq!(decode(UI8, &[2]), Some(2.0));
    assert_eq!(decode(UI16, &[0x96, 0x00]), Some(38400.0));
    // #KEY on an M3 Pro.
    assert_eq!(decode(UI32, &[0, 0, 0x09, 0x03]), Some(2307.0));
}

#[test]
fn other_types_sizes_and_non_numbers_are_none() {
    assert_eq!(decode(Key::from_static("flag"), &[1]), None);
    assert_eq!(decode(FLT, &[0, 0]), None);
    assert_eq!(decode(FLT, &f32::NAN.to_le_bytes()), None);
    assert_eq!(decode(FLT, &f32::INFINITY.to_le_bytes()), None);
}

#[test]
fn numeric_types_are_known_by_type_and_size() {
    assert!(is_numeric(FLT, 4));
    assert!(is_numeric(IOFT, 8));
    assert!(!is_numeric(FLT, 8));
    assert!(!is_numeric(IOFT, 12));
    assert!(!is_numeric(UI8, 0));
    assert!(!is_numeric(Key::from_static("ch8*"), 4));
}
