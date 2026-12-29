use super::*;
use serde_json::json;

const READ_AT: u64 = 1_798_571_000;

fn stream_lines(lines: &[Value]) -> Vec<u8> {
    let mut out = Vec::new();
    for line in lines {
        out.extend_from_slice(line.to_string().as_bytes());
        out.push(b'\n');
    }
    out
}

#[test]
fn parses_available_five_hour_and_seven_day_windows() {
    let raw = stream_lines(&[
        json!({"type":"system","subtype":"init","apiKeySource":"oauth","model":"claude-opus-5-6"}),
        json!({
            "type":"assistant",
            "usage_report":{
                "session":{"total_cost_usd":0.0},
                "rate_limits":{
                    "limits":[
                        {"kind":"session","group":"session","percent":25.5,"resets_at":"2026-12-30T05:00:00Z","severity":"normal","is_active":true},
                        {"kind":"weekly_all","group":"weekly","percent":40,"resets_at":"2027-01-05T08:00:00+08:00","severity":"normal","is_active":false}
                    ],
                    "extra_usage":{"is_enabled":false,"monthly_limit":null,"used_credits":null,"utilization":null}
                }
            }
        }),
    ]);
    let quota = parse(&raw, None, READ_AT);
    assert_eq!(quota.state, QuotaState::Available);
    assert!(quota.complete);
    assert_eq!(quota.source, "direct");
    assert_eq!(quota.reason, "ok");
    assert_eq!(quota.reset_at, None);
    assert_eq!(quota.read_at, READ_AT);
    assert_eq!(quota.windows.len(), 2);
    assert_eq!(quota.windows[0].duration_secs, FIVE_HOURS_SECS);
    assert_eq!(quota.windows[0].remaining_percent, Some(74.5));
    assert_eq!(quota.windows[0].reset_at, Some(1_798_606_800));
    assert_eq!(quota.windows[1].duration_secs, SEVEN_DAYS_SECS);
    assert_eq!(quota.windows[1].remaining_percent, Some(60.0));
    assert_eq!(quota.windows[1].reset_at, Some(1_799_107_200));
}

#[test]
fn exhausted_windows_use_latest_reset_time_and_handle_missing_reset() {
    let raw = stream_lines(&[json!({
        "type":"assistant",
        "usage_report":{
            "rate_limits":{
                "limits":[
                    {"kind":"session","group":"session","percent":100,"resets_at":"2026-12-30T05:00:00Z"},
                    {"kind":"weekly_all","group":"weekly","percent":100,"resets_at":"2027-01-05T00:00:00Z"}
                ]
            }
        }
    })]);
    let quota = parse(&raw, None, READ_AT);
    assert_eq!(quota.state, QuotaState::Exhausted);
    assert!(quota.complete);
    assert_eq!(quota.reason, "window_limit");
    assert_eq!(quota.reset_at, Some(1_799_107_200));

    let missing_reset = stream_lines(&[json!({
        "type":"assistant",
        "usage_report":{
            "rate_limits":{
                "limits":[
                    {"kind":"session","group":"session","percent":100,"resets_at":"2026-12-30T05:00:00Z"},
                    {"kind":"weekly_all","group":"weekly","percent":100,"resets_at":null}
                ]
            }
        }
    })]);
    let quota = parse(&missing_reset, None, READ_AT);
    assert_eq!(quota.state, QuotaState::Exhausted);
    assert!(quota.complete);
    assert_eq!(quota.reset_at, None);
}

#[test]
fn extra_usage_distinguishes_available_exhausted_and_unknown() {
    let make = |extra: Value| {
        stream_lines(&[json!({
            "type":"assistant",
            "usage_report":{
                "rate_limits":{
                    "limits":[
                        {"kind":"session","group":"session","percent":100,"resets_at":"2026-12-30T05:00:00Z"}
                    ],
                    "extra_usage": extra
                }
            }
        })])
    };

    let avail = parse(
        &make(
            json!({"is_enabled":true,"monthly_limit":5000,"used_credits":1200,"utilization":24.0}),
        ),
        None,
        READ_AT,
    );
    assert_eq!(avail.state, QuotaState::Available);
    assert_eq!(avail.reason, "extra_usage");
    assert_eq!(avail.reset_at, None);

    let exhausted = parse(
        &make(
            json!({"is_enabled":true,"monthly_limit":5000,"used_credits":5000,"utilization":100.0}),
        ),
        None,
        READ_AT,
    );
    assert_eq!(exhausted.state, QuotaState::Exhausted);
    assert!(exhausted.complete);
    assert_eq!(exhausted.reason, "extra_usage_exhausted");
    assert_eq!(exhausted.reset_at, Some(1_798_606_800));

    let uncapped_unknown = parse(
        &make(
            json!({"is_enabled":true,"monthly_limit":null,"used_credits":100,"utilization":null}),
        ),
        None,
        READ_AT,
    );
    assert_eq!(uncapped_unknown.state, QuotaState::Unknown);
    assert!(!uncapped_unknown.complete);
    assert_eq!(uncapped_unknown.reason, "extra_usage_unknown");
}

#[test]
fn scoped_model_limits_filter_by_requested_or_active_model() {
    let raw = stream_lines(&[
        json!({"type":"system","subtype":"init","apiKeySource":"oauth","model":"claude-sonnet-5-6"}),
        json!({
            "type":"assistant",
            "usage_report":{
                "rate_limits":{
                    "limits":[
                        {"kind":"session","group":"session","percent":10,"resets_at":"2026-12-30T05:00:00Z"},
                        {"kind":"weekly_scoped","group":"weekly","percent":100,"resets_at":"2027-01-05T00:00:00Z","scope":{"model":{"display_name":"Opus"}}}
                    ]
                }
            }
        }),
    ]);
    let sonnet = parse(&raw, Some("sonnet"), READ_AT);
    assert_eq!(sonnet.state, QuotaState::Available);
    assert!(sonnet.complete);
    assert_eq!(sonnet.windows.len(), 1);

    let opus = parse(&raw, Some("opus"), READ_AT);
    assert_eq!(opus.state, QuotaState::Exhausted);
    assert!(opus.complete);
    assert_eq!(opus.windows.len(), 2);
    assert_eq!(opus.reset_at, Some(1_799_107_200));

    let no_model_raw = stream_lines(&[json!({
        "type":"assistant",
        "usage_report":{
            "rate_limits":{
                "limits":[
                    {"kind":"session","group":"session","percent":10,"resets_at":"2026-12-30T05:00:00Z"},
                    {"kind":"weekly_scoped","group":"weekly","percent":100,"resets_at":"2027-01-05T00:00:00Z","scope":{"model":{"display_name":"Opus"}}}
                ]
            }
        }
    })]);
    let ambiguous = parse(&no_model_raw, None, READ_AT);
    assert_eq!(ambiguous.state, QuotaState::Unknown);
    assert!(!ambiguous.complete);
    assert_eq!(ambiguous.reason, "partial");
}

#[test]
fn missing_experimental_fields_degrade_to_unknown() {
    let not_logged_in = stream_lines(&[
        json!({"type":"system","subtype":"init","apiKeySource":"none","model":"claude-opus-5-6"}),
        json!({"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"Estimated cost: $0.0000"}]}}),
    ]);
    let q = parse(&not_logged_in, None, READ_AT);
    assert_eq!(q.state, QuotaState::Unknown);
    assert!(!q.complete);
    assert_eq!(q.reason, "not_logged_in");

    let api_key = stream_lines(&[
        json!({"type":"system","subtype":"init","apiKeySource":"ANTHROPIC_API_KEY"}),
        json!({"type":"assistant","message":{"role":"assistant","content":[]}}),
    ]);
    let q = parse(&api_key, None, READ_AT);
    assert_eq!(q.state, QuotaState::Unknown);
    assert_eq!(q.reason, "api_key_no_plan_quota");

    let oauth_missing = stream_lines(&[
        json!({"type":"system","subtype":"init","apiKeySource":"oauth"}),
        json!({"type":"assistant","message":{"role":"assistant","content":[]}}),
    ]);
    let q = parse(&oauth_missing, None, READ_AT);
    assert_eq!(q.state, QuotaState::Unknown);
    assert_eq!(q.reason, "usage_report_missing");

    let null_limits = stream_lines(&[json!({
        "type":"assistant",
        "usage_report":{"rate_limits":null}
    })]);
    let q = parse(&null_limits, None, READ_AT);
    assert_eq!(q.state, QuotaState::Unknown);
    assert_eq!(q.reason, "rate_limits_missing");

    let missing_percent = stream_lines(&[json!({
        "type":"assistant",
        "usage_report":{"rate_limits":{"limits":[{"kind":"session","resets_at":null}]}}
    })]);
    let q = parse(&missing_percent, None, READ_AT);
    assert_eq!(q.state, QuotaState::Unknown);
    assert!(!q.complete);
    assert_eq!(q.reason, "partial");

    let unknown_kind = stream_lines(&[json!({
        "type":"assistant",
        "usage_report":{"rate_limits":{"limits":[{"kind":"custom_future_meter","percent":10}]}}
    })]);
    let q = parse(&unknown_kind, None, READ_AT);
    assert_eq!(q.state, QuotaState::Unknown);
    assert!(!q.complete);
}

#[test]
fn parses_iso_timestamps_with_z_fractions_and_offsets() {
    assert_eq!(parse_iso_seconds("1970-01-01T00:00:00Z"), Some(0));
    assert_eq!(
        parse_iso_seconds("2026-12-30T05:00:00.999Z"),
        Some(1_798_606_800)
    );
    assert_eq!(
        parse_iso_seconds("2026-12-30T13:00:00+08:00"),
        Some(1_798_606_800)
    );
    assert_eq!(
        parse_iso_seconds("2026-12-30T00:00:00-05:00"),
        Some(1_798_606_800)
    );
    assert_eq!(parse_iso_seconds("not-a-time"), None);
}
