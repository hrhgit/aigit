//! Plans a foreground Codex CLI invocation without starting a session.

use aigit_host_kit::launch::{LaunchError, LaunchPlan, LaunchRequest, is_session_uuid};
use aigit_plugin_kit::platform;

pub(super) fn launch(request: &LaunchRequest) -> Result<LaunchPlan, LaunchError> {
    let args = args(request)?;
    let executable = if cfg!(windows) { "codex.exe" } else { "codex" };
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
    let session = request.session.as_deref();
    let mut args = Vec::new();
    if let Some(session) = session {
        if !is_session_uuid(session) {
            return Err(LaunchError::new(
                "invalid_session_id",
                "请用原始 Codex 会话 UUID 续开",
            ));
        }
        args.push("resume".into());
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
    fn resumes_exact_uuid_with_an_effort_override() {
        let request = LaunchRequest {
            session: Some(SESSION.into()),
            model: None,
            effort: Some("medium".into()),
            prompt: None,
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
        };
        let args = args(&request).unwrap();
        let parsed = args[1].parse::<toml_edit::DocumentMut>().unwrap();
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed["model_reasoning_effort"].as_str(), Some(effort));
    }
}
