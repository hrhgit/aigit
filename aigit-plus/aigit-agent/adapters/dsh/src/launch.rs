//! Runs a foreground DeepSeek Harness turn using the installed headless profile.

use aigit_host_kit::launch::{LaunchError, LaunchPlan, LaunchRequest, is_session_uuid};
use aigit_plugin_kit::platform;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Stdio};

pub const RUN_COMMAND: &str = "run-session";

#[derive(Deserialize, Serialize)]
struct RunSession {
    native: LaunchPlan,
    session: Option<String>,
    prompt: String,
    selection: Option<Selection>,
}

#[derive(Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
struct Selection {
    provider: String,
    model: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    reasoning_effort: Option<String>,
}

pub(super) fn plan(request: &LaunchRequest) -> Result<LaunchPlan, LaunchError> {
    if let Some(session) = &request.session
        && !session
            .strip_prefix("session-")
            .is_some_and(is_session_uuid)
    {
        return Err(LaunchError::new(
            "invalid_session_id",
            "请用 DSH 保存的 session-<UUID> 会话号续开",
        ));
    }
    let prompt = request
        .prompt
        .as_ref()
        .filter(|prompt| !prompt.trim().is_empty())
        .ok_or_else(|| LaunchError::new("prompt_required", "DSH headless 需要提供 --prompt"))?;
    let selection = selection(request)?;
    let native = native_program().ok_or_else(|| {
        LaunchError::new("host_program_unavailable", "找不到可直接运行的 dsh CLI")
    })?;
    let program = std::env::current_exe()
        .ok()
        .and_then(|path| path.into_os_string().into_string().ok())
        .ok_or_else(|| LaunchError::new("host_program_unavailable", "找不到当前 DSH 适配器"))?;
    let run = RunSession {
        native,
        session: request.session.clone(),
        prompt: prompt.clone(),
        selection,
    };
    let payload = serde_json::to_string(&run)
        .map_err(|error| LaunchError::new("invalid_launch_plan", error.to_string()))?;
    Ok(LaunchPlan {
        program,
        args: vec![RUN_COMMAND.into(), payload],
    })
}

fn selection(request: &LaunchRequest) -> Result<Option<Selection>, LaunchError> {
    let Some(model) = &request.model else {
        return if request.effort.is_some() {
            Err(LaunchError::new(
                "model_required",
                "DSH 设置思考强度时需要同时指定 --model <提供方>/<模型>",
            ))
        } else {
            Ok(None)
        };
    };
    let (provider, model) = model
        .split_once('/')
        .filter(|(provider, model)| !provider.trim().is_empty() && !model.trim().is_empty())
        .ok_or_else(|| LaunchError::new("invalid_model", "DSH 模型格式为 <提供方>/<模型>"))?;
    Ok(Some(Selection {
        provider: provider.into(),
        model: model.into(),
        reasoning_effort: request.effort.clone(),
    }))
}

fn native_program() -> Option<LaunchPlan> {
    if !cfg!(windows) {
        return Some(LaunchPlan {
            program: platform::on_path("dsh")?
                .into_os_string()
                .into_string()
                .ok()?,
            args: Vec::new(),
        });
    }
    if let Some(launcher) = windows_program("dsh.exe") {
        return Some(LaunchPlan {
            program: launcher.into_os_string().into_string().ok()?,
            args: Vec::new(),
        });
    }
    // npm's Windows launcher is a cmd shim. Run the adjacent CLI entry with
    // Node so user input can be passed without shell parsing.
    let shim = platform::on_path("dsh.cmd")?;
    let script = shim
        .parent()?
        .join("node_modules/@deepseek-ai/dsh/lib/bin.js");
    if !script.is_file() {
        return None;
    }
    Some(LaunchPlan {
        program: windows_program("node.exe")?
            .into_os_string()
            .into_string()
            .ok()?,
        args: vec![script.into_os_string().into_string().ok()?],
    })
}

fn windows_program(name: &str) -> Option<PathBuf> {
    platform::on_path(name).filter(|path| {
        path.extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("exe"))
    })
}

pub fn run(payload: &str) -> Result<i32, String> {
    let run: RunSession = serde_json::from_str(payload).map_err(|error| error.to_string())?;
    let mut command = Command::new(run.native.program);
    command
        .args(run.native.args)
        .args(["--profile", "headless"]);
    let patch = run.selection.map(write_patch).transpose()?;
    if let Some(patch) = &patch {
        command.arg("--patch").arg(patch.path());
    }
    if let Some(session) = &run.session {
        command.arg("--session-id").arg(session);
    }
    let mut child = command
        .arg("-")
        .stdin(Stdio::piped())
        .spawn()
        .map_err(|error| format!("启动 DSH headless 失败：{error}"))?;
    // Use stdin for the initial prompt, including text that looks like a CLI flag.
    let write = child
        .stdin
        .take()
        .expect("requested piped DSH stdin")
        .write_all(run.prompt.as_bytes());
    let status = child
        .wait()
        .map_err(|error| format!("等待 DSH headless 退出失败：{error}"))?;
    if status.success() {
        write.map_err(|error| format!("写入 DSH 初始提示失败：{error}"))?;
    }
    Ok(status.code().unwrap_or(1))
}

fn write_patch(selection: Selection) -> Result<tempfile::NamedTempFile, String> {
    // DSH accepts JSON patch arrays as well as YAML. A complete config
    // replaces the model entry for this invocation only.
    let mut patch = tempfile::Builder::new()
        .prefix("aigit-dsh-")
        .suffix(".json")
        .tempfile()
        .map_err(|error| format!("创建 DSH 模型配置失败：{error}"))?;
    let document = json!([{"id": "agent-default-model", "config": selection}]);
    serde_json::to_writer(patch.as_file_mut(), &document)
        .map_err(|error| format!("写入 DSH 模型配置失败：{error}"))?;
    Ok(patch)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    #[test]
    fn emits_one_headless_overlay_and_preserves_a_model_name_containing_a_slash() {
        let request = LaunchRequest {
            model: Some("example-provider/family/model".into()),
            effort: Some("high".into()),
            ..LaunchRequest::default()
        };
        let route = selection(&request).unwrap().unwrap();
        let overlay = write_patch(route).unwrap();
        let value: Value = serde_json::from_reader(overlay.reopen().unwrap()).unwrap();
        assert_eq!(
            value,
            json!([{
                "id": "agent-default-model",
                "config": {
                    "provider": "example-provider",
                    "model": "family/model",
                    "reasoningEffort": "high"
                }
            }])
        );
    }

    #[test]
    fn declines_effort_without_the_complete_model_route() {
        let request = LaunchRequest {
            effort: Some("medium".into()),
            ..LaunchRequest::default()
        };
        assert_eq!(selection(&request).unwrap_err().code, "model_required");
    }
}
