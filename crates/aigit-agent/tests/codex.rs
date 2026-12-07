use aigit_agent::contract::{HookEvent, Host, Moment, Output, Reply, Tool, TurnEnd};
use aigit_agent::hosts::codex::Codex;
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
fn parse_session_start_and_turn_start_and_before_model() {
    let host = Codex;

    // 按 Codex Hooks 文档（SessionStartCommandInput）与旧版 adapters/spec.rs
    let session_payload = json!({
        "session_id": "thr_session_1",
        "transcript_path": "/tmp/rollout.jsonl",
        "cwd": "/work/repo",
        "hook_event_name": "SessionStart",
        "model": "gpt-codex",
        "source": "startup"
    });
    let ev = host
        .parse(Some("SessionStart"), &session_payload)
        .unwrap()
        .unwrap();
    assert_eq!(ev.host, "codex");
    assert_eq!(ev.moment, Moment::SessionStart);
    assert_eq!(ev.session.as_deref(), Some("thr_session_1"));
    assert_eq!(ev.cwd, Some(PathBuf::from("/work/repo")));
    assert_eq!(ev.tool, None);
    assert_eq!(ev.turn_end, None);
    assert_eq!(ev.session_source(), Some("startup"));
    assert_eq!(ev.raw, session_payload);

    // 按 Codex Hooks 文档（UserPromptSubmitCommandInput）与旧版 adapters/spec.rs
    let prompt_payload = json!({
        "session_id": "thr_session_1",
        "transcript_path": "/tmp/rollout.jsonl",
        "cwd": "/work/repo",
        "hook_event_name": "UserPromptSubmit",
        "turn_id": "turn_1",
        "prompt": "Fix the parser"
    });
    let ev = host.parse(None, &prompt_payload).unwrap().unwrap();
    assert_eq!(ev.moment, Moment::TurnStart);
    assert_eq!(ev.session.as_deref(), Some("thr_session_1"));
    assert_eq!(ev.cwd, Some(PathBuf::from("/work/repo")));
    assert_eq!(ev.tool, None);
    assert_eq!(ev.turn_end, None);

    // 按 codex-cli 0.173.0 HooksListResponse 枚举与公开文档（PreModelRequest，仅观测）
    let pre_model_payload = json!({
        "session_id": "thr_session_1",
        "cwd": "/work/repo",
        "hook_event_name": "PreModelRequest",
        "turn_id": "turn_1",
        "model": "gpt-codex"
    });
    let ev = host.parse(None, &pre_model_payload).unwrap().unwrap();
    assert_eq!(ev.moment, Moment::BeforeModel);
    assert_eq!(ev.tool, None);
    assert_eq!(ev.turn_end, None);
}

#[test]
fn parse_subagent_identity_and_previous_event_logs() {
    let child = Codex
        .parse(
            Some("PreToolUse"),
            &json!({
                "hook_event_name": "PreToolUse",
                "session_id": "thr-parent",
                "agent_id": "agent-child",
                "agent_type": "reviewer",
                "tool_name": "read_file",
                "tool_input": {"path": "src/lib.rs"}
            }),
        )
        .unwrap()
        .unwrap();
    assert_eq!(
        child.subagent.as_ref().unwrap().id.as_deref(),
        Some("agent-child")
    );
    assert_eq!(
        child.subagent.as_ref().unwrap().kind.as_deref(),
        Some("reviewer")
    );

    // Older event logs do not contain hook_name, subagent, or can_continue.
    let old_log = json!({
        "host": "codex",
        "moment": "turn_end",
        "session": "thr-parent",
        "cwd": "/work/repo",
        "tool": null,
        "turn_end": {"settled": true, "continued": false},
        "raw": {}
    });
    let restored: HookEvent = serde_json::from_value(old_log).unwrap();
    assert_eq!(restored.hook_name, "");
    assert_eq!(restored.subagent, None);
    let restored_turn_end = restored.turn_end.unwrap();
    assert_eq!(restored_turn_end.settled, Some(true));
    assert!(!restored_turn_end.can_continue);
}

#[test]
fn parse_pre_tool_use_edit_tools_and_apply_patch() {
    let host = Codex;

    // 按旧版 adapters/hosts/codex.rs 与 adapters/tests/agentic.rs、unified_pipeline.rs：
    // apply_patch 补丁在 tool_input.command 里，包含 Add/Update/Move/Delete
    let patch_cmd_payload = json!({
        "session_id": "thr_2",
        "cwd": "/work/repo",
        "hook_event_name": "PreToolUse",
        "turn_id": "turn_2",
        "tool_name": "apply_patch",
        "tool_use_id": "call_patch_1",
        "tool_input": {
            "command": "*** Begin Patch\n*** Update File: src/old.rs\n*** Move to: src/new.rs\n@@ -1 +1 @@\n-a\n+b\n*** Add File: src/added.rs\n+fn main() {}\n*** Delete File: src/removed.rs\n*** End Patch"
        }
    });
    let ev = host
        .parse(Some("PreToolUse"), &patch_cmd_payload)
        .unwrap()
        .unwrap();
    assert_eq!(ev.moment, Moment::BeforeTool);
    assert_eq!(
        ev.tool,
        Some(Tool {
            name: "apply_patch".into(),
            id: Some("call_patch_1".into()),
            writes: Some(vec![
                PathBuf::from("src/old.rs"),
                PathBuf::from("src/new.rs"),
                PathBuf::from("src/added.rs"),
                PathBuf::from("src/removed.rs"),
            ]),
            command: None,
            ok: None,
            background: false,
        })
    );

    // 按旧版 adapters/tests/agentic.rs 与 codex-rs ToolPayload::Custom { input }：
    // apply_patch 补丁在 tool_input.input 里，且支持路径含空格与去重
    let patch_input_payload = json!({
        "session_id": "thr_2",
        "cwd": "/work/repo",
        "hook_event_name": "PreToolUse",
        "tool_name": "apply_patch",
        "tool_use_id": "call_patch_2",
        "tool_input": {
            "input": "*** Add File: docs/a b.md\n+hello\n*** Update File: docs/a b.md\n"
        }
    });
    let ev = host.parse(None, &patch_input_payload).unwrap().unwrap();
    assert_eq!(
        ev.tool.as_ref().and_then(|t| t.writes.as_ref()),
        Some(&vec![PathBuf::from("docs/a b.md")])
    );

    // 按 Codex 社区示例：apply_patch 补丁在 tool_input.patch 里
    let patch_field_payload = json!({
        "hook_event_name": "PreToolUse",
        "tool_name": "apply_patch",
        "tool_input": {
            "patch": "*** Delete File: obsolete.txt"
        }
    });
    let ev = host.parse(None, &patch_field_payload).unwrap().unwrap();
    assert_eq!(
        ev.tool.as_ref().and_then(|t| t.writes.as_ref()),
        Some(&vec![PathBuf::from("obsolete.txt")])
    );

    // apply_patch 缺少可解析补丁时不能误报 Some(vec![])，应返回 None
    let patch_empty_payload = json!({
        "hook_event_name": "PreToolUse",
        "tool_name": "apply_patch",
        "tool_input": {}
    });
    let ev = host.parse(None, &patch_empty_payload).unwrap().unwrap();
    assert_eq!(ev.tool.unwrap().writes, None);

    // 按旧版 adapters/hosts/codex.rs 与 adapters/spec.rs：Claude 兼容编辑工具
    for (tool_name, tool_input, expected) in [
        (
            "Edit",
            json!({"file_path": "src/lib.rs"}),
            vec!["src/lib.rs"],
        ),
        ("Write", json!({"file_path": "a b.txt"}), vec!["a b.txt"]),
        (
            "NotebookEdit",
            json!({"notebook_path": "nb/demo.ipynb"}),
            vec!["nb/demo.ipynb"],
        ),
        (
            "MultiEdit",
            json!({"file_path": "src/main.rs", "edits": [{"path": "src/extra.rs"}]}),
            vec!["src/main.rs", "src/extra.rs"],
        ),
    ] {
        let payload = json!({
            "hook_event_name": "PreToolUse",
            "tool_name": tool_name,
            "tool_input": tool_input,
        });
        let ev = host.parse(None, &payload).unwrap().unwrap();
        let expected_paths: Vec<PathBuf> = expected.into_iter().map(PathBuf::from).collect();
        assert_eq!(ev.tool.unwrap().writes, Some(expected_paths));
    }
}

#[test]
fn parse_pre_tool_use_shell_readonly_and_unknown_tools() {
    let host = Codex;

    // 按 Codex Hooks 文档（PreToolUseCommandInput）：Bash 命令
    let bash_payload = json!({
        "session_id": "thr_3",
        "cwd": "/work/repo",
        "hook_event_name": "PreToolUse",
        "turn_id": "turn_3",
        "model": "gpt-codex",
        "tool_name": "Bash",
        "tool_use_id": "call_bash_1",
        "tool_input": {
            "command": "cargo test -p aigit-agent"
        }
    });
    let ev = host.parse(None, &bash_payload).unwrap().unwrap();
    assert_eq!(
        ev.tool,
        Some(Tool {
            name: "Bash".into(),
            id: Some("call_bash_1".into()),
            writes: None,
            command: Some("cargo test -p aigit-agent".into()),
            ok: None,
            background: false,
        })
    );

    // 后台 shell 命令（Claude/Codex 兼容字段）
    let bg_bash_payload = json!({
        "hook_event_name": "PreToolUse",
        "tool_name": "Bash",
        "tool_input": {
            "command": "cargo watch",
            "run_in_background": true
        }
    });
    let ev = host.parse(None, &bg_bash_payload).unwrap().unwrap();
    let tool = ev.tool.unwrap();
    assert!(tool.background);
    assert_eq!(tool.command.as_deref(), Some("cargo watch"));
    assert_eq!(tool.writes, None);

    // 按 Codex 工具定义：exec_command（使用 cmd）和旧版 shell（使用 argv 数组）
    let exec_payload = json!({
        "hook_event_name": "PreToolUse",
        "tool_name": "exec_command",
        "tool_input": { "cmd": "pytest -q" }
    });
    let ev = host.parse(None, &exec_payload).unwrap().unwrap();
    assert_eq!(ev.tool.unwrap().command.as_deref(), Some("pytest -q"));

    let argv_shell_payload = json!({
        "hook_event_name": "PreToolUse",
        "tool_name": "shell",
        "tool_input": { "command": ["bash", "-lc", "git status --short"] }
    });
    let ev = host.parse(None, &argv_shell_payload).unwrap().unwrap();
    assert_eq!(
        ev.tool.unwrap().command.as_deref(),
        Some("git status --short")
    );

    // 按旧版 adapters/tests/agentic.rs 与 Codex 本地只读工具列表：确定不写文件 -> Some(vec![])
    for ro_tool in [
        "read_file",
        "list_dir",
        "grep_files",
        "view_image",
        "Read",
        "Grep",
        "Glob",
    ] {
        let payload = json!({
            "hook_event_name": "PreToolUse",
            "tool_name": ro_tool,
            "tool_input": { "path": "src/lib.rs" }
        });
        let ev = host.parse(None, &payload).unwrap().unwrap();
        let tool = ev.tool.unwrap();
        assert_eq!(tool.writes, Some(vec![]), "expected {ro_tool} read-only");
        assert_eq!(tool.command, None);
    }

    // 按 Codex Hooks 文档：MCP 工具（mcp__server__tool）及未知工具无法判定是否写文件 -> None
    for unknown_tool in ["mcp__fs__write_file", "write_stdin", "custom_tool"] {
        let payload = json!({
            "hook_event_name": "PreToolUse",
            "tool_name": unknown_tool,
            "tool_input": { "path": "a.txt" }
        });
        let ev = host.parse(None, &payload).unwrap().unwrap();
        assert_eq!(ev.tool.unwrap().writes, None);
    }
}

#[test]
fn parse_post_tool_use_ok_and_background_variants() {
    let host = Codex;

    // 按 Codex PostToolUse 文档与旧版 adapters/spec.rs：结构化 exit_code = 0 -> Some(true)
    let ok_payload = json!({
        "session_id": "thr_4",
        "cwd": "/work/repo",
        "hook_event_name": "PostToolUse",
        "turn_id": "turn_4",
        "tool_name": "Bash",
        "tool_use_id": "call_post_1",
        "tool_input": { "command": "cargo test" },
        "tool_response": { "exit_code": 0, "stdout": "test result: ok", "stderr": "" }
    });
    let ev = host.parse(None, &ok_payload).unwrap().unwrap();
    assert_eq!(ev.moment, Moment::AfterTool);
    assert_eq!(
        ev.tool,
        Some(Tool {
            name: "Bash".into(),
            id: Some("call_post_1".into()),
            writes: None,
            command: Some("cargo test".into()),
            ok: Some(true),
            background: false,
        })
    );

    // 按旧版 adapters/spec.rs：metadata.exit_code 非 0 -> Some(false)
    let fail_payload = json!({
        "hook_event_name": "PostToolUse",
        "tool_name": "Bash",
        "tool_input": { "command": "cargo test" },
        "tool_response": { "output": "failed", "metadata": { "exit_code": 101 } }
    });
    let ev = host.parse(None, &fail_payload).unwrap().unwrap();
    assert_eq!(ev.tool.unwrap().ok, Some(false));

    // 按 openai/codex PostToolUse 公开文档（#24907 / #63283）：tool_response 为纯字符串时拿不准 -> None
    let string_resp_payload = json!({
        "hook_event_name": "PostToolUse",
        "tool_name": "Bash",
        "tool_input": { "command": "cargo test" },
        "tool_response": "running 3 tests\ntest result: ok"
    });
    let ev = host.parse(None, &string_resp_payload).unwrap().unwrap();
    assert_eq!(ev.tool.unwrap().ok, None);

    // 按 codex-rs post-tool-use schema：顶层 success 布尔值
    let top_success_payload = json!({
        "hook_event_name": "PostToolUse",
        "tool_name": "apply_patch",
        "tool_use_id": "call_patch_post",
        "tool_input": { "input": "*** Update File: src/lib.rs\n" },
        "tool_response": "Success. Updated src/lib.rs",
        "success": true
    });
    let ev = host.parse(None, &top_success_payload).unwrap().unwrap();
    let tool = ev.tool.unwrap();
    assert_eq!(tool.writes, Some(vec![PathBuf::from("src/lib.rs")]));
    assert_eq!(tool.ok, Some(true));

    // 中断的命令 -> ok: Some(false)
    let interrupted_payload = json!({
        "hook_event_name": "PostToolUse",
        "tool_name": "Bash",
        "tool_input": { "command": "sleep 60" },
        "tool_response": { "stdout": "", "interrupted": true }
    });
    let ev = host.parse(None, &interrupted_payload).unwrap().unwrap();
    assert_eq!(ev.tool.unwrap().ok, Some(false));

    // 后台运行的 exec_command（有 process_id 且无 exit_code）与 backgroundTaskId
    let bg_pty_payload = json!({
        "hook_event_name": "PostToolUse",
        "tool_name": "exec_command",
        "tool_input": { "cmd": "npm run dev" },
        "tool_response": { "process_id": 4242, "output": "listening..." }
    });
    let ev = host.parse(None, &bg_pty_payload).unwrap().unwrap();
    let tool = ev.tool.unwrap();
    assert!(tool.background);
    assert_eq!(tool.ok, None);

    let bg_task_payload = json!({
        "hook_event_name": "PostToolUse",
        "tool_name": "Bash",
        "tool_input": { "command": "tail -f app.log" },
        "tool_response": { "backgroundTaskId": "bg_1" }
    });
    let ev = host.parse(None, &bg_task_payload).unwrap().unwrap();
    assert!(ev.tool.unwrap().background);
}

#[test]
fn parse_stop_and_unrelated_and_invalid_payloads() {
    let host = Codex;

    // 按 Codex Hooks 文档（StopCommandInput）与旧版 adapters/spec.rs：正常结束
    let stop_payload = json!({
        "session_id": "thr_5",
        "transcript_path": "/tmp/rollout.jsonl",
        "cwd": "/work/repo",
        "hook_event_name": "Stop",
        "turn_id": "turn_5",
        "model": "gpt-codex",
        "permission_mode": "default",
        "stop_hook_active": false,
        "last_assistant_message": "Done."
    });
    let ev = host.parse(Some("Stop"), &stop_payload).unwrap().unwrap();
    assert_eq!(ev.moment, Moment::TurnEnd);
    assert_eq!(
        ev.turn_end,
        Some(TurnEnd {
            settled: None,
            can_continue: true,
            continued: false,
        })
    );

    // 按 Codex Stop 文档：stop_hook_active = true 表示这一轮本身是被 Stop hook 要求接着做的
    let stop_continued_payload = json!({
        "session_id": "thr_5",
        "cwd": "/work/repo",
        "hook_event_name": "Stop",
        "stop_hook_active": true,
        "last_assistant_message": "Resolved conflict."
    });
    let ev = host.parse(None, &stop_continued_payload).unwrap().unwrap();
    assert_eq!(
        ev.turn_end,
        Some(TurnEnd {
            settled: None,
            can_continue: true,
            continued: true,
        })
    );

    // Codex 报告被打断时有明确的未完成证据。
    let stop_unsettled = json!({
        "hook_event_name": "Stop",
        "stop_hook_active": false,
        "interrupted": true
    });
    let ev = host.parse(None, &stop_unsettled).unwrap().unwrap();
    assert_eq!(
        ev.turn_end,
        Some(TurnEnd {
            settled: Some(false),
            can_continue: true,
            continued: false,
        })
    );

    let stop_with_error = host
        .parse(
            Some("Stop"),
            &json!({"hook_event_name": "Stop", "error": "request failed"}),
        )
        .unwrap()
        .unwrap();
    assert_eq!(stop_with_error.turn_end.unwrap().settled, Some(false));

    let stop_with_background = host
        .parse(
            Some("Stop"),
            &json!({
                "hook_event_name": "Stop",
                "has_background_tasks": true
            }),
        )
        .unwrap()
        .unwrap();
    assert_eq!(stop_with_background.turn_end.unwrap().settled, Some(false));

    let stop_not_idle = host
        .parse(
            Some("Stop"),
            &json!({"hook_event_name": "Stop", "fully_idle": false}),
        )
        .unwrap()
        .unwrap();
    assert_eq!(stop_not_idle.turn_end.unwrap().settled, Some(false));

    // A complete empty activity inventory is affirmative evidence. The current
    // Codex Stop schema does not provide one, so ordinary Stop remains unknown.
    let stop_with_idle_inventory = host
        .parse(
            Some("Stop"),
            &json!({
                "hook_event_name": "Stop",
                "background_tasks": []
            }),
        )
        .unwrap()
        .unwrap();
    assert_eq!(
        stop_with_idle_inventory.turn_end.unwrap().settled,
        Some(true)
    );

    // payload 不带 hook_event_name 时，回退到命令行 <hook> 参数
    let cli_fallback = json!({
        "session_id": "thr_6",
        "cwd": "/work/repo",
        "stop_hook_active": false
    });
    let ev = host.parse(Some("Stop"), &cli_fallback).unwrap().unwrap();
    assert_eq!(ev.moment, Moment::TurnEnd);

    // 按 codex-cli 0.173.0 HooksListResponse：与本适配无关的 hook 返回 Ok(None)
    for unrelated in [
        "PostModelRequest",
        "PermissionRequest",
        "PreCompact",
        "PostCompact",
        "SubagentStart",
        "SubagentStop",
        "FutureUnknownEvent",
    ] {
        let payload = json!({
            "session_id": "thr_7",
            "cwd": "/work/repo",
            "hook_event_name": unrelated
        });
        assert_eq!(
            host.parse(None, &payload).unwrap(),
            None,
            "expected {unrelated} to be ignored"
        );
    }

    let session_end = host
        .parse(
            Some("SessionEnd"),
            &json!({"hook_event_name": "SessionEnd", "session_id": "thr-ended"}),
        )
        .unwrap()
        .unwrap();
    assert_eq!(session_end.moment, Moment::SessionEnd);

    let interrupted = host
        .parse(
            Some("Interrupt"),
            &json!({"hook_event_name": "Interrupt", "session_id": "thr-cut"}),
        )
        .unwrap()
        .unwrap();
    assert_eq!(interrupted.moment, Moment::TurnEnd);
    assert_eq!(interrupted.turn_end.as_ref().unwrap().settled, Some(false));
    let continue_reply = Reply::Continue {
        reason: "retry".into(),
    };
    assert!(!host.can_reply(&interrupted, &continue_reply));
    assert_eq!(host.render(&interrupted, &continue_reply), Output::quiet());

    // 非法输入返回 Err
    assert!(host.parse(None, &json!(["not", "object"])).is_err());
    assert!(host.parse(None, &json!({"session_id": "s"})).is_err());
    assert!(host.parse(None, &json!({"hook_event_name": ""})).is_err());
    assert!(host.parse(None, &json!({"hook_event_name": 123})).is_err());
    assert!(
        host.parse(
            None,
            &json!({"hook_event_name": "SessionStart", "session_id": 42})
        )
        .is_err()
    );
    assert!(
        host.parse(None, &json!({"hook_event_name": "PreToolUse"}))
            .is_err()
    );
    assert!(
        host.parse(
            None,
            &json!({"hook_event_name": "PreToolUse", "tool_name": "Bash", "tool_input": [1, 2]})
        )
        .is_err()
    );
    assert!(
        host.parse(
            None,
            &json!({"hook_event_name": "Stop", "stop_hook_active": "yes"})
        )
        .is_err()
    );
}

#[test]
fn can_reply_and_render_cover_all_moments_and_replies() {
    let host = Codex;
    let event_for = |moment: Moment| HookEvent {
        host: "codex".into(),
        moment,
        hook_name: String::new(),
        session: Some("thr_render".into()),
        subagent: None,
        cwd: Some(PathBuf::from("/work/repo")),
        tool: None,
        turn_end: (moment == Moment::TurnEnd).then_some(TurnEnd {
            settled: Some(true),
            can_continue: true,
            continued: false,
        }),
        raw: json!({}),
    };

    // 1. SessionStart -> Context（按 Codex Hooks 文档与旧版 adapters/spec.rs）
    let ev = event_for(Moment::SessionStart);
    let reply = Reply::Context {
        text: "请按步骤提交".into(),
    };
    assert!(host.can_reply(&ev, &reply));
    let out = host.render(&ev, &reply);
    assert_eq!(out.code, 0);
    assert!(out.stderr.is_empty());
    assert_eq!(
        serde_json::from_str::<Value>(&out.stdout).unwrap(),
        json!({
            "hookSpecificOutput": {
                "hookEventName": "SessionStart",
                "additionalContext": "请按步骤提交"
            }
        })
    );

    // 2. TurnStart (UserPromptSubmit) -> Context
    let ev = event_for(Moment::TurnStart);
    let reply = Reply::Context {
        text: "主干已更新".into(),
    };
    assert!(host.can_reply(&ev, &reply));
    let out = host.render(&ev, &reply);
    assert_eq!(out.code, 0);
    assert_eq!(
        serde_json::from_str::<Value>(&out.stdout).unwrap(),
        json!({
            "hookSpecificOutput": {
                "hookEventName": "UserPromptSubmit",
                "additionalContext": "主干已更新"
            }
        })
    );

    // 3. BeforeTool (PreToolUse) -> Deny 与 Context
    let ev = event_for(Moment::BeforeTool);
    let deny = Reply::Deny {
        reason: "src/lib.rs 与主干冲突，请先合并主干".into(),
    };
    assert!(host.can_reply(&ev, &deny));
    let out = host.render(&ev, &deny);
    assert_eq!(out.code, 0);
    assert!(out.stderr.is_empty());
    assert_eq!(
        serde_json::from_str::<Value>(&out.stdout).unwrap(),
        json!({
            "hookSpecificOutput": {
                "hookEventName": "PreToolUse",
                "permissionDecision": "deny",
                "permissionDecisionReason": "src/lib.rs 与主干冲突，请先合并主干"
            }
        })
    );

    let pre_ctx = Reply::Context {
        text: "另一个改动也在改 src/lib.rs".into(),
    };
    assert!(host.can_reply(&ev, &pre_ctx));
    let out = host.render(&ev, &pre_ctx);
    assert_eq!(out.code, 0);
    assert_eq!(
        serde_json::from_str::<Value>(&out.stdout).unwrap(),
        json!({
            "hookSpecificOutput": {
                "hookEventName": "PreToolUse",
                "additionalContext": "另一个改动也在改 src/lib.rs"
            }
        })
    );

    // 4. AfterTool (PostToolUse) -> Context
    let ev = event_for(Moment::AfterTool);
    let post_ctx = Reply::Context {
        text: "主干刚并进目录，src/a.rs 已更新".into(),
    };
    assert!(host.can_reply(&ev, &post_ctx));
    let out = host.render(&ev, &post_ctx);
    assert_eq!(out.code, 0);
    assert_eq!(
        serde_json::from_str::<Value>(&out.stdout).unwrap(),
        json!({
            "hookSpecificOutput": {
                "hookEventName": "PostToolUse",
                "additionalContext": "主干刚并进目录，src/a.rs 已更新"
            }
        })
    );

    // 5. TurnEnd (Stop) -> Continue（按 Codex Stop 文档与旧版 adapters/spec.rs：平铺 decision=block）
    let ev = event_for(Moment::TurnEnd);
    let cont = Reply::Continue {
        reason: "落地失败，请先解决冲突".into(),
    };
    assert!(host.can_reply(&ev, &cont));
    let out = host.render(&ev, &cont);
    assert_eq!(out.code, 0);
    assert!(out.stderr.is_empty());
    assert_eq!(
        serde_json::from_str::<Value>(&out.stdout).unwrap(),
        json!({
            "decision": "block",
            "reason": "落地失败，请先解决冲突"
        })
    );

    // 6. 所有不支持的组合、Reply::Nothing、空文本一律静默（Output::quiet()）
    let all_moments = [
        Moment::SessionStart,
        Moment::SessionEnd,
        Moment::TurnStart,
        Moment::BeforeModel,
        Moment::BeforeTool,
        Moment::AfterTool,
        Moment::TurnEnd,
    ];
    let all_replies = [
        Reply::Nothing,
        Reply::Deny {
            reason: "blocked".into(),
        },
        Reply::Context {
            text: "note".into(),
        },
        Reply::Continue {
            reason: "keep going".into(),
        },
    ];
    for moment in all_moments {
        let ev = event_for(moment);
        assert!(host.can_reply(&ev, &Reply::Nothing));
        assert_eq!(host.render(&ev, &Reply::Nothing), Output::quiet());

        for reply in &all_replies {
            if !host.can_reply(&ev, reply) {
                assert_eq!(
                    host.render(&ev, reply),
                    Output::quiet(),
                    "unsupported ({moment:?}, {reply:?}) must render quiet"
                );
            }
        }
    }

    assert!(!host.can_reply(
        &event_for(Moment::BeforeModel),
        &Reply::Context {
            text: "ignored".into()
        }
    ));
    assert!(!host.can_reply(
        &event_for(Moment::TurnEnd),
        &Reply::Context {
            text: "not allowed on Stop".into()
        }
    ));
    assert_eq!(
        host.render(
            &event_for(Moment::AfterTool),
            &Reply::Context {
                text: String::new()
            }
        ),
        Output::quiet()
    );
}

#[test]
fn end_to_end_binary_logs_event_and_renders_reply() {
    let tmp = TempDirGuard(make_temp_dir("e2e"));
    let log_path = tmp.0.join("events.jsonl");
    let bin = env!("CARGO_BIN_EXE_aigit-agent");

    // 1. PreToolUse (apply_patch) + Reply::Deny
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
    let reply_json = serde_json::to_string(&Reply::Deny {
        reason: "src/lib.rs 与主干冲突".into(),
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
                "permissionDecision": "deny",
                "permissionDecisionReason": "src/lib.rs 与主干冲突"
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
            settled: None,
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
        .join("packages")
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
    assert_eq!(hooks.len(), 7, "expected 7 plugin hooks, got: {hooks:?}");
    for (event_name, expected_cmd) in [
        ("sessionStart", "aigit-agent hook codex SessionStart"),
        (
            "userPromptSubmit",
            "aigit-agent hook codex UserPromptSubmit",
        ),
        ("preToolUse", "aigit-agent hook codex PreToolUse"),
        ("postToolUse", "aigit-agent hook codex PostToolUse"),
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
