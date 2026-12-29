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

fn recent_adapter(cwd: &Path, id: &str) -> Result<(PathBuf, Value), LaunchError> {
    let (program, metadata) = declared(cwd, id)?;
    if metadata["session_recent"] != true {
        return Err(LaunchError::new(
            "recent_unsupported",
            format!("宿主 {id} 不能读会话记录"),
        ));
    }
    Ok((program, metadata))
}

fn recent_frame(id: &str, session: &str, last: usize) -> RecentFrame {
    RecentFrame {
        version: CONTRACT_VERSION,
        id: id.to_owned(),
        session: session.to_owned(),
        last,
        marker: None,
        window: None,
    }
}

fn read_recent(program: &Path, cwd: &Path, frame: &RecentFrame) -> Result<Value, LaunchError> {
    process::invoke_typed(program, "recent", cwd, frame)
        .map_err(|error| LaunchError::new("recent_failed", error.message()))
}

type RecentActivity = Result<Vec<Said>, LaunchError>;

pub(crate) fn recent(cwd: &Path, id: &str, session: &str, last: usize) -> RecentActivity {
    let (program, _) = recent_adapter(cwd, id)?;
    let reply = read_recent(&program, cwd, &recent_frame(id, session, last))?;
    accepted(reply, id, "said")
}

pub(crate) fn recent_batch(
    cwd: &Path,
    id: &str,
    sessions: &[String],
    last: usize,
) -> Result<Vec<RecentActivity>, LaunchError> {
    let (program, metadata) = recent_adapter(cwd, id)?;
    let frames: Vec<_> = sessions
        .iter()
        .map(|session| recent_frame(id, session, last))
        .collect();
    if metadata["session_recent_batch"] != true {
        return Ok(frames
            .iter()
            .map(|frame| {
                let reply = read_recent(&program, cwd, frame)?;
                accepted(reply, id, "said")
            })
            .collect());
    }
    let replies = process::invoke_batch(&program, "recent-batch", cwd, &frames)
        .map_err(|message| LaunchError::new("recent_failed", message))?;
    let mut results = Vec::with_capacity(sessions.len());
    for (reply, session) in replies.into_iter().zip(sessions) {
        if reply["session"].as_str() != Some(session) {
            return Err(invalid_reply(id));
        }
        results.push(accepted(reply, id, "said"));
    }
    Ok(results)
}

pub(crate) fn recent_marker(
    cwd: &Path,
    id: &str,
    session: &str,
    marker: &str,
    window: Option<MarkerWindow>,
) -> Result<MarkerMatch, LaunchError> {
    let (program, metadata) = recent_adapter(cwd, id)?;
    let window_supported = metadata["session_recent_window"] == true;
    let unknown_window = window.is_some() && !window_supported;
    let mut frame = recent_frame(id, session, 1);
    frame.marker = Some(marker.to_owned());
    frame.window = window.filter(|_| window_supported);
    let mut reply = read_recent(&program, cwd, &frame)?;
    if unknown_window && reply["marker_match"] == "missing" {
        reply["marker_match"] = Value::String("unknown".into());
    }
    accepted(reply, id, "marker_match")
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
fn accepted<T: DeserializeOwned>(mut reply: Value, id: &str, key: &str) -> Result<T, LaunchError> {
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
    serde_json::from_value(reply[key].take()).map_err(|_| invalid_reply(id))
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
