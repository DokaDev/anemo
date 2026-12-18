use super::*;

#[test]
fn it_keeps_the_newest_samples() {
    let mut r = Ring::new(3);
    assert!(r.is_empty());
    for v in [1.0, 2.0, 3.0, 4.0] {
        r.push(Some(v));
    }
    assert_eq!(r.len(), 3);
    assert_eq!(r.tail(10).collect::<Vec<_>>(), [Some(2.0), Some(3.0), Some(4.0)]);
    assert_eq!(r.tail(2).collect::<Vec<_>>(), [Some(3.0), Some(4.0)]);
    assert_eq!(r.last(), Some(4.0));
}

#[test]
fn gaps_keep_their_place() {
    let mut r = Ring::new(4);
    r.push(Some(1.0));
    r.push(None);
    assert_eq!(r.last(), None);
    assert_eq!(r.tail(4).collect::<Vec<_>>(), [Some(1.0), None]);
}

#[test]
#[should_panic(expected = "at least one sample")]
fn an_empty_history_is_refused() {
    Ring::new(0);
}
