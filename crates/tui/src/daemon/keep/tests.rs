use super::*;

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
