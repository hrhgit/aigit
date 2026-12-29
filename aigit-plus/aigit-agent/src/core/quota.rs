//! Read-only queries on the machine running the host.
use crate::extension;
use aigit_host_kit::launch::LaunchError;
use aigit_host_kit::quota::{StopReason, TurnSelector};
use serde_json::{Value, json};
use std::path::Path;

pub const QUOTA_USAGE: &str = "用法：aigit agent quota <宿主名> [--model <模型>] [--json]";
pub const STOP_REASON_USAGE: &str = "用法：aigit agent stop-reason <宿主名> <会话号> (--turn <回合号> | --start <Unix 秒>) [--json]";

pub(super) fn command(cwd: &Path, name: &str, args: &[String]) -> Value {
    let args: Vec<_> = args
        .iter()
        .map(String::as_str)
        .filter(|s| *s != "--json")
        .collect();
    let usage = if name == "quota" {
        QUOTA_USAGE
    } else {
        STOP_REASON_USAGE
    };
    let invalid = || json!({"ok":false,"error":"usage","message":usage});
    if args.iter().any(|s| s.trim().is_empty()) {
        return invalid();
    }
    let [id, rest @ ..] = args.as_slice() else {
        return invalid();
    };
    if id.starts_with('-') {
        return invalid();
    }
    let result = match (name, rest) {
        ("quota", []) => quota(cwd, id, None),
        ("quota", ["--model", model]) if !model.starts_with('-') => {
            quota(cwd, id, Some(model.to_string()))
        }
        ("stop-reason", [session, "--turn", turn])
            if !session.starts_with('-') && !turn.starts_with('-') =>
        {
            stop_reason(cwd, id, session, TurnSelector::Turn(turn.to_string()))
        }
        ("stop-reason", [session, "--start", start]) if !session.starts_with('-') => {
            let Ok(at) = start.parse() else {
                return invalid();
            };
            stop_reason(cwd, id, session, TurnSelector::Start(at))
        }
        _ => return invalid(),
    };
    match result {
        Ok(mut value) => {
            value["ok"] = json!(true);
            value["agent"] = json!(id);
            value
        }
        // Neither adapter diagnostics nor host stderr belong in query output.
        Err(error) => {
            json!({"ok":false,"error":error.code,"message":format!("宿主查询失败（{}）",error.code)})
        }
    }
}

fn quota(cwd: &Path, id: &str, model: Option<String>) -> Result<Value, LaunchError> {
    let Some(snapshot) = extension::quota(cwd, id, model)? else {
        return Ok(json!({"supported":false,"state":"unknown","reset_at":null,
            "read_at":super::run::now(),"source":"none","reason":"unsupported","windows":[],"complete":false}));
    };
    let mut value = json!(snapshot);
    value["supported"] = json!(true);
    Ok(value)
}

fn stop_reason(
    cwd: &Path,
    id: &str,
    session: &str,
    selector: TurnSelector,
) -> Result<Value, LaunchError> {
    let stop = extension::stop_reason(cwd, id, session, selector)?;
    let supported = stop.is_some();
    let reset_at = stop.as_ref().and_then(|s| s.reset_at);
    let reason = stop.map_or(StopReason::Unknown, |s| s.reason);
    let state = if reason == StopReason::Unknown {
        "unknown"
    } else {
        "known"
    };
    Ok(json!({"supported":supported,"state":state,"reason":reason,"reset_at":reset_at}))
}

pub(super) fn text(value: &Value) -> String {
    if value["supported"] == false {
        return "该宿主不支持此查询".into();
    }
    let reason = value["reason"].as_str().unwrap_or_default();
    let mut result = if value.get("windows").is_some() {
        let status = match value["state"].as_str() {
            Some("available") => "额度可用",
            Some("exhausted") => "额度已用完",
            _ => "额度未知",
        };
        format!("{status}（{reason}）")
    } else {
        format!("停止原因：{reason}")
    };
    if let Some(at) = value["reset_at"].as_u64() {
        result.push_str(&format!("，重置时间 {at}（Unix 秒）"));
    }
    result
}
