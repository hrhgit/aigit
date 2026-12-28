use super::{process, selected_cached};
use crate::contract::CONTRACT_VERSION;
use aigit_host_kit::launch::{LaunchError, LaunchFrame, LaunchPlan, LaunchRequest};
use serde_json::Value;
use std::path::Path;

pub(crate) fn launch_plan(
    cwd: &Path,
    id: &str,
    request: LaunchRequest,
) -> Result<LaunchPlan, LaunchError> {
    let program = selected_cached(cwd, id)
        .map_err(|message| LaunchError::new("host_unavailable", message))?;
    let metadata: Value = process::query(&program, "metadata", cwd)
        .map_err(|message| LaunchError::new("host_metadata_failed", message))?;
    verify_reply(&metadata, id)?;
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

    let frame = LaunchFrame {
        version: CONTRACT_VERSION,
        id: id.to_owned(),
        request,
    };
    let reply: Value = process::invoke_typed(&program, "launch", cwd, &frame)
        .map_err(|error| LaunchError::new("host_launch_failed", error.message()))?;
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
    let plan: LaunchPlan =
        serde_json::from_value(reply["plan"].clone()).map_err(|_| invalid_reply(id))?;
    aigit_host_kit::check_program(Path::new(&plan.program))
        .map_err(|message| LaunchError::new("native_unavailable", message))?;
    Ok(plan)
}

fn verify_reply(reply: &Value, id: &str) -> Result<(), LaunchError> {
    if reply["version"] == CONTRACT_VERSION && reply["id"].as_str() == Some(id) {
        Ok(())
    } else {
        Err(invalid_reply(id))
    }
}

fn invalid_reply(id: &str) -> LaunchError {
    LaunchError::new(
        "launch_protocol",
        format!("宿主 {id} 的会话启动响应格式无效"),
    )
}
