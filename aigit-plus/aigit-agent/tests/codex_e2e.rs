//! End-to-end binary hook flow and offline validation of `hosts/codex/`.
mod common;

use aigit_agent::contract::{HookEvent, Moment, Reply, TurnEnd, TurnOutcome};
use serde_json::{Value, json};
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

fn make_temp_dir(tag: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!(
        "aigit-agent-codex-{tag}-{}-{nanos}",
        std::process::id()
    ));
    fs::create_dir_all(&dir).unwrap();
    dir
}

struct TempDirGuard(PathBuf);

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn end_to_end_binary_logs_event_and_renders_reply() {
    let tmp = TempDirGuard(make_temp_dir("e2e"));
    let log_path = tmp.0.join("events.jsonl");
    let bin = env!("CARGO_BIN_EXE_aigit-agent");

    // 1. PreToolUse (apply_patch) + Reply::Context
    let pre_payload = json!({
        "session_id": "thr_e2e",
        "cwd": "/work/demo",
        "hook_event_name": "PreToolUse",
        "tool_name": "apply_patch",
        "tool_use_id": "call_e2e_1",
        "tool_input": {
            "input": "*** Update File: src/lib.rs\n@@ -1 +1 @@\n-old\n+new\n"
        }
    });
    let reply_json = serde_json::to_string(&Reply::Context {
        text: "src/lib.rs 与主干冲突".into(),
    })
    .unwrap();

    let mut child = Command::new(bin)
        .args(["hook", "codex", "PreToolUse"])
        .env("AIGIT_AGENT_LOG", &log_path)
        .env("AIGIT_AGENT_REPLY", &reply_json)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(pre_payload.to_string().as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(out.stderr.is_empty());
    let stdout_val: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(
        stdout_val,
        json!({
            "hookSpecificOutput": {
                "hookEventName": "PreToolUse",
                "additionalContext": "src/lib.rs 与主干冲突"
            }
        })
    );

    // 2. Stop + Reply::Continue
    let stop_payload = json!({
        "session_id": "thr_e2e",
        "cwd": "/work/demo",
        "hook_event_name": "Stop",
        "stop_hook_active": false,
        "last_assistant_message": "All set."
    });
    let continue_json = serde_json::to_string(&Reply::Continue {
        reason: "请先解决主干冲突再结束".into(),
    })
    .unwrap();
    let mut child = Command::new(bin)
        .args(["hook", "codex", "Stop"])
        .env("AIGIT_AGENT_LOG", &log_path)
        .env("AIGIT_AGENT_REPLY", &continue_json)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(stop_payload.to_string().as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success());
    let stdout_val: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(
        stdout_val,
        json!({
            "decision": "block",
            "reason": "请先解决主干冲突再结束"
        })
    );

    // 3. PostToolUse (Bash) + Reply::Context
    let post_payload = json!({
        "session_id": "thr_e2e",
        "cwd": "/work/demo",
        "hook_event_name": "PostToolUse",
        "tool_name": "Bash",
        "tool_use_id": "call_e2e_2",
        "tool_input": { "command": "cargo test" },
        "tool_response": { "exit_code": 0, "stdout": "ok", "stderr": "" }
    });
    let context_json = serde_json::to_string(&Reply::Context {
        text: "已排队落地".into(),
    })
    .unwrap();
    let mut child = Command::new(bin)
        .args(["hook", "codex", "PostToolUse"])
        .env("AIGIT_AGENT_LOG", &log_path)
        .env("AIGIT_AGENT_REPLY", &context_json)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(post_payload.to_string().as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success());
    let stdout_val: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(
        stdout_val,
        json!({
            "hookSpecificOutput": {
                "hookEventName": "PostToolUse",
                "additionalContext": "已排队落地"
            }
        })
    );

    // 4. SessionEnd is observed without carrying a reply.
    let unrelated_payload = json!({
        "session_id": "thr_e2e",
        "cwd": "/work/demo",
        "hook_event_name": "SessionEnd"
    });
    let mut child = Command::new(bin)
        .args(["hook", "codex"])
        .env("AIGIT_AGENT_LOG", &log_path)
        .env("AIGIT_AGENT_REPLY", &context_json)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(unrelated_payload.to_string().as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success());
    assert!(out.stdout.is_empty());
    assert!(out.stderr.is_empty());

    // 5. 验证 AIGIT_AGENT_LOG 记下三条操作事件和 SessionEnd
    let log_text = fs::read_to_string(&log_path).unwrap();
    let events: Vec<HookEvent> = log_text
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(events.len(), 4);

    assert_eq!(events[0].host, "codex");
    assert_eq!(events[0].moment, Moment::BeforeTool);
    assert_eq!(events[0].session.as_deref(), Some("thr_e2e"));
    assert_eq!(
        events[0].tool.as_ref().and_then(|t| t.writes.as_ref()),
        Some(&vec![PathBuf::from("src/lib.rs")])
    );

    assert_eq!(events[1].host, "codex");
    assert_eq!(events[1].moment, Moment::TurnEnd);
    assert_eq!(
        events[1].turn_end,
        Some(TurnEnd {
            outcome: TurnOutcome::Normal,
            background: None,
            can_continue: true,
            continued: false,
        })
    );

    assert_eq!(events[2].host, "codex");
    assert_eq!(events[2].moment, Moment::AfterTool);
    let post_tool = events[2].tool.as_ref().unwrap();
    assert_eq!(post_tool.name, "Bash");
    assert_eq!(post_tool.command.as_deref(), Some("cargo test"));
    assert_eq!(post_tool.ok, Some(true));
    assert_eq!(events[3].moment, Moment::SessionEnd);
}

fn find_codex_bin() -> Option<PathBuf> {
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let candidate = dir.join("codex");
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

fn query_app_server_hooks(codex_bin: &Path, home: &Path, codex_home: &Path, cwd: &Path) -> Value {
    let mut child = Command::new(codex_bin)
        .args(["app-server", "--listen", "stdio://"])
        .env("HOME", home)
        .env("CODEX_HOME", codex_home)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();

    let mut stdin = child.stdin.take().unwrap();
    let mut reader = BufReader::new(child.stdout.take().unwrap());

    let send = |w: &mut std::process::ChildStdin, msg: &Value| {
        writeln!(w, "{msg}").unwrap();
        w.flush().unwrap();
    };
    let read_id = |r: &mut BufReader<std::process::ChildStdout>, target_id: i64| -> Value {
        let mut line = String::new();
        loop {
            line.clear();
            let n = r.read_line(&mut line).unwrap();
            assert!(
                n > 0,
                "app-server closed stdout before responding to id {target_id}"
            );
            let msg: Value = serde_json::from_str(&line).unwrap();
            if msg.get("id").and_then(Value::as_i64) == Some(target_id) {
                return msg;
            }
        }
    };

    send(
        &mut stdin,
        &json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "clientInfo": { "name": "aigit-agent-test", "version": "0.1.0" },
                "capabilities": { "experimentalApi": true }
            }
        }),
    );
    let init = read_id(&mut reader, 1);
    assert!(init.get("result").is_some(), "initialize failed: {init}");

    send(
        &mut stdin,
        &json!({
            "jsonrpc": "2.0",
            "method": "initialized",
            "params": {}
        }),
    );
    send(
        &mut stdin,
        &json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "hooks/list",
            "params": { "cwds": [cwd.to_string_lossy()] }
        }),
    );
    let hooks_resp = read_id(&mut reader, 2);

    drop(stdin);
    let _ = child.kill();
    let _ = child.wait();
    hooks_resp
}

#[test]
fn codex_cli_installs_validates_and_removes_plugin_package_offline() {
    if !common::expensive() {
        return;
    }
    let Some(codex_bin) = find_codex_bin() else {
        eprintln!("skipping offline codex plugin check: `codex` not found in PATH");
        return;
    };

    let tmp = TempDirGuard(make_temp_dir("plugin-check"));
    let home = tmp.0.join("home");
    let codex_home = home.join(".codex");
    let work_cwd = tmp.0.join("work");
    fs::create_dir_all(&codex_home).unwrap();
    fs::create_dir_all(&work_cwd).unwrap();

    let package_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("hosts")
        .join("codex");
    assert!(package_dir.is_dir(), "missing plugin package dir");

    let run_codex = |args: &[&str]| -> Value {
        let out = Command::new(&codex_bin)
            .args(args)
            .env("HOME", &home)
            .env("CODEX_HOME", &codex_home)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "codex {:?} failed (code {:?}):\nstdout: {}\nstderr: {}",
            args,
            out.status.code(),
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_slice(&out.stdout).unwrap()
    };

    // 1. 登记本地市场
    let pkg_str = package_dir.to_string_lossy().into_owned();
    let mkt = run_codex(&["plugin", "marketplace", "add", &pkg_str, "--json"]);
    assert_eq!(mkt["marketplaceName"], "aigit");

    // 2. 安装插件包
    let added = run_codex(&["plugin", "add", "aigit-agent@aigit", "--json"]);
    assert_eq!(added["pluginId"], "aigit-agent@aigit");
    assert_eq!(added["version"], "0.1.0");

    // 3. 确认插件在已装列表里且已启用
    let listed = run_codex(&["plugin", "list", "--json"]);
    let installed = listed["installed"].as_array().unwrap();
    assert!(installed.iter().any(|p| {
        p["pluginId"] == "aigit-agent@aigit" && p["installed"] == true && p["enabled"] == true
    }));

    // 4. 通过离线 app-server hooks/list 校验 7 条 hook 加载无错误无警告
    let hooks_resp = query_app_server_hooks(&codex_bin, &home, &codex_home, &work_cwd);
    let entry = &hooks_resp["result"]["data"][0];
    assert_eq!(
        entry["errors"],
        json!([]),
        "unexpected hook errors: {entry}"
    );
    assert_eq!(
        entry["warnings"],
        json!([]),
        "unexpected hook warnings: {entry}"
    );
    let hooks = entry["hooks"].as_array().unwrap();
    assert_eq!(hooks.len(), 8, "expected 8 plugin hooks, got: {hooks:?}");
    for (event_name, expected_cmd) in [
        ("sessionStart", "aigit-agent hook codex SessionStart"),
        (
            "userPromptSubmit",
            "aigit-agent hook codex UserPromptSubmit",
        ),
        ("preToolUse", "aigit-agent hook codex PreToolUse"),
        ("postToolUse", "aigit-agent hook codex PostToolUse"),
        ("subagentStop", "aigit-agent hook codex SubagentStop"),
        ("stop", "aigit-agent hook codex Stop"),
        ("interrupt", "aigit-agent hook codex Interrupt"),
        ("sessionEnd", "aigit-agent hook codex SessionEnd"),
    ] {
        let found = hooks
            .iter()
            .find(|h| h["eventName"] == event_name)
            .unwrap_or_else(|| panic!("missing {event_name} in {hooks:?}"));
        assert_eq!(found["source"], "plugin");
        assert_eq!(found["pluginId"], "aigit-agent@aigit");
        assert_eq!(found["command"], expected_cmd);
        assert_eq!(found["enabled"], true);
        assert_eq!(found["isManaged"], false);
        assert_eq!(found["trustStatus"], "untrusted");
    }

    // 5. 卸载插件并移除本地市场
    let removed = run_codex(&["plugin", "remove", "aigit-agent@aigit", "--json"]);
    assert_eq!(removed["pluginId"], "aigit-agent@aigit");
    let mkt_removed = run_codex(&["plugin", "marketplace", "remove", "aigit", "--json"]);
    assert_eq!(mkt_removed["marketplaceName"], "aigit");
}
