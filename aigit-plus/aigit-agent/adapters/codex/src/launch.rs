//! Plans a foreground Codex CLI invocation without starting a session.

use aigit_host_kit::launch::{
    LaunchError, LaunchPlan, LaunchRequest, is_session_uuid, native_program,
};

pub(super) fn launch(request: &LaunchRequest) -> Result<LaunchPlan, LaunchError> {
    let args = args(request)?;
    let program = native_program("codex")?;
    if request.unattended && (request.speed.is_some() || aigit_host_kit::launch::card_launch()) {
        let adapter = aigit_plugin_kit::platform::invoked_exe()
            .map_err(|e| LaunchError::new("native_launch_failed", e.to_string()))?;
        let adapter = adapter
            .into_os_string()
            .into_string()
            .map_err(|_| LaunchError::new("native_launch_failed", "适配器路径无法传递"))?;
        let frame = serde_json::to_string(request)
            .map_err(|e| LaunchError::new("launch_protocol", e.to_string()))?;
        return Ok(LaunchPlan {
            program: adapter,
            args: vec!["launch-turn".into(), program, frame],
        });
    }
    Ok(LaunchPlan { program, args })
}

fn args(request: &LaunchRequest) -> Result<Vec<String>, LaunchError> {
    let session = request.session.as_deref();
    let mut args = Vec::new();
    if request.unattended {
        args.push("exec".into());
    }
    if let Some(session) = session {
        if !is_session_uuid(session) {
            return Err(LaunchError::new(
                "invalid_session_id",
                "请用原始 Codex 会话 UUID 续开",
            ));
        }
        args.push("resume".into());
    }
    if request.unattended {
        args.push("--dangerously-bypass-approvals-and-sandbox".into());
    }
    if let Some(model) = &request.model {
        args.push(format!("--model={model}"));
    }
    if let Some(effort) = &request.effort {
        args.extend([
            "-c".into(),
            format!("model_reasoning_effort={}", serde_json::json!(effort)),
        ]);
    }
    if session.is_some() || request.prompt.is_some() {
        args.push("--".into());
    }
    args.extend(session.map(String::from));
    args.extend(request.prompt.iter().cloned());
    Ok(args)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SESSION: &str = "019f05d4-7bd4-7612-8e27-487bd87f0e41";

    #[test]
    fn opens_a_new_session_with_model_effort_and_literal_prompt() {
        let request = LaunchRequest {
            session: None,
            model: Some("example-model".into()),
            effort: Some("high".into()),
            prompt: Some("--help".into()),
            unattended: false,
            speed: None,
        };
        assert_eq!(
            args(&request).unwrap(),
            [
                "--model=example-model",
                "-c",
                "model_reasoning_effort=\"high\"",
                "--",
                "--help",
            ]
        );
    }

    #[test]
    fn unattended_uses_exec_without_approvals_or_sandbox() {
        let mut request = LaunchRequest {
            prompt: Some("work".into()),
            unattended: true,
            ..LaunchRequest::default()
        };
        let bypass = "--dangerously-bypass-approvals-and-sandbox";
        assert_eq!(args(&request).unwrap(), ["exec", bypass, "--", "work"]);
        request.session = Some(SESSION.into());
        assert_eq!(
            args(&request).unwrap(),
            ["exec", "resume", bypass, "--", SESSION, "work"]
        );
    }

    #[test]
    fn resumes_exact_uuid_with_an_effort_override() {
        let request = LaunchRequest {
            session: Some(SESSION.into()),
            model: None,
            effort: Some("medium".into()),
            prompt: None,
            unattended: false,
            speed: None,
        };
        assert_eq!(
            args(&request).unwrap(),
            [
                "resume",
                "-c",
                "model_reasoning_effort=\"medium\"",
                "--",
                SESSION,
            ]
        );
    }

    #[test]
    fn session_titles_and_flags_are_rejected() {
        for session in ["my session", "--last"] {
            let request = LaunchRequest {
                session: Some(session.into()),
                model: None,
                effort: None,
                prompt: None,
                unattended: false,
                speed: None,
            };
            assert!(args(&request).is_err());
        }
    }

    #[test]
    fn effort_is_serialized_as_one_toml_string() {
        let effort = "high\"\nmodel = \"other";
        let request = LaunchRequest {
            session: None,
            model: None,
            effort: Some(effort.into()),
            prompt: None,
            unattended: false,
            speed: None,
        };
        let args = args(&request).unwrap();
        let parsed = args[1].parse::<toml_edit::DocumentMut>().unwrap();
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed["model_reasoning_effort"].as_str(), Some(effort));
    }
}
