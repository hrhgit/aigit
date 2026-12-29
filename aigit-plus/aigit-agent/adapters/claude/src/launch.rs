//! Plans a foreground Claude Code invocation without starting a session.

use aigit_host_kit::launch::{
    LaunchError, LaunchPlan, LaunchRequest, is_session_uuid, native_program,
};

pub(super) fn launch(request: &LaunchRequest) -> Result<LaunchPlan, LaunchError> {
    let args = args(request)?;
    let program = native_program("claude")?;
    Ok(LaunchPlan { program, args })
}

fn args(request: &LaunchRequest) -> Result<Vec<String>, LaunchError> {
    let mut args = Vec::new();
    if request.unattended {
        args.extend([
            "--print".into(),
            "--permission-mode=bypassPermissions".into(),
        ]);
    }
    if let Some(session) = &request.session {
        if !is_session_uuid(session) {
            return Err(LaunchError::new(
                "invalid_session_id",
                "请用原始 Claude Code 会话 UUID 续开",
            ));
        }
        args.push(format!("--resume={session}"));
    }
    if let Some(model) = &request.model {
        args.push(format!("--model={model}"));
    }
    if let Some(effort) = &request.effort {
        args.push(format!("--effort={effort}"));
    }
    if let Some(prompt) = &request.prompt {
        args.push("--".into());
        // A bare operand such as "purge" can still select a CLI subcommand after "--".
        args.push(format!("\n{prompt}"));
    }
    Ok(args)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SESSION: &str = "7682a67d-27b8-47fd-8c18-ef8d7a7567f1";

    #[test]
    fn opens_a_new_session_with_model_and_effort() {
        let request = LaunchRequest {
            session: None,
            model: Some("sonnet".into()),
            effort: Some("high".into()),
            prompt: None,
            unattended: false,
            speed: None,
        };
        assert_eq!(args(&request).unwrap(), ["--model=sonnet", "--effort=high"]);
    }

    #[test]
    fn unattended_prints_and_bypasses_permissions() {
        let request = LaunchRequest {
            prompt: Some("work".into()),
            unattended: true,
            ..LaunchRequest::default()
        };
        assert_eq!(
            args(&request).unwrap(),
            [
                "--print",
                "--permission-mode=bypassPermissions",
                "--",
                "\nwork"
            ]
        );
    }

    #[test]
    fn resumes_exact_uuid_without_forking() {
        let request = LaunchRequest {
            session: Some(SESSION.into()),
            model: Some("opus".into()),
            effort: Some("xhigh".into()),
            prompt: None,
            unattended: false,
            speed: None,
        };
        assert_eq!(
            args(&request).unwrap(),
            [
                format!("--resume={SESSION}"),
                "--model=opus".into(),
                "--effort=xhigh".into(),
            ],
        );
    }

    #[test]
    fn initial_prompt_cannot_be_a_switch_or_subcommand() {
        for prompt in ["purge", "--dangerously-skip-permissions", "hello\nworld"] {
            let request = LaunchRequest {
                session: None,
                model: None,
                effort: None,
                prompt: Some(prompt.into()),
                unattended: false,
                speed: None,
            };
            let args = args(&request).unwrap();
            assert_eq!(args[0], "--");
            assert_eq!(args[1].strip_prefix('\n'), Some(prompt));
        }
    }

    #[test]
    fn session_titles_and_flags_are_rejected() {
        for session in ["my session", "--continue"] {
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
}
