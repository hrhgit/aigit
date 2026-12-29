use super::{process, selected_cached};
use crate::contract::CONTRACT_VERSION;
use aigit_host_kit::{
    launch::{LaunchError, LaunchFrame, LaunchPlan, LaunchRequest},
    models::ModelList,
    quota::{Quota, QuotaFrame, QuotaState, StopReasonFrame, TurnSelector, TurnStop},
    recent::{MarkerMatch, MarkerWindow, RecentFrame, Said},
};
use serde::de::DeserializeOwned;
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Listing models starts the host's own CLI, which takes a few seconds.
const MODELS_TIMEOUT: Duration = Duration::from_secs(20);

pub(crate) fn launch_plan(
    cwd: &Path,
    id: &str,
    request: LaunchRequest,
) -> Result<LaunchPlan, LaunchError> {
    let (program, metadata) = declared(cwd, id)?;
    if metadata["session_launch"] != true {
        return Err(LaunchError::new(
            "launch_unsupported",
            format!("宿主 {id} 未声明会话启动能力"),
        ));
    }

    if request.unattended && metadata["unattended_launch"] != true {
        return Err(LaunchError::new(
            "unattended_unsupported",
            format!("宿主 {id} 未声明无人值守启动能力"),
        ));
    }

    if request.speed.is_some() && metadata["launch_speed"] != true {
        return Err(LaunchError::new(
            "speed_unsupported",
            format!("宿主 {id} 未声明启动速度切换能力"),
        ));
    }

    let frame = LaunchFrame {
        version: CONTRACT_VERSION,
        id: id.to_owned(),
        request,
    };
    let reply: Value = process::invoke_typed(&program, "launch", cwd, &frame)
        .map_err(|error| LaunchError::new("host_launch_failed", error.message()))?;
    let plan: LaunchPlan = accepted(reply, id, "plan")?;
    aigit_host_kit::check_program(Path::new(&plan.program))
        .map_err(|message| LaunchError::new("native_unavailable", message))?;
    Ok(plan)
}

pub(crate) fn models(cwd: &Path, id: &str) -> Result<ModelList, LaunchError> {
    let (program, metadata) = declared(cwd, id)?;
    if metadata["model_list"] != true {
        return Err(LaunchError::new(
            "models_unsupported",
            format!("宿主 {id} 不能列出模型"),
        ));
    }
    let reply = process::query_within(&program, "models", cwd, MODELS_TIMEOUT)
        .map_err(|message| LaunchError::new("models_failed", message))?;
    accepted(reply, id, "list")
}

pub(crate) fn quota(
    cwd: &Path,
    id: &str,
    model: Option<String>,
) -> Result<Option<Quota>, LaunchError> {
    let (program, metadata) = declared(cwd, id)?;
    if metadata["quota"] != true {
        return Ok(None);
    }
    let frame = QuotaFrame {
        version: CONTRACT_VERSION,
        id: id.to_owned(),
        model,
    };
    let reply = process::invoke_typed(&program, "quota", cwd, &frame)
        .map_err(|error| LaunchError::new("quota_failed", error.message()))?;
    let quota: Quota = accepted(reply, id, "quota")?;
    if !valid_code(&quota.source)
        || !valid_code(&quota.reason)
        || quota.state == QuotaState::Exhausted && !quota.complete
        || quota.windows.iter().any(|w| {
            w.remaining_percent
                .is_some_and(|p| !(0.0..=100.0).contains(&p))
        })
    {
        return Err(invalid_reply(id));
    }
    Ok(Some(quota))
}

fn valid_code(code: &str) -> bool {
    !code.is_empty()
        && code
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

pub(crate) fn stop_reason(
    cwd: &Path,
    id: &str,
    session: &str,
    selector: TurnSelector,
) -> Result<Option<TurnStop>, LaunchError> {
    let (program, metadata) = declared(cwd, id)?;
    if metadata["stop_reason"] != true {
        return Ok(None);
    }
    let frame = StopReasonFrame {
        version: CONTRACT_VERSION,
        id: id.to_owned(),
        session: session.to_owned(),
        selector,
    };
    let reply = process::invoke_typed(&program, "stop-reason", cwd, &frame)
        .map_err(|error| LaunchError::new("stop_reason_failed", error.message()))?;
    accepted(reply, id, "stop_reason").map(Some)
}

pub(crate) fn recent(
    cwd: &Path,
    id: &str,
    session: &str,
    last: usize,
) -> Result<Vec<Said>, LaunchError> {
    recent_reply(cwd, id, session, last, None, None, "said")
}

pub(crate) fn recent_marker(
    cwd: &Path,
    id: &str,
    session: &str,
    marker: &str,
    window: Option<MarkerWindow>,
) -> Result<MarkerMatch, LaunchError> {
    recent_reply(cwd, id, session, 1, Some(marker), window, "marker_match")
}

fn recent_reply<T: DeserializeOwned>(
    cwd: &Path,
    id: &str,
    session: &str,
    last: usize,
    marker: Option<&str>,
    window: Option<MarkerWindow>,
    key: &str,
) -> Result<T, LaunchError> {
    let (program, metadata) = declared(cwd, id)?;
    if metadata["session_recent"] != true {
        return Err(LaunchError::new(
            "recent_unsupported",
            format!("宿主 {id} 不能读会话记录"),
        ));
    }
    let window_supported = metadata["session_recent_window"] == true;
    let frame = RecentFrame {
        version: CONTRACT_VERSION,
        id: id.to_owned(),
        session: session.to_owned(),
        last,
        marker: marker.map(str::to_owned),
        window: window.clone().filter(|_| window_supported),
    };
    let mut reply: Value = process::invoke_typed(&program, "recent", cwd, &frame)
        .map_err(|error| LaunchError::new("recent_failed", error.message()))?;
    if window.is_some() && !window_supported && reply["marker_match"] == "missing" {
        reply["marker_match"] = Value::String("unknown".into());
    }
    accepted(reply, id, key)
}

fn declared(cwd: &Path, id: &str) -> Result<(PathBuf, Value), LaunchError> {
    let program = selected_cached(cwd, id)
        .map_err(|message| LaunchError::new("host_unavailable", message))?;
    let metadata: Value = process::query(&program, "metadata", cwd)
        .map_err(|message| LaunchError::new("host_metadata_failed", message))?;
    verify_reply(&metadata, id)?;
    Ok((program, metadata))
}

/// The value under `key` of a successful reply, or the adapter's own refusal.
fn accepted<T: DeserializeOwned>(reply: Value, id: &str, key: &str) -> Result<T, LaunchError> {
    verify_reply(&reply, id)?;
    if let (Some(false), Some(code), Some(message)) = (
        reply["ok"].as_bool(),
        reply["error"].as_str(),
        reply["message"].as_str(),
    ) {
        return Err(LaunchError::new(code, message));
    }
    if reply["ok"] != true {
        return Err(invalid_reply(id));
    }
    serde_json::from_value(reply[key].clone()).map_err(|_| invalid_reply(id))
}

fn verify_reply(reply: &Value, id: &str) -> Result<(), LaunchError> {
    if reply["version"] == CONTRACT_VERSION && reply["id"].as_str() == Some(id) {
        Ok(())
    } else {
        Err(invalid_reply(id))
    }
}

fn invalid_reply(id: &str) -> LaunchError {
    LaunchError::new("launch_protocol", format!("宿主 {id} 的响应格式无效"))
}
