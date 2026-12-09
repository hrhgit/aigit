use super::auto::{AutoDecision, decide_auto};
use super::refs::parse_packed_ref;
use super::*;

#[test]
fn parses_durations_and_never_and_rejects_bad_ones() {
    assert_eq!(parse_duration("now").unwrap(), Duration::ZERO);
    assert_eq!(parse_duration("0").unwrap(), Duration::ZERO);
    assert_eq!(parse_duration("45").unwrap(), Duration::from_secs(45));
    assert_eq!(parse_duration("30s").unwrap(), Duration::from_secs(30));
    assert_eq!(parse_duration("10m").unwrap(), Duration::from_secs(600));
    assert_eq!(parse_duration("24h").unwrap(), Duration::from_secs(86_400));
    assert_eq!(parse_duration("7d").unwrap(), Duration::from_secs(604_800));
    assert_eq!(
        parse_duration("2w").unwrap(),
        Duration::from_secs(14 * 86_400)
    );
    assert_eq!(parse_expire("never").unwrap(), EXPIRE_NEVER);
    assert_eq!(parse_expire("NEVER").unwrap(), EXPIRE_NEVER);
    assert_eq!(parse_duration("abc").unwrap_err().code, "usage");
    assert_eq!(parse_duration("-1h").unwrap_err().code, "usage");
    assert_eq!(parse_expire("abc").unwrap_err().code, "usage");
}

#[test]
fn parses_packed_refs_and_peeled_tags() {
    let sha1 = "0123456789abcdef0123456789abcdef01234567";
    let sha2 = "fedcba9876543210fedcba9876543210fedcba98";
    let sample = format!(
        "# pack-refs with: peeled fully-peeled sorted\n\
         {sha1} refs/heads/main\n\
         {sha1} refs/aigit/main\n\
         ^{sha2}\n"
    );
    assert_eq!(
        parse_packed_ref(&sample, "refs/aigit/main").as_deref(),
        Some(sha2)
    );
    let plain = format!("{sha1} refs/aigit/main\n");
    assert_eq!(
        parse_packed_ref(&plain, "refs/aigit/main").as_deref(),
        Some(sha1)
    );
    assert_eq!(parse_packed_ref(&plain, "refs/aigit/other"), None);
}

#[test]
fn auto_decision_always_runs_for_orphans_and_backoffs_unexpired_overflow() {
    assert_eq!(decide_auto(0, 0, 1, 32), AutoDecision::Run);
    assert_eq!(decide_auto(10, 0, 1, 32), AutoDecision::Run);
    assert_eq!(decide_auto(40, 0, 0, 32), AutoDecision::Backoff);
    assert_eq!(decide_auto(40, 33, 0, 32), AutoDecision::Run);
    assert_eq!(decide_auto(10, 10, 0, 32), AutoDecision::Skip);
}
