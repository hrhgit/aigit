//! 本机没装 agy。报错文字照问题记录里的原文（`RESOURCE_EXHAUSTED`、429、`Resets in 1h34m5s`），
//! 行的格式照 agy 1.5.21 实际写出的样子。
use super::*;
use std::fs;

const SESSION: &str = "4ee02330-fa6f-4421-923e-495acd12b6c5";
/// 2026-12-30 21:28:03 UTC。
const AT: u64 = 1_798_666_083;
const REFUSED: &str = "E1230 21:28:03.474350     253 errorreport.go:282] agent executor error: generating and executing: transport error (ResourceExhausted, HTTP 429): Individual quota reached. Resets in 1h34m5s.: RESOURCE_EXHAUSTED (code 429): Individual quota reached. Resets in 1h34m5s.";

fn ask(lines: &[&str], start: u64) -> TurnStop {
    let logs = tempfile::tempdir().unwrap();
    let text = format!(
        "I1230 21:20:00.000000 1 server.go:1] conversation {SESSION}\n{}\n",
        lines.join("\n")
    );
    fs::write(logs.path().join("cli-20261230_212000.log"), text).unwrap();
    read(
        logs.path(),
        SESSION,
        &TurnSelector::Start(start),
        &TimeZone::UTC,
    )
}

#[test]
fn a_quota_refusal_gives_the_reset_time() {
    let stop = ask(&[REFUSED], AT - 600);
    assert_eq!(stop.reason, StopReason::Quota);
    assert_eq!(stop.reset_at, Some(AT + 3600 + 34 * 60 + 5));
}

#[test]
fn only_the_turn_ending_error_with_code_and_reset_counts() {
    let no_reset = "E1230 21:28:03.000000 1 errorreport.go:282] agent executor error: transport error (ResourceExhausted, HTTP 429): RESOURCE_EXHAUSTED (code 429): Resource has been exhausted (e.g. check quota).";
    let no_code = REFUSED.replace("RESOURCE_EXHAUSTED (code 429)", "429");
    let title = REFUSED.replace(
        "agent executor error:",
        "conversation title generation for x:",
    );
    for line in [no_reset, &no_code, &title] {
        assert_eq!(ask(&[line], AT - 600).reason, StopReason::Unknown, "{line}");
    }
    // 上一轮的报错不算到这一轮。
    assert_eq!(ask(&[REFUSED], AT + 60).reason, StopReason::Unknown);
}

#[test]
fn another_session_or_a_turn_id_stays_unknown() {
    let logs = tempfile::tempdir().unwrap();
    fs::write(logs.path().join("cli-20261230_212000.log"), REFUSED).unwrap();
    for selector in [
        TurnSelector::Start(AT - 600),
        TurnSelector::Turn("t".into()),
    ] {
        let stop = read(logs.path(), SESSION, &selector, &TimeZone::UTC);
        assert_eq!(stop.reason, StopReason::Unknown);
    }
}

#[test]
fn durations_and_the_missing_year() {
    assert_eq!(seconds("95h50m36s.: x"), Some(345_036));
    assert_eq!(seconds("45.2s."), Some(46));
    assert_eq!(seconds("500ms."), None);
    assert_eq!(seconds("soon"), None);
    // 除夕写下的行，过了零点再读，仍是旧年。
    let new_year = 1_798_761_600; // 2027-01-01 00:00:00 UTC
    assert_eq!(
        stamp("E1231 23:59:59.000000", new_year, &TimeZone::UTC),
        Some(new_year - 1)
    );
}
