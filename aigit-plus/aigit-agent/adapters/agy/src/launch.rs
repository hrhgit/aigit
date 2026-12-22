//! Plans foreground Antigravity CLI sessions.

use aigit_host_kit::launch::{LaunchError, LaunchPlan, LaunchRequest, is_session_uuid};
use aigit_plugin_kit::platform;

pub(super) fn plan(request: &LaunchRequest) -> Result<LaunchPlan, LaunchError> {
    let args = args(request)?;
    let executable = if cfg!(windows) { "agy.exe" } else { "agy" };
    let program = platform::on_path(executable)
        .filter(|path| {
            !cfg!(windows)
                || path
                    .extension()
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("exe"))
        })
        .and_then(|path| path.into_os_string().into_string().ok())
        .ok_or_else(|| {
            LaunchError::new(
                "host_program_unavailable",
                format!("在 PATH 上找不到可直接运行的 {executable}"),
            )
        })?;
    Ok(LaunchPlan { program, args })
}

fn args(request: &LaunchRequest) -> Result<Vec<String>, LaunchError> {
    let mut args = Vec::new();
    if let Some(session) = &request.session {
        if !is_session_uuid(session) {
            return Err(LaunchError::new(
                "invalid_session_id",
                "请用原始 Antigravity 会话 UUID 续开",
            ));
        }
        args.push(format!("--conversation={session}"));
    }
    if let Some(model) = &request.model {
        args.push(format!("--model={model}"));
    }
    if let Some(effort) = &request.effort {
        if !matches!(
            effort.as_str(),
            "none" | "low" | "medium" | "high" | "xhigh" | "max"
        ) {
            return Err(LaunchError::new(
                "invalid_effort",
                "Antigravity 的思考强度可选 none、low、medium、high、xhigh、max",
            ));
        }
        args.push(format!("--effort={effort}"));
    }
    if let Some(prompt) = &request.prompt {
        args.push(format!("--prompt-interactive={prompt}"));
    }
    Ok(args)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn launches_new_conversation_with_native_overrides() {
        let request = LaunchRequest {
            model: Some("example-model".into()),
            effort: Some("high".into()),
            prompt: Some("--help\n继续".into()),
            ..LaunchRequest::default()
        };
        assert_eq!(
            args(&request).unwrap(),
            [
                "--model=example-model",
                "--effort=high",
                "--prompt-interactive=--help\n继续"
            ]
        );
    }

    #[test]
    fn resumes_by_exact_id_and_rejects_an_unknown_effort() {
        let mut request = LaunchRequest {
            session: Some("019f05d4-7bd4-7612-8e27-487bd87f0e41".into()),
            ..LaunchRequest::default()
        };
        assert_eq!(
            args(&request).unwrap(),
            ["--conversation=019f05d4-7bd4-7612-8e27-487bd87f0e41"]
        );
        request.effort = Some("--help".into());
        assert_eq!(args(&request).unwrap_err().code, "invalid_effort");
    }
}
