//! End-to-end CLI hook flow and offline validation of `hosts/claude/`.
mod common;

use aigit_agent::contract::{HookEvent, Moment, Reply, TurnEnd, TurnOutcome};
use aigit_plugin_kit::aigit::MERGE_MAIN;
use common::TempDirGuard;
use serde_json::{Value, json};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

fn run_claude_cli(
    log_path: &Path,
    hook_arg: &str,
    stdin_json: &Value,
    reply: Option<&Reply>,
) -> Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_aigit-agent"));
    cmd.args(["hook", "claude", hook_arg])
        .env("AIGIT_AGENT_LOG", log_path)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(reply) = reply {
        cmd.env("AIGIT_AGENT_REPLY", serde_json::to_string(reply).unwrap());
    } else {
        cmd.env_remove("AIGIT_AGENT_REPLY");
    }
    let mut child = cmd.spawn().expect("spawn aigit-agent");
    child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(stdin_json.to_string().as_bytes())
        .unwrap();
    child.wait_with_output().expect("wait aigit-agent")
}

#[test]
fn end_to_end_cli_logs_event_and_renders_reply() {
    let tmp = TempDirGuard::new("aigit-agent-claude-e2e");
    let log_path = tmp.path().join("events.jsonl");

    let pre_payload = json!({
        "session_id": "sess-e2e",
        "cwd": "/work/repo",
        "hook_event_name": "PreToolUse",
        "tool_name": "Edit",
        "tool_use_id": "toolu_e2e_1",
        "tool_input": {"file_path": "/work/repo/src/x.rs", "old_string": "old", "new_string": "new"}
    });
    let out = run_claude_cli(
        &log_path,
        "PreToolUse",
        &pre_payload,
        Some(&Reply::Context {
            text: "主干和 src/x.rs 冲突".into(),
        }),
    );
    assert!(out.status.success() && out.stderr.is_empty());
    assert_eq!(
        serde_json::from_slice::<Value>(&out.stdout).unwrap(),
        json!({"hookSpecificOutput": {"hookEventName": "PreToolUse", "additionalContext": "主干和 src/x.rs 冲突"}})
    );

    let fail_payload = json!({
        "session_id": "sess-e2e",
        "cwd": "/work/repo",
        "agent_id": "child",
        "agent_type": "reviewer",
        "tool_name": "Bash",
        "tool_use_id": "toolu_e2e_2",
        "tool_input": {"command": "cargo test"},
        "error": "Exit code 101\ntest failed",
        "is_interrupt": false
    });
    let out = run_claude_cli(
        &log_path,
        "PostToolUseFailure",
        &fail_payload,
        Some(&Reply::Context {
            text: "提示：主干刚更新了 src/y.rs".into(),
        }),
    );
    assert!(out.status.success() && out.stderr.is_empty());
    assert_eq!(
        serde_json::from_slice::<Value>(&out.stdout).unwrap(),
        json!({"hookSpecificOutput": {"hookEventName": "PostToolUseFailure", "additionalContext": "提示：主干刚更新了 src/y.rs"}})
    );

    let stop_payload = json!({
        "session_id": "sess-e2e",
        "cwd": "/work/repo",
        "hook_event_name": "Stop",
        "stop_hook_active": false,
        "background_tasks": []
    });
    let cont = Reply::Continue {
        reason: MERGE_MAIN.into(),
    };
    let out = run_claude_cli(&log_path, "Stop", &stop_payload, Some(&cont));
    assert!(out.status.success() && out.stderr.is_empty());
    assert_eq!(
        serde_json::from_slice::<Value>(&out.stdout).unwrap(),
        json!({"decision": "block", "reason": MERGE_MAIN})
    );

    let out = run_claude_cli(
        &log_path,
        "SubagentStart",
        &json!({"session_id": "sess-e2e", "cwd": "/work/repo", "hook_event_name": "SubagentStart"}),
        Some(&cont),
    );
    assert!(out.status.success() && out.stdout.is_empty() && out.stderr.is_empty());

    assert_logged_claude_events(&log_path);
}

fn assert_logged_claude_events(log_path: &Path) {
    let logged: Vec<HookEvent> = fs::read_to_string(log_path)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(logged.len(), 3);
    assert_eq!(logged[0].moment, Moment::BeforeTool);
    assert_eq!(
        logged[0].tool.as_ref().unwrap().writes,
        Some(vec![PathBuf::from("/work/repo/src/x.rs")])
    );
    assert_eq!(logged[1].moment, Moment::AfterTool);
    assert_eq!(
        logged[1].subagent.as_ref().unwrap().id.as_deref(),
        Some("child")
    );
    assert_eq!(
        logged[1].subagent.as_ref().unwrap().kind.as_deref(),
        Some("reviewer")
    );
    assert_eq!(logged[1].tool.as_ref().unwrap().ok, Some(false));
    assert_eq!(
        logged[1].tool.as_ref().unwrap().command.as_deref(),
        Some("cargo test")
    );
    assert_eq!(
        logged[2].turn_end,
        Some(TurnEnd {
            outcome: TurnOutcome::Normal,
            background: Some(false),
            can_continue: true,
            continued: false,
        })
    );
}

#[test]
fn claude_plugin_package_hooks_and_manifests_are_valid() {
    let pkg_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("hosts/claude");

    let load = |path: &str| -> Value {
        serde_json::from_slice(&fs::read(pkg_dir.join(path)).unwrap()).unwrap()
    };
    let plugin = load(".claude-plugin/plugin.json");
    let market = load(".claude-plugin/marketplace.json");
    assert_eq!(market["name"], "aigit");
    assert_eq!(plugin["name"], "aigit-agent");
    let mut entries = market["plugins"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|p| p["name"] == plugin["name"]);
    assert_eq!(entries.next().unwrap()["source"], "./");
    assert!(entries.next().is_none(), "duplicated aigit-agent@aigit");
    let manifest = load("hooks/hooks.json");
    let hooks = manifest["hooks"].as_object().unwrap();
    const EXPECTED_EVENTS: [&str; 10] = [
        "SessionStart",
        "UserPromptSubmit",
        "PreToolUse",
        "PostToolUse",
        "PostToolUseFailure",
        "PostToolBatch",
        "SubagentStop",
        "Stop",
        "StopFailure",
        "SessionEnd",
    ];
    assert_eq!(hooks.len(), EXPECTED_EVENTS.len());
    for event in EXPECTED_EVENTS {
        let groups = hooks[event].as_array().unwrap();
        assert_eq!(groups.len(), 1, "{event}: expected a single hook group");
        let commands = groups[0]["hooks"].as_array().unwrap();
        assert_eq!(commands.len(), 1, "{event}: expected a single command");
        assert_eq!(commands[0]["type"], "command");
        assert_eq!(
            commands[0]["command"],
            format!("aigit-agent hook claude {event}")
        );
    }
}

#[test]
fn validate_and_smoke_install_plugin_package_in_temp_home() {
    if !common::expensive() {
        return;
    }
    let pkg_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("hosts/claude");
    let tmp_home = TempDirGuard::new("aigit-agent-claude-home");
    let claude_config_dir = tmp_home.path().join(".claude");
    let xdg_config_home = tmp_home.path().join(".config");
    let work_dir = tmp_home.path().join("work");
    fs::create_dir_all(&claude_config_dir).unwrap();
    fs::create_dir_all(&xdg_config_home).unwrap();
    fs::create_dir_all(&work_dir).unwrap();
    let run_claude = |args: &[&str]| {
        let out = Command::new("claude")
            .args(args)
            .current_dir(&work_dir)
            .env("HOME", tmp_home.path())
            .env("USERPROFILE", tmp_home.path())
            .env("XDG_CONFIG_HOME", &xdg_config_home)
            .env("CLAUDE_CONFIG_DIR", &claude_config_dir)
            .output()
            .expect("run claude CLI");
        assert!(
            out.status.success(),
            "claude {args:?} failed:\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr),
        );
        out
    };

    for target in [
        pkg_dir.clone(),
        pkg_dir.join(".claude-plugin/plugin.json"),
        pkg_dir.join(".claude-plugin/marketplace.json"),
    ] {
        run_claude(&["plugin", "validate", "--strict", target.to_str().unwrap()]);
    }
    run_claude(&[
        "plugin",
        "install",
        "aigit-agent",
        "--marketplace",
        pkg_dir.to_str().unwrap(),
    ]);
    let listed: Value =
        serde_json::from_slice(&run_claude(&["plugin", "list", "--json"]).stdout).unwrap();
    assert_eq!(
        listed
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["id"] == "aigit-agent@aigit")
            .unwrap()["enabled"],
        true
    );
    run_claude(&["plugin", "uninstall", "aigit-agent@aigit"]);
    run_claude(&["plugin", "marketplace", "remove", "aigit"]);
    let listed_after: Value =
        serde_json::from_slice(&run_claude(&["plugin", "list", "--json"]).stdout).unwrap();
    assert!(
        !listed_after
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["id"] == "aigit-agent@aigit")
    );
}
