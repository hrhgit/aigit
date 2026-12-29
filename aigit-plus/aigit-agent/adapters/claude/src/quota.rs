//! Claude Code quota query via the official local `/usage` command.
//!
//! Runs `claude --print --verbose --input-format=stream-json --output-format=stream-json`
//! with `/usage` on stdin and parses the experimental `usage_report.rate_limits`
//! payload attached to the synthetic assistant message (`duration_api_ms: 0`,
//! zero model inference). Missing or unsupported fields degrade to `unknown`.

use aigit_host_kit::{
    launch::{LaunchError, native_program},
    quota::{Quota, QuotaState, QuotaWindow},
};
use serde_json::Value;
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

const USAGE_REQUEST: &[u8] =
    b"{\"type\":\"user\",\"message\":{\"role\":\"user\",\"content\":\"/usage\"}}\n";
const FIVE_HOURS_SECS: u64 = 5 * 3600;
const SEVEN_DAYS_SECS: u64 = 7 * 86_400;
const SOURCE_DIRECT: &str = "direct";

pub(super) fn query(model: Option<&str>) -> Result<Quota, LaunchError> {
    let program = native_program("claude")?;
    let mut command = Command::new(&program);
    command.args([
        "--print",
        "--verbose",
        "--input-format=stream-json",
        "--output-format=stream-json",
        "--no-session-persistence",
        "--strict-mcp-config",
        "--settings={\"disableAllHooks\":true}",
    ]);
    if let Some(model) = model {
        command.arg(format!("--model={model}"));
    }
    let out = aigit_plugin_kit::aigit::output_result(&mut command, Some(USAGE_REQUEST))
        .map_err(|error| LaunchError::new("quota_failed", error.message))?;
    if out.code != 0 {
        return Err(LaunchError::new(
            "quota_failed",
            format!("claude 查询额度退出码 {}", out.code),
        ));
    }
    Ok(parse(&out.stdout, model, now_secs()))
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

fn unknown(read_at: u64, reason: &str) -> Quota {
    Quota {
        state: QuotaState::Unknown,
        reset_at: None,
        read_at,
        source: SOURCE_DIRECT.into(),
        reason: reason.into(),
        windows: Vec::new(),
        complete: false,
    }
}

fn parse(stdout: &[u8], requested_model: Option<&str>, read_at: u64) -> Quota {
    let mut api_key_source: Option<String> = None;
    let mut init_model: Option<String> = None;
    let mut usage_report: Option<Value> = None;

    for line in stdout.split(|&byte| byte == b'\n') {
        let Ok(record) = serde_json::from_slice::<Value>(line) else {
            continue;
        };
        match record["type"].as_str() {
            Some("system") if record["subtype"] == "init" => {
                api_key_source = record["apiKeySource"].as_str().map(str::to_owned);
                init_model = record["model"].as_str().map(str::to_owned);
            }
            Some("assistant") => {
                if let Some(report) = record.get("usage_report").filter(|v| v.is_object()) {
                    usage_report = Some(report.clone());
                }
            }
            _ => {}
        }
    }

    let Some(report) = usage_report else {
        let reason = match api_key_source.as_deref() {
            Some("none") => "not_logged_in",
            Some("ANTHROPIC_API_KEY" | "apiKeyHelper" | "/login managed key") => {
                "api_key_no_plan_quota"
            }
            _ => "usage_report_missing",
        };
        return unknown(read_at, reason);
    };
    parse_usage_report(&report, requested_model.or(init_model.as_deref()), read_at)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ExtraUsage {
    Disabled,
    Available,
    Exhausted,
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ScopeMatch {
    Applicable,
    Excluded,
    Uncertain,
}

fn parse_usage_report(report: &Value, effective_model: Option<&str>, read_at: u64) -> Quota {
    let Some(rate_limits) = report.get("rate_limits").and_then(Value::as_object) else {
        return unknown(read_at, "rate_limits_missing");
    };
    let Some(limits) = rate_limits
        .get("limits")
        .and_then(Value::as_array)
        .filter(|rows| !rows.is_empty())
    else {
        return unknown(read_at, "rate_limits_missing");
    };

    let extra = classify_extra_usage(rate_limits.get("extra_usage"));
    let mut windows = Vec::new();
    let mut has_unrecognized = false;
    let mut has_incomplete_window = false;
    let mut uncertain_scope = false;

    for row in limits {
        let Some(duration_secs) = duration_for_kind(row["kind"].as_str()) else {
            has_unrecognized = true;
            continue;
        };
        let remaining_percent = row
            .get("percent")
            .and_then(Value::as_f64)
            .filter(|p| p.is_finite() && *p >= 0.0)
            .map(|p| (100.0 - p).clamp(0.0, 100.0));
        match match_scope(row.get("scope"), effective_model) {
            ScopeMatch::Applicable => {}
            ScopeMatch::Excluded => continue,
            ScopeMatch::Uncertain => {
                if remaining_percent.is_none_or(|r| r <= 0.0) {
                    uncertain_scope = true;
                }
                continue;
            }
        }
        if remaining_percent.is_none() {
            has_incomplete_window = true;
        }
        windows.push(QuotaWindow {
            duration_secs,
            remaining_percent,
            reset_at: parse_timestamp(row.get("resets_at")),
        });
    }

    if windows.is_empty() {
        let reason = if uncertain_scope || has_unrecognized {
            "partial"
        } else {
            "no_known_windows"
        };
        return unknown(read_at, reason);
    }

    let blocking: Vec<&QuotaWindow> = windows
        .iter()
        .filter(|w| w.remaining_percent.is_some_and(|r| r <= 0.0))
        .collect();
    let all_clear = !has_unrecognized && !has_incomplete_window && !uncertain_scope;

    if !blocking.is_empty() {
        return match extra {
            ExtraUsage::Available => Quota {
                state: QuotaState::Available,
                reset_at: None,
                read_at,
                source: SOURCE_DIRECT.into(),
                reason: "extra_usage".into(),
                windows,
                complete: all_clear,
            },
            ExtraUsage::Unknown => Quota {
                state: QuotaState::Unknown,
                reset_at: None,
                read_at,
                source: SOURCE_DIRECT.into(),
                reason: "extra_usage_unknown".into(),
                windows,
                complete: false,
            },
            ExtraUsage::Disabled | ExtraUsage::Exhausted => {
                let reset_at = if blocking.iter().all(|w| w.reset_at.is_some()) {
                    blocking.iter().filter_map(|w| w.reset_at).max()
                } else {
                    None
                };
                let reason = if extra == ExtraUsage::Exhausted {
                    "extra_usage_exhausted"
                } else {
                    "window_limit"
                };
                Quota {
                    state: QuotaState::Exhausted,
                    reset_at,
                    read_at,
                    source: SOURCE_DIRECT.into(),
                    reason: reason.into(),
                    windows,
                    complete: true,
                }
            }
        };
    }

    if !all_clear {
        return Quota {
            state: QuotaState::Unknown,
            reset_at: None,
            read_at,
            source: SOURCE_DIRECT.into(),
            reason: "partial".into(),
            windows,
            complete: false,
        };
    }

    Quota {
        state: QuotaState::Available,
        reset_at: None,
        read_at,
        source: SOURCE_DIRECT.into(),
        reason: "ok".into(),
        windows,
        complete: true,
    }
}

fn duration_for_kind(kind: Option<&str>) -> Option<u64> {
    match kind? {
        "session" | "five_hour" => Some(FIVE_HOURS_SECS),
        "weekly_all" | "weekly_scoped" | "seven_day" => Some(SEVEN_DAYS_SECS),
        _ => None,
    }
}

fn classify_extra_usage(value: Option<&Value>) -> ExtraUsage {
    let Some(extra) = value.and_then(Value::as_object) else {
        return ExtraUsage::Disabled;
    };
    if extra.get("is_enabled").and_then(Value::as_bool) != Some(true) {
        return ExtraUsage::Disabled;
    }
    if let Some(util) = extra
        .get("utilization")
        .and_then(Value::as_f64)
        .filter(|u| u.is_finite() && *u >= 0.0)
    {
        return if util >= 100.0 {
            ExtraUsage::Exhausted
        } else {
            ExtraUsage::Available
        };
    }
    if let (Some(limit), Some(used)) = (
        extra
            .get("monthly_limit")
            .and_then(Value::as_f64)
            .filter(|v| v.is_finite() && *v >= 0.0),
        extra
            .get("used_credits")
            .and_then(Value::as_f64)
            .filter(|v| v.is_finite() && *v >= 0.0),
    ) {
        return if used >= limit {
            ExtraUsage::Exhausted
        } else {
            ExtraUsage::Available
        };
    }
    ExtraUsage::Unknown
}

fn match_scope(scope: Option<&Value>, effective_model: Option<&str>) -> ScopeMatch {
    let Some(scope) = scope.and_then(Value::as_object) else {
        return ScopeMatch::Applicable;
    };
    if scope.get("surface").is_some_and(|v| !v.is_null()) {
        return ScopeMatch::Uncertain;
    }
    let Some(model_obj) = scope.get("model").filter(|v| !v.is_null()) else {
        return ScopeMatch::Applicable;
    };
    let Some(scope_family) = model_obj
        .get("display_name")
        .and_then(Value::as_str)
        .and_then(model_family)
    else {
        return ScopeMatch::Uncertain;
    };
    let Some(active_family) = effective_model.and_then(model_family) else {
        return ScopeMatch::Uncertain;
    };
    if scope_family == active_family {
        ScopeMatch::Applicable
    } else {
        ScopeMatch::Excluded
    }
}

fn model_family(name: &str) -> Option<&'static str> {
    let lower = name.to_ascii_lowercase();
    ["opus", "sonnet", "haiku"].into_iter().find(|&family| {
        lower
            .split(|c: char| !c.is_ascii_alphanumeric())
            .any(|token| token == family)
    })
}

/// Parses either Unix seconds or an ISO 8601 timestamp (`Z` or `±HH:MM` / `±HHMM`).
pub(super) fn parse_timestamp(value: Option<&Value>) -> Option<u64> {
    let value = value?;
    if let Some(secs) = value.as_u64() {
        return Some(secs);
    }
    value.as_str().and_then(parse_iso_seconds)
}

pub(super) fn parse_iso_seconds(text: &str) -> Option<u64> {
    let bytes = text.as_bytes();
    if bytes.len() < 20
        || bytes[4] != b'-'
        || bytes[7] != b'-'
        || bytes[13] != b':'
        || bytes[16] != b':'
    {
        return None;
    }
    if !matches!(bytes[10], b'T' | b't' | b' ') {
        return None;
    }
    let part = |range: std::ops::Range<usize>| text.get(range)?.parse::<i64>().ok();
    let (year, month, day) = (part(0..4)?, part(5..7)?, part(8..10)?);
    let (hour, minute, second) = (part(11..13)?, part(14..16)?, part(17..19)?);
    if !(1..=12).contains(&month)
        || !(1..=31).contains(&day)
        || !(0..=23).contains(&hour)
        || !(0..=59).contains(&minute)
        || !(0..=60).contains(&second)
    {
        return None;
    }
    let mut rest = text.get(19..)?;
    if let Some(after_dot) = rest.strip_prefix('.') {
        let digits = after_dot.bytes().take_while(u8::is_ascii_digit).count();
        if digits == 0 {
            return None;
        }
        rest = after_dot.get(digits..)?;
    }
    let offset_secs: i64 = if matches!(rest, "Z" | "z") {
        0
    } else {
        let (sign, tz) = match rest.as_bytes().first() {
            Some(b'+') => (1i64, &rest[1..]),
            Some(b'-') => (-1i64, &rest[1..]),
            _ => return None,
        };
        let (tz_h, tz_m) = match tz.len() {
            5 if tz.as_bytes()[2] == b':' => {
                (tz[0..2].parse::<i64>().ok()?, tz[3..5].parse::<i64>().ok()?)
            }
            4 => (tz[0..2].parse::<i64>().ok()?, tz[2..4].parse::<i64>().ok()?),
            _ => return None,
        };
        if !(0..=23).contains(&tz_h) || !(0..=59).contains(&tz_m) {
            return None;
        }
        sign * (tz_h * 3600 + tz_m * 60)
    };
    let y = if month <= 2 { year - 1 } else { year };
    let day_of_year = (153 * ((month + 9) % 12) + 2) / 5 + day - 1;
    let days =
        365 * y + y.div_euclid(4) - y.div_euclid(100) + y.div_euclid(400) + day_of_year - 719_468;
    let utc = days * 86_400 + hour * 3600 + minute * 60 + second - offset_secs;
    u64::try_from(utc).ok()
}

#[cfg(test)]
mod tests;
