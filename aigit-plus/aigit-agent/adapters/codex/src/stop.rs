//! Only a final event from the selected turn can explain a stop.
use aigit_host_kit::{
    quota::{StopReason, TurnSelector, TurnStop},
    recent::seconds,
};
use serde_json::Value;
use std::io::{BufRead, BufReader};

pub(super) fn read(session: &str, selector: &TurnSelector) -> TurnStop {
    super::recent::open(session)
        .ok()
        .and_then(|file| scan(BufReader::new(file), selector))
        .unwrap_or(TurnStop {
            reason: StopReason::Unknown,
            reset_at: None,
        })
}

fn scan(log: impl BufRead, selector: &TurnSelector) -> Option<TurnStop> {
    let mut selected = match selector {
        TurnSelector::Turn(id) => Some(id.clone()),
        TurnSelector::Start(_) => None,
    };
    let mut result = None;
    for line in log.lines() {
        let record: Value = serde_json::from_str(&line.ok()?).ok()?;
        let event = &record["payload"];
        if record["type"] != "event_msg" {
            continue;
        }
        let kind = event["type"].as_str();
        if !matches!(
            kind,
            Some("task_started" | "task_complete" | "turn_aborted")
        ) {
            continue;
        }
        let id = event["turn_id"].as_str().filter(|s| !s.is_empty());
        if let TurnSelector::Start(start) = selector {
            let at = event["started_at"].as_u64().or_else(|| {
                if kind != Some("task_started") {
                    return None;
                }
                seconds(&record["timestamp"])?.try_into().ok()
            });
            if at == Some(*start) {
                let id = id?;
                if selected.as_deref().is_some_and(|other| other != id) {
                    return None;
                }
                selected = Some(id.to_owned());
            }
        }
        if id.is_some() && id == selected.as_deref() {
            result = if kind == Some("task_complete") {
                classify(&event["error"])
            } else {
                None
            };
        }
    }
    result
}

fn classify(error: &Value) -> Option<TurnStop> {
    let info = error
        .get("codex_error_info")
        .or_else(|| error.get("codexErrorInfo"))?;
    let code = if let Some(obj) = info.as_object() {
        if obj.len() != 1 {
            return None;
        }
        obj.keys().next()?.as_str()
    } else {
        info.as_str()?
    };
    let reason = match code {
        "usage_limit_exceeded" | "usageLimitExceeded" => StopReason::Quota,
        "rate_limit_exceeded" | "rateLimitExceeded" => StopReason::RateLimit,
        "http_connection_failed"
        | "httpConnectionFailed"
        | "response_stream_connection_failed"
        | "responseStreamConnectionFailed"
        | "response_stream_disconnected"
        | "responseStreamDisconnected" => StopReason::Network,
        "api_key_spend_limit_exceeded"
        | "apiKeySpendLimitExceeded"
        | "project_spend_limit_exceeded"
        | "projectSpendLimitExceeded"
        | "organization_spend_limit_exceeded"
        | "organizationSpendLimitExceeded"
        | "gateway_spend_limit_exceeded"
        | "gatewaySpendLimitExceeded" => StopReason::Billing,
        "unauthorized" => StopReason::Auth,
        "" | "unknown" => return None,
        _ => StopReason::Other,
    };
    let reset_at = error["resets_at"]
        .as_u64()
        .or_else(|| error["resetsAt"].as_u64());
    Some(TurnStop { reason, reset_at })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn uses_only_the_requested_final_event() {
        let log = r#"{"type":"event_msg","payload":{"type":"task_started","turn_id":"a","started_at":1}}
{"type":"event_msg","payload":{"type":"task_complete","turn_id":"a","error":{"codex_error_info":"usage_limit_exceeded","resets_at":20}}}
{"type":"event_msg","payload":{"type":"task_started","turn_id":"b","started_at":2}}
{"type":"event_msg","payload":{"type":"error","turn_id":"b","error":{"codex_error_info":"usage_limit_exceeded"}}}
{"type":"event_msg","payload":{"type":"task_complete","turn_id":"b","started_at":2,"error":{"message":"usage_limit_exceeded","status":429}}}
{"type":"event_msg","payload":{"type":"task_complete","turn_id":"c","started_at":2,"error":{"codexErrorInfo":"rateLimitExceeded"}}}"#;
        let query = |s| scan(log.as_bytes(), &s);
        let stop = query(TurnSelector::Start(1)).unwrap();
        assert_eq!(stop.reason, StopReason::Quota);
        assert_eq!(stop.reset_at, Some(20));
        assert!(query(TurnSelector::Start(2)).is_none());
        assert!(query(TurnSelector::Turn("b".into())).is_none());
        assert_eq!(
            query(TurnSelector::Turn("c".into())).unwrap().reason,
            StopReason::RateLimit
        );
        assert!(query(TurnSelector::Start(3)).is_none());
    }
    #[test]
    fn distinguishes_connection_spending_and_auth() {
        for (code, reason) in [
            (
                json!({"response_stream_disconnected":{"http_status_code":null}}),
                StopReason::Network,
            ),
            (json!("project_spend_limit_exceeded"), StopReason::Billing),
            (json!("unauthorized"), StopReason::Auth),
            (json!("context_window_exceeded"), StopReason::Other),
        ] {
            assert_eq!(
                classify(&json!({"codex_error_info":code})).unwrap().reason,
                reason
            );
        }
    }
}
