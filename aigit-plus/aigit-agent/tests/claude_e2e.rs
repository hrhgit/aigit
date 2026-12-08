//! End-to-end CLI hook flow and offline validation of `hosts/claude/`.
mod common;

use aigit_agent::contract::{HookEvent, Moment, Reply, TurnEnd, TurnOutcome};
use serde_json::{Value, json};
use std::fs;
use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};

fn unique_temp_dir(label: &str) -> PathBuf {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "aigit-agent-claude-{label}-{}-{seq}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create temp test dir");
    dir
}

struct TempDirGuard(PathBuf);

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn end_to_end_cli_logs_event_and_renders_reply() {
    let tmp = TempDirGuard(unique_temp_dir("e2e"));
    let log_path = tmp.0.join("events.jsonl");

    let run_cli = |hook_arg: &str, stdin_json: &Value, reply: Option<&Reply>| {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_aigit-agent"));
        cmd.args(["hook", "claude", hook_arg])
            .env("AIGIT_AGENT_LOG", &log_path)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if let Some(reply) = reply {
            cmd.env(
                "AIGIT_AGENT_REPLY",
                serde_json::to_string(reply).expect("serialize reply"),
            );
        } else {
            cmd.env_remove("AIGIT_AGENT_REPLY");
        }
        let mut child = cmd.spawn().expect("spawn aigit-agent");
        child
            .stdin
            .as_mut()
            .expect("stdin")
            .write_all(stdin_json.to_string().as_bytes())
            .expect("write payload");
        child.wait_with_output().expect("wait aigit-agent")
    };

    // 1. PreToolUse + Reply::Context
    let pre_payload = json!({
        "session_id": "sess-e2e",
        "cwd": "/work/repo",
        "hook_event_name": "PreToolUse",
        "tool_name": "Edit",
        "tool_use_id": "toolu_e2e_1",
        "tool_input": {
            "file_path": "/work/repo/src/x.rs",
            "old_string": "old",
            "new_string": "new"
        }
    });
    let context = Reply::Context {
        text: "主干和 src/x.rs 冲突".into(),
    };
    let out = run_cli("PreToolUse", &pre_payload, Some(&context));
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(out.stderr.is_empty());
    let rendered: Value = serde_json::from_slice(&out.stdout).expect("stdout JSON");
    assert_eq!(
        rendered,
        json!({
            "hookSpecificOutput": {
                "hookEventName": "PreToolUse",
                "additionalContext": "主干和 src/x.rs 冲突"
            }
        })
    );

    // 2. PostToolUseFailure + Reply::Context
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
    let ctx = Reply::Context {
        text: "提示：主干刚更新了 src/y.rs".into(),
    };
    let out = run_cli("PostToolUseFailure", &fail_payload, Some(&ctx));
    assert!(out.status.success());
    assert!(out.stderr.is_empty());
    let rendered: Value = serde_json::from_slice(&out.stdout).expect("stdout JSON");
    assert_eq!(
        rendered,
        json!({
            "hookSpecificOutput": {
                "hookEventName": "PostToolUseFailure",
                "additionalContext": "提示：主干刚更新了 src/y.rs"
            }
        })
    );

    // 3. Stop + Reply::Continue
    let stop_payload = json!({
        "session_id": "sess-e2e",
        "cwd": "/work/repo",
        "hook_event_name": "Stop",
        "stop_hook_active": false,
        "background_tasks": []
    });
    let cont = Reply::Continue {
        reason: "请先运行 git merge aigit/main 解掉冲突".into(),
    };
    let out = run_cli("Stop", &stop_payload, Some(&cont));
    assert!(out.status.success());
    assert!(out.stderr.is_empty());
    let rendered: Value = serde_json::from_slice(&out.stdout).expect("stdout JSON");
    assert_eq!(
        rendered,
        json!({
            "decision": "block",
            "reason": "请先运行 git merge aigit/main 解掉冲突"
        })
    );

    // 4. 不相干事件 SubagentStart：静默退出 0，不写日志。
    let out = run_cli(
        "SubagentStart",
        &json!({
            "session_id": "sess-e2e",
            "cwd": "/work/repo",
            "hook_event_name": "SubagentStart"
        }),
        Some(&cont),
    );
    assert!(out.status.success());
    assert!(out.stdout.is_empty());
    assert!(out.stderr.is_empty());

    // 检查 AIGIT_AGENT_LOG 记下的 3 条 HookEvent。
    let log_text = fs::read_to_string(&log_path).expect("read AIGIT_AGENT_LOG");
    let logged: Vec<HookEvent> = log_text
        .lines()
        .map(|line| serde_json::from_str(line).expect("parse logged HookEvent"))
        .collect();
    assert_eq!(logged.len(), 3);

    assert_eq!(logged[0].moment, Moment::BeforeTool);
    assert_eq!(logged[0].session.as_deref(), Some("sess-e2e"));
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

    assert_eq!(logged[2].moment, Moment::TurnEnd);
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
fn validate_and_smoke_install_plugin_package_in_temp_home() {
    if !common::expensive() {
        return;
    }
    let pkg_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("hosts/claude");
    let plugin_manifest = pkg_dir.join(".claude-plugin/plugin.json");
    let marketplace_manifest = pkg_dir.join(".claude-plugin/marketplace.json");
    let hooks_file = pkg_dir.join("hooks/hooks.json");

    // 1. 静态检查插件包文件与登记的 hook 命令。
    let hooks_json: Value =
        serde_json::from_str(&fs::read_to_string(&hooks_file).expect("read hooks.json"))
            .expect("parse hooks.json");
    let hooks_map = hooks_json["hooks"]
        .as_object()
        .expect("top-level hooks object");
    for event_name in [
        "SessionStart",
        "UserPromptSubmit",
        "PreToolUse",
        "PostToolUse",
        "PostToolUseFailure",
        "PostToolBatch",
        "Stop",
        "StopFailure",
        "SessionEnd",
    ] {
        let groups = hooks_map
            .get(event_name)
            .and_then(Value::as_array)
            .unwrap_or_else(|| panic!("missing hook event {event_name} in hooks.json"));
        assert!(!groups.is_empty());
        let expected_cmd = format!("aigit-agent hook claude {event_name}");
        let cmd = groups[0]["hooks"][0]["command"].as_str();
        assert_eq!(cmd, Some(expected_cmd.as_str()));
    }

    // 2. 用 Claude Code 自己的离线命令在临时 HOME 下校验并试装/试卸插件包。
    let tmp_home = TempDirGuard(unique_temp_dir("home"));
    let run_claude = |args: &[&str]| {
        Command::new("claude")
            .args(args)
            .env("HOME", &tmp_home.0)
            .output()
            .expect("run claude CLI")
    };

    for target in [&pkg_dir, &plugin_manifest, &marketplace_manifest] {
        let target_str = target.to_str().expect("utf-8 path");
        let out = run_claude(&["plugin", "validate", "--strict", target_str]);
        assert!(
            out.status.success(),
            "claude plugin validate --strict {} failed:\nstdout: {}\nstderr: {}",
            target.display(),
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr),
        );
    }

    let pkg_str = pkg_dir.to_str().expect("utf-8 pkg path");
    let install = run_claude(&["plugin", "install", "aigit-agent", "--marketplace", pkg_str]);
    assert!(
        install.status.success(),
        "install failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&install.stdout),
        String::from_utf8_lossy(&install.stderr),
    );

    let list = run_claude(&["plugin", "list", "--json"]);
    assert!(list.status.success());
    let listed: Value = serde_json::from_slice(&list.stdout).expect("parse plugin list json");
    let installed_entry = listed
        .as_array()
        .expect("plugin list array")
        .iter()
        .find(|entry| entry["id"] == "aigit-agent@aigit-local")
        .expect("aigit-agent@aigit-local should appear in plugin list");
    assert_eq!(installed_entry["enabled"], true);

    let uninstall = run_claude(&["plugin", "uninstall", "aigit-agent@aigit-local"]);
    assert!(
        uninstall.status.success(),
        "uninstall failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&uninstall.stdout),
        String::from_utf8_lossy(&uninstall.stderr),
    );

    let rm_mkt = run_claude(&["plugin", "marketplace", "remove", "aigit-local"]);
    assert!(
        rm_mkt.status.success(),
        "marketplace remove failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&rm_mkt.stdout),
        String::from_utf8_lossy(&rm_mkt.stderr),
    );

    let list_after = run_claude(&["plugin", "list", "--json"]);
    assert!(list_after.status.success());
    let listed_after: Value = serde_json::from_slice(&list_after.stdout).expect("list json");
    assert!(
        !listed_after
            .as_array()
            .expect("array")
            .iter()
            .any(|entry| entry["id"] == "aigit-agent@aigit-local"),
        "aigit-agent@aigit-local should be gone after uninstall"
    );
}
