use super::*;
use serde_json::json;
use std::fs;
use tempfile::tempdir;

fn jsonl(lines: &[Value]) -> Vec<u8> {
    let mut out = Vec::new();
    for line in lines {
        out.extend_from_slice(line.to_string().as_bytes());
        out.push(b'\n');
    }
    out
}

#[test]
fn distinguishes_quota_exhausted_temporary_rate_limit_billing_auth_and_network() {
    // 1. Quota exhausted via rate_limit_event rejected + resetsAt.
    let quota_log = jsonl(&[
        json!({"type":"user","promptId":"p-quota","sentAtMs":1_798_571_000_000u64,"message":{"role":"user","content":"work"}}),
        json!({"type":"rate_limit_event","rate_limit_info":{"status":"rejected","resetsAt":1_798_580_000}}),
        json!({"type":"assistant","error":"rate_limit","isApiErrorMessage":true,"message":{"role":"assistant","content":[]}}),
    ]);
    let stop = parse(quota_log.as_slice(), &TurnSelector::Turn("p-quota".into())).unwrap();
    assert_eq!(stop.reason, StopReason::Quota);
    assert_eq!(stop.reset_at, Some(1_798_580_000));

    // 2. Quota exhausted via retry watchdog usage_limit.resets_at + terminal rate_limit error.
    let watchdog_log = jsonl(&[
        json!({"type":"user","promptId":"p-wd","sentAtMs":1_798_571_100_000u64,"message":{"role":"user","content":"work"}}),
        json!({"type":"system","subtype":"api_retry","attempt":1,"error":"rate_limit","error_status":429,"usage_limit":{"resets_at":1_798_590_000,"rate_limit_type":"seven_day"}}),
        json!({"type":"assistant","error":"rate_limit","isApiErrorMessage":true,"message":{"role":"assistant","content":[]}}),
    ]);
    let stop = parse(watchdog_log.as_slice(), &TurnSelector::Start(1_798_571_100)).unwrap();
    assert_eq!(stop.reason, StopReason::Quota);
    assert_eq!(stop.reset_at, Some(1_798_590_000));

    // 3. Temporary rate limit: bare rate_limit / 429 without rejected rate_limit_event or usage_limit.
    let temp_rl = jsonl(&[
        json!({"type":"user","promptId":"p-rl","sentAtMs":1_798_571_200_000u64,"message":{"role":"user","content":"work"}}),
        json!({"type":"assistant","error":"rate_limit","isApiErrorMessage":true,"message":{"role":"assistant","content":[]}}),
    ]);
    let stop = parse(temp_rl.as_slice(), &TurnSelector::Turn("p-rl".into())).unwrap();
    assert_eq!(stop.reason, StopReason::RateLimit);
    assert_eq!(stop.reset_at, None);

    // 4. Overloaded retry followed by server_error ends as temporary RateLimit.
    let overloaded = jsonl(&[
        json!({"type":"user","promptId":"p-ov","sentAtMs":1_798_571_250_000u64,"message":{"role":"user","content":"work"}}),
        json!({"type":"system","subtype":"api_retry","attempt":1,"error":"overloaded","error_status":529}),
        json!({"type":"assistant","error":"server_error","isApiErrorMessage":true,"message":{"role":"assistant","content":[]}}),
    ]);
    let stop = parse(overloaded.as_slice(), &TurnSelector::Turn("p-ov".into())).unwrap();
    assert_eq!(stop.reason, StopReason::RateLimit);
    assert_eq!(stop.reset_at, None);

    // 5. Billing: credits_required on rate_limit_event and billing_error on assistant.
    let credits = jsonl(&[
        json!({"type":"user","promptId":"p-cred","sentAtMs":1_798_571_300_000u64,"message":{"role":"user","content":"work"}}),
        json!({"type":"rate_limit_event","rate_limit_info":{"status":"rejected","errorCode":"credits_required","canUserPurchaseCredits":true}}),
        json!({"type":"assistant","error":"rate_limit","isApiErrorMessage":true,"message":{"role":"assistant","content":[]}}),
    ]);
    let stop = parse(credits.as_slice(), &TurnSelector::Turn("p-cred".into())).unwrap();
    assert_eq!(stop.reason, StopReason::Billing);
    assert_eq!(stop.reset_at, None);

    let billing = jsonl(&[
        json!({"type":"user","promptId":"p-bill","sentAtMs":1_798_571_400_000u64,"message":{"role":"user","content":"work"}}),
        json!({"type":"assistant","error":"billing_error","isApiErrorMessage":true,"message":{"role":"assistant","content":[]}}),
    ]);
    let stop = parse(billing.as_slice(), &TurnSelector::Turn("p-bill".into())).unwrap();
    assert_eq!(stop.reason, StopReason::Billing);
    assert_eq!(stop.reset_at, None);

    // 6. Auth: sanitized Claude 2.1.357 transcript sample + additional auth error codes.
    let auth = jsonl(&[
        json!({"type":"user","promptId":"p-auth","uuid":"u-auth","timestamp":"2026-12-29T19:05:41.215Z","sentAtMs":1_798_571_141_193u64,"message":{"role":"user","content":"\nhi"}}),
        json!({"type":"assistant","uuid":"a-auth","timestamp":"2026-12-29T19:05:41.228Z","error":"authentication_failed","apiError":"no_credential","isApiErrorMessage":true,"message":{"role":"assistant","model":"<synthetic>","stop_reason":"stop_sequence","content":[{"type":"text","text":"Not logged in"}]}}),
    ]);
    let stop = parse(auth.as_slice(), &TurnSelector::Start(1_798_571_141)).unwrap();
    assert_eq!(stop.reason, StopReason::Auth);
    assert_eq!(stop.reset_at, None);

    for code in [
        "oauth_org_not_allowed",
        "account_on_hold",
        "cloud_credential_error",
    ] {
        let log = jsonl(&[
            json!({"type":"user","promptId":"p-a","sentAtMs":1_798_571_000_000u64,"message":{"role":"user","content":"x"}}),
            json!({"type":"assistant","error":code,"isApiErrorMessage":true,"message":{"role":"assistant","content":[]}}),
        ]);
        assert_eq!(
            parse(log.as_slice(), &TurnSelector::Turn("p-a".into()))
                .unwrap()
                .reason,
            StopReason::Auth,
            "code={code}"
        );
    }

    // 7. Network: api_retry with no_response followed by terminal unknown error.
    let net = jsonl(&[
        json!({"type":"user","promptId":"p-net","sentAtMs":1_798_571_500_000u64,"message":{"role":"user","content":"work"}}),
        json!({"type":"system","subtype":"api_retry","attempt":1,"error":"unknown","error_status":null,"no_response":{"waited_ms":30000,"retry_wait_ms":30000}}),
        json!({"type":"assistant","error":"unknown","isApiErrorMessage":true,"message":{"role":"assistant","content":[]}}),
    ]);
    let stop = parse(net.as_slice(), &TurnSelector::Turn("p-net".into())).unwrap();
    assert_eq!(stop.reason, StopReason::Network);
    assert_eq!(stop.reset_at, None);
}

#[test]
fn parses_result_records_for_status_codes_and_startup_failures() {
    for (record, expected) in [
        (
            json!({"type":"result","subtype":"success","is_error":true,"api_error_status":401,"user_message_uuid":"u1"}),
            StopReason::Auth,
        ),
        (
            json!({"type":"result","subtype":"success","is_error":true,"api_error_status":402,"user_message_uuid":"u1"}),
            StopReason::Billing,
        ),
        (
            json!({"type":"result","subtype":"success","is_error":true,"api_error_status":429,"user_message_uuid":"u1"}),
            StopReason::RateLimit,
        ),
        (
            json!({"type":"result","subtype":"error_during_execution","is_error":true,"startup_failure_reason":"gateway_signin_required","user_message_uuid":"u1"}),
            StopReason::Auth,
        ),
        (
            json!({"type":"result","subtype":"error_max_turns","is_error":true,"user_message_uuid":"u1"}),
            StopReason::Other,
        ),
    ] {
        let log = jsonl(&[
            json!({"type":"user","uuid":"u1","sentAtMs":1_798_571_000_000u64,"message":{"role":"user","content":"work"}}),
            record,
        ]);
        let stop = parse(log.as_slice(), &TurnSelector::Turn("u1".into())).unwrap();
        assert_eq!(stop.reason, expected);
    }
}

#[test]
fn intermediate_retries_warnings_prose_only_and_missing_fields_stay_unknown() {
    let retry_only = jsonl(&[
        json!({"type":"user","promptId":"p-mid","sentAtMs":1_798_571_000_000u64,"message":{"role":"user","content":"work"}}),
        json!({"type":"system","subtype":"api_retry","attempt":1,"error":"rate_limit","usage_limit":{"resets_at":1_798_580_000}}),
    ]);
    let stop = parse(retry_only.as_slice(), &TurnSelector::Turn("p-mid".into())).unwrap();
    assert_eq!(stop.reason, StopReason::Unknown);
    assert_eq!(stop.reset_at, None);

    let recovered = jsonl(&[
        json!({"type":"user","promptId":"p-ok","sentAtMs":1_798_571_000_000u64,"message":{"role":"user","content":"work"}}),
        json!({"type":"rate_limit_event","rate_limit_info":{"status":"rejected","resetsAt":1_798_580_000}}),
        json!({"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"done"}]}}),
    ]);
    let stop = parse(recovered.as_slice(), &TurnSelector::Turn("p-ok".into())).unwrap();
    assert_eq!(stop.reason, StopReason::Unknown);

    let warning_only = jsonl(&[
        json!({"type":"user","promptId":"p-warn","sentAtMs":1_798_571_000_000u64,"message":{"role":"user","content":"work"}}),
        json!({"type":"rate_limit_event","rate_limit_info":{"status":"allowed_warning","resetsAt":1_798_580_000}}),
    ]);
    let stop = parse(
        warning_only.as_slice(),
        &TurnSelector::Turn("p-warn".into()),
    )
    .unwrap();
    assert_eq!(stop.reason, StopReason::Unknown);

    let prose_only = jsonl(&[
        json!({"type":"user","promptId":"p-prose","sentAtMs":1_798_571_000_000u64,"message":{"role":"user","content":"work"}}),
        json!({"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"You've hit your limit · resets 5pm"}]}}),
    ]);
    let stop = parse(prose_only.as_slice(), &TurnSelector::Turn("p-prose".into())).unwrap();
    assert_eq!(stop.reason, StopReason::Unknown);

    let no_reset = jsonl(&[
        json!({"type":"user","promptId":"p-noreset","sentAtMs":1_798_571_000_000u64,"message":{"role":"user","content":"work"}}),
        json!({"type":"rate_limit_event","rate_limit_info":{"status":"rejected"}}),
    ]);
    let stop = parse(no_reset.as_slice(), &TurnSelector::Turn("p-noreset".into())).unwrap();
    assert_eq!(stop.reason, StopReason::Quota);
    assert_eq!(stop.reset_at, None);
}

// 会话记录里没有单独的 rate_limit_event，额度状态记在报错那条上。样例取自
// 2026-12-31 卡 ce93fb82 的会话，当时被答成临时限流，派工没有等额度。
#[test]
fn a_saved_limit_refusal_carries_its_own_quota_state() {
    let log = jsonl(&[
        json!({"type":"user","promptId":"p-1","timestamp":"2026-12-31T15:15:23.000Z","message":{"role":"user","content":"work"}}),
        json!({"type":"assistant","timestamp":"2026-12-31T15:15:25.055Z","error":"rate_limit","isApiErrorMessage":true,"apiError":"usage_limit_reached","apiErrorStatus":429,
            "quotaLimits":{"status":"rejected","resetsAt":1_798_738_800,"rateLimitType":"five_hour","overageStatus":"rejected","overageDisabledReason":"org_level_disabled","isUsingOverage":false},
            "message":{"role":"assistant","model":"<synthetic>","content":[{"type":"text","text":"You've hit your 5-hour limit · resets 5:40pm (UTC)"}]}}),
    ]);
    let stop = parse(log.as_slice(), &TurnSelector::Start(1_798_730_123)).unwrap();
    assert_eq!(stop.reason, StopReason::Quota);
    assert_eq!(stop.reset_at, Some(1_798_738_800));
}

#[test]
fn isolates_turns_rejects_ambiguous_start_and_ignores_sidechains() {
    let log = jsonl(&[
        json!({"type":"user","promptId":"p-1","sentAtMs":1_798_571_000_000u64,"message":{"role":"user","content":"first"}}),
        json!({"type":"assistant","error":"billing_error","isApiErrorMessage":true,"message":{"role":"assistant","content":[]}}),
        json!({"type":"user","promptId":"p-2","sentAtMs":1_798_571_003_000u64,"message":{"role":"user","content":"second"}}),
        json!({"type":"assistant","isSidechain":true,"error":"authentication_failed","isApiErrorMessage":true,"message":{"role":"assistant","content":[]}}),
        json!({"type":"user","toolUseResult":{"ok":true},"message":{"role":"user","content":[{"type":"tool_result","content":"ok"}]}}),
        json!({"type":"rate_limit_event","rate_limit_info":{"status":"rejected","resetsAt":1_798_580_000}}),
        json!({"type":"assistant","error":"rate_limit","isApiErrorMessage":true,"message":{"role":"assistant","content":[]}}),
        json!({"type":"user","promptId":"p-3","sentAtMs":1_798_571_100_000u64,"message":{"role":"user","content":"third"}}),
        json!({"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"all good"}]}}),
    ]);

    assert_eq!(
        parse(log.as_slice(), &TurnSelector::Turn("p-1".into()))
            .unwrap()
            .reason,
        StopReason::Billing
    );
    let p2 = parse(log.as_slice(), &TurnSelector::Turn("p-2".into())).unwrap();
    assert_eq!(p2.reason, StopReason::Quota);
    assert_eq!(p2.reset_at, Some(1_798_580_000));
    assert_eq!(
        parse(log.as_slice(), &TurnSelector::Turn("p-3".into()))
            .unwrap()
            .reason,
        StopReason::Unknown
    );
    assert_eq!(
        parse(log.as_slice(), &TurnSelector::Start(1_798_571_002))
            .unwrap()
            .reason,
        StopReason::Unknown
    );
    assert_eq!(
        parse(log.as_slice(), &TurnSelector::Start(1_798_571_100))
            .unwrap()
            .reason,
        StopReason::Unknown
    );
}

#[test]
fn query_reads_session_file_and_returns_unknown_for_missing_or_invalid_session() {
    let dir = tempdir().unwrap();
    let project = dir.path().join("projects/-tmp-demo");
    fs::create_dir_all(&project).unwrap();
    let session = "12345678-1234-1234-1234-123456789abc";
    fs::write(
        project.join(format!("{session}.jsonl")),
        jsonl(&[
            json!({"type":"user","promptId":"p-1","sentAtMs":1_798_571_000_000u64,"message":{"role":"user","content":"go"}}),
            json!({"type":"assistant","error":"billing_error","isApiErrorMessage":true,"message":{"role":"assistant","content":[]}}),
        ]),
    )
    .unwrap();

    let found = query_in(dir.path(), session, &TurnSelector::Start(1_798_571_000)).unwrap();
    assert_eq!(found.reason, StopReason::Billing);

    let missing = query_in(
        dir.path(),
        "87654321-4321-4321-4321-cba987654321",
        &TurnSelector::Start(1_798_571_000),
    )
    .unwrap();
    assert_eq!(missing.reason, StopReason::Unknown);

    let invalid = query_in(dir.path(), "../escape", &TurnSelector::Start(1_798_571_000)).unwrap();
    assert_eq!(invalid.reason, StopReason::Unknown);
}
