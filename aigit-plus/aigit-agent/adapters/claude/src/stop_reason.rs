//! Reads structured turn stop reasons from Claude Code's session JSONL log.
//!
//! Only structured fields are inspected (never prose error text):
//! - `rate_limit_event.rate_limit_info` (`status: "rejected"`, `errorCode`, `resetsAt`)
//! - the same fields under `quotaLimits` on an `assistant` error, as saved in session files
//! - `assistant` error fields (`error`, `apiError`/`api_error`, `isApiErrorMessage`)
//! - `system/api_retry` supporting context (`usage_limit.resets_at`, `no_response`, `error`)
//!   only when followed by a terminal error in the same turn
//! - `result` fields (`subtype`, `is_error`, `api_error_status`, `terminal_reason`,
//!   `startup_failure_reason`) when present in a stream-json record.

use super::quota::parse_timestamp;
use super::recent;
use aigit_host_kit::{
    launch::{LaunchError, is_session_uuid},
    quota::{StopReason, TurnSelector, TurnStop},
    recent::unreadable,
};
use serde_json::Value;
use std::fs::File;
use std::io::{BufRead, BufReader, Read};

/// Maximum skew between `aigit agent turns` start seconds and Claude's recorded turn start.
const START_TOLERANCE_SECS: u64 = 5;

pub(super) fn query(session: &str, selector: &TurnSelector) -> Result<TurnStop, LaunchError> {
    let config_dir = super::config_dir()
        .ok_or_else(|| LaunchError::new("config_unavailable", "找不到 Claude Code 配置目录"))?;
    query_in(&config_dir, session, selector)
}

fn query_in(
    config_dir: &std::path::Path,
    session: &str,
    selector: &TurnSelector,
) -> Result<TurnStop, LaunchError> {
    if !is_session_uuid(session) {
        return Ok(unknown());
    }
    let Some(path) = recent::find_session_file(config_dir, session) else {
        return Ok(unknown());
    };
    let file = match File::open(&path) {
        Ok(file) => file,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(unknown()),
        Err(err) => return Err(unreadable(err)),
    };
    parse(file, selector)
}

fn unknown() -> TurnStop {
    TurnStop {
        reason: StopReason::Unknown,
        reset_at: None,
    }
}

#[derive(Debug, Clone)]
enum PendingRateLimit {
    Rejected { reset_at: Option<u64> },
    CreditsRequired,
}

#[derive(Debug, Default, Clone)]
struct RetryContext {
    usage_limit_reset: Option<u64>,
    no_response: bool,
    error: Option<String>,
}

#[derive(Debug, Default)]
struct TurnRecord {
    has_user_start: bool,
    ids: Vec<String>,
    start_secs: Option<u64>,
    end_secs: Option<u64>,
    pending_rate_limit: Option<PendingRateLimit>,
    last_retry: Option<RetryContext>,
    terminal: Option<TurnStop>,
}

impl TurnRecord {
    fn record_time(&mut self, ts: Option<u64>) {
        let Some(ts) = ts else { return };
        self.start_secs = Some(self.start_secs.map_or(ts, |prev| prev.min(ts)));
        self.end_secs = Some(self.end_secs.map_or(ts, |prev| prev.max(ts)));
    }

    fn push_id(&mut self, value: Option<&Value>) {
        let Some(id) = value
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
        else {
            return;
        };
        if !self.ids.iter().any(|existing| existing == id) {
            self.ids.push(id.to_owned());
        }
    }

    fn matches_start(&self, target: u64) -> bool {
        let Some(start) = self.start_secs else {
            return false;
        };
        if start.abs_diff(target) <= START_TOLERANCE_SECS {
            return true;
        }
        self.end_secs
            .is_some_and(|end| start <= target && target <= end)
    }

    fn clear_failure(&mut self) {
        self.pending_rate_limit = None;
        self.last_retry = None;
        self.terminal = None;
    }
}

fn parse(input: impl Read, selector: &TurnSelector) -> Result<TurnStop, LaunchError> {
    let mut reader = BufReader::new(input);
    let mut line = Vec::new();
    let mut turns: Vec<TurnRecord> = Vec::new();

    while reader.read_until(b'\n', &mut line).map_err(unreadable)? != 0 {
        if let Ok(record) = serde_json::from_slice::<Value>(&line)
            && record.is_object()
            && !is_sidechain(&record)
        {
            ingest(&mut turns, &record);
        }
        line.clear();
    }

    Ok(select_turn_index(&turns, selector)
        .and_then(|idx| turns.swap_remove(idx).terminal)
        .unwrap_or_else(unknown))
}

fn is_sidechain(record: &Value) -> bool {
    record["isSidechain"] == true
        || record.get("agent_id").is_some_and(|v| !v.is_null())
        || record
            .get("parent_tool_use_id")
            .is_some_and(|v| !v.is_null())
}

fn is_user_turn_start(record: &Value) -> bool {
    if record["type"] != "user" || record["isMeta"] == true || record["isSynthetic"] == true {
        return false;
    }
    if record
        .get("toolUseResult")
        .or_else(|| record.get("tool_use_result"))
        .is_some_and(|v| !v.is_null())
    {
        return false;
    }
    let content = &record["message"]["content"];
    if content.is_string() {
        return true;
    }
    content
        .as_array()
        .is_some_and(|parts| !parts.is_empty() && parts.iter().any(|p| p["type"] != "tool_result"))
}

fn record_timestamp(record: &Value) -> Option<u64> {
    record
        .get("sentAtMs")
        .and_then(Value::as_u64)
        .map(|ms| ms / 1000)
        .or_else(|| parse_timestamp(record.get("timestamp")))
        .or_else(|| parse_timestamp(record.get("written_at")))
}

fn ingest(turns: &mut Vec<TurnRecord>, record: &Value) {
    if is_user_turn_start(record) {
        let mut turn = TurnRecord {
            has_user_start: true,
            ..TurnRecord::default()
        };
        turn.push_id(record.get("promptId"));
        turn.push_id(record.get("turnPromptId"));
        turn.push_id(record.get("uuid"));
        turn.record_time(record_timestamp(record));
        turns.push(turn);
        return;
    }

    if turns.is_empty() {
        turns.push(TurnRecord::default());
    }
    let turn = turns.last_mut().expect("non-empty turns");
    turn.record_time(record_timestamp(record));
    turn.push_id(record.get("user_message_uuid"));
    if let Some(uuids) = record.get("user_message_uuids").and_then(Value::as_array) {
        for uuid in uuids {
            turn.push_id(Some(uuid));
        }
    }

    match record["type"].as_str() {
        Some("rate_limit_event") => ingest_rate_limit(turn, &record["rate_limit_info"]),
        Some("system") if record["subtype"] == "api_retry" => ingest_api_retry(turn, record),
        Some("assistant") => ingest_assistant(turn, record),
        Some("result") => ingest_result(turn, record),
        _ => {}
    }
}

fn ingest_rate_limit(turn: &mut TurnRecord, info: &Value) {
    let Some(info) = info.as_object() else {
        return;
    };
    if info.get("status").and_then(Value::as_str) != Some("rejected") {
        return;
    }
    let error_code = info
        .get("errorCode")
        .or_else(|| info.get("error_code"))
        .and_then(Value::as_str);
    if error_code == Some("credits_required") {
        turn.pending_rate_limit = Some(PendingRateLimit::CreditsRequired);
        turn.terminal = Some(TurnStop {
            reason: StopReason::Billing,
            reset_at: None,
        });
        return;
    }
    let reset_at = parse_timestamp(info.get("resetsAt").or_else(|| info.get("resets_at")));
    turn.pending_rate_limit = Some(PendingRateLimit::Rejected { reset_at });
    turn.terminal = Some(TurnStop {
        reason: StopReason::Quota,
        reset_at,
    });
}

fn ingest_api_retry(turn: &mut TurnRecord, record: &Value) {
    let usage_limit_reset = record
        .get("usage_limit")
        .and_then(Value::as_object)
        .and_then(|ul| parse_timestamp(ul.get("resets_at").or_else(|| ul.get("resetsAt"))));
    let no_response = record.get("no_response").is_some_and(Value::is_object)
        || (record.get("error_status").is_some() && record["error_status"].is_null());
    let error = record["error"].as_str().map(str::to_owned);
    // Intermediate retries alone never establish a terminal stop reason.
    turn.last_retry = Some(RetryContext {
        usage_limit_reset,
        no_response,
        error,
    });
}

fn ingest_assistant(turn: &mut TurnRecord, record: &Value) {
    let error = record["error"].as_str();
    let api_error = record["apiError"]
        .as_str()
        .or_else(|| record["api_error"].as_str());
    let is_api_error =
        record["isApiErrorMessage"] == true || record["is_api_error_message"] == true;
    if error.is_none() && api_error.is_none() && !is_api_error {
        if record["aborted"] != true {
            turn.clear_failure();
        }
        return;
    }
    ingest_rate_limit(turn, &record["quotaLimits"]);
    let stop = classify_assistant_error(
        error,
        api_error,
        turn.pending_rate_limit.as_ref(),
        turn.last_retry.as_ref(),
    );
    turn.terminal = Some(stop);
}

fn classify_assistant_error(
    error: Option<&str>,
    api_error: Option<&str>,
    rate_limit: Option<&PendingRateLimit>,
    retry: Option<&RetryContext>,
) -> TurnStop {
    match error {
        Some(
            "authentication_failed"
            | "oauth_org_not_allowed"
            | "account_on_hold"
            | "cloud_credential_error",
        ) => TurnStop {
            reason: StopReason::Auth,
            reset_at: None,
        },
        Some("billing_error") => TurnStop {
            reason: StopReason::Billing,
            reset_at: None,
        },
        Some("rate_limit") => match rate_limit {
            Some(PendingRateLimit::CreditsRequired) => TurnStop {
                reason: StopReason::Billing,
                reset_at: None,
            },
            Some(PendingRateLimit::Rejected { reset_at }) => TurnStop {
                reason: StopReason::Quota,
                reset_at: *reset_at,
            },
            None => match retry.and_then(|r| r.usage_limit_reset) {
                Some(reset_at) => TurnStop {
                    reason: StopReason::Quota,
                    reset_at: Some(reset_at),
                },
                None => TurnStop {
                    reason: StopReason::RateLimit,
                    reset_at: None,
                },
            },
        },
        Some("overloaded") => TurnStop {
            reason: StopReason::RateLimit,
            reset_at: None,
        },
        Some("server_error") => {
            if retry.and_then(|r| r.error.as_deref()) == Some("overloaded") {
                TurnStop {
                    reason: StopReason::RateLimit,
                    reset_at: None,
                }
            } else if retry.is_some_and(|r| r.no_response) {
                TurnStop {
                    reason: StopReason::Network,
                    reset_at: None,
                }
            } else {
                TurnStop {
                    reason: StopReason::Other,
                    reset_at: None,
                }
            }
        }
        Some("invalid_request" | "model_not_found" | "max_output_tokens") => TurnStop {
            reason: StopReason::Other,
            reset_at: None,
        },
        Some("unknown") | None => {
            if api_error == Some("no_credential") {
                TurnStop {
                    reason: StopReason::Auth,
                    reset_at: None,
                }
            } else if retry.is_some_and(|r| r.no_response) {
                TurnStop {
                    reason: StopReason::Network,
                    reset_at: None,
                }
            } else {
                unknown()
            }
        }
        _ => unknown(),
    }
}

fn ingest_result(turn: &mut TurnRecord, record: &Value) {
    let subtype = record["subtype"].as_str();
    let is_error = record["is_error"] == true;
    if !is_error && subtype == Some("success") {
        turn.clear_failure();
        return;
    }
    if !is_error && subtype.is_none() {
        return;
    }
    if turn
        .terminal
        .as_ref()
        .is_some_and(|stop| stop.reason != StopReason::Unknown)
    {
        return;
    }
    turn.terminal = Some(classify_result_error(
        record,
        turn.pending_rate_limit.as_ref(),
        turn.last_retry.as_ref(),
    ));
}

fn classify_result_error(
    record: &Value,
    rate_limit: Option<&PendingRateLimit>,
    retry: Option<&RetryContext>,
) -> TurnStop {
    if let Some(reason) = record["startup_failure_reason"].as_str() {
        return TurnStop {
            reason: classify_startup_failure(reason),
            reset_at: None,
        };
    }
    if record["api_error"].as_str() == Some("no_credential") {
        return TurnStop {
            reason: StopReason::Auth,
            reset_at: None,
        };
    }
    if let Some(status) = record["api_error_status"].as_u64() {
        return match status {
            401 | 403 => TurnStop {
                reason: StopReason::Auth,
                reset_at: None,
            },
            402 => TurnStop {
                reason: StopReason::Billing,
                reset_at: None,
            },
            429 => match rate_limit {
                Some(PendingRateLimit::CreditsRequired) => TurnStop {
                    reason: StopReason::Billing,
                    reset_at: None,
                },
                Some(PendingRateLimit::Rejected { reset_at }) => TurnStop {
                    reason: StopReason::Quota,
                    reset_at: *reset_at,
                },
                None => match retry.and_then(|r| r.usage_limit_reset) {
                    Some(reset_at) => TurnStop {
                        reason: StopReason::Quota,
                        reset_at: Some(reset_at),
                    },
                    None => TurnStop {
                        reason: StopReason::RateLimit,
                        reset_at: None,
                    },
                },
            },
            529 => TurnStop {
                reason: StopReason::RateLimit,
                reset_at: None,
            },
            _ => TurnStop {
                reason: StopReason::Other,
                reset_at: None,
            },
        };
    }
    if retry.is_some_and(|r| r.no_response) {
        return TurnStop {
            reason: StopReason::Network,
            reset_at: None,
        };
    }
    if matches!(
        record["subtype"].as_str(),
        Some("error_max_turns" | "error_max_budget_usd" | "error_max_structured_output_retries")
    ) {
        return TurnStop {
            reason: StopReason::Other,
            reset_at: None,
        };
    }
    match record["terminal_reason"].as_str() {
        Some(
            "max_turns"
            | "aborted_streaming"
            | "aborted_tools"
            | "hook_stopped"
            | "stop_hook_prevented"
            | "blocking_limit"
            | "rapid_refill_breaker"
            | "prompt_too_long"
            | "image_error"
            | "model_error"
            | "malformed_tool_use_exhausted"
            | "budget_exhausted"
            | "structured_output_retry_exhausted"
            | "turn_setup_failed",
        ) => TurnStop {
            reason: StopReason::Other,
            reset_at: None,
        },
        _ => unknown(),
    }
}

fn classify_startup_failure(code: &str) -> StopReason {
    match code {
        "org_pin_api_key_conflict"
        | "org_verify_failed"
        | "org_pin_mismatch"
        | "gateway_signin_required"
        | "gateway_access_denied"
        | "org_config_refused" => StopReason::Auth,
        _ => StopReason::Other,
    }
}

fn select_turn_index(turns: &[TurnRecord], selector: &TurnSelector) -> Option<usize> {
    match selector {
        TurnSelector::Turn(id) => {
            let mut matches = turns
                .iter()
                .enumerate()
                .filter(|(_, turn)| turn.ids.iter().any(|candidate| candidate == id))
                .map(|(idx, _)| idx);
            let first = matches.next()?;
            matches.next().is_none().then_some(first)
        }
        TurnSelector::Start(start_secs) => {
            let has_user_turns = turns.iter().any(|t| t.has_user_start);
            let mut matches = turns
                .iter()
                .enumerate()
                .filter(|(_, t)| !has_user_turns || t.has_user_start)
                .filter(|(_, t)| t.matches_start(*start_secs))
                .map(|(idx, _)| idx);
            let first = matches.next()?;
            matches.next().is_none().then_some(first)
        }
    }
}

#[cfg(test)]
mod tests;
