//! Tests for the Claude Code host adapter, CLI end-to-end hook flow,
//! and offline validation of `packages/claude/`.

use aigit_agent::contract::{HookEvent, Host, Moment, Output, Reply, TurnEnd};
use aigit_agent::hosts::claude::Claude;
use serde_json::{Value, json};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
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
fn parse_session_start() {
    // 按官方文档 code.claude.com/docs/en/hooks#sessionstart-input
    let payload = json!({
        "session_id": "abc123",
        "transcript_path": "/Users/dev/.claude/projects/demo/00893aaf.jsonl",
        "cwd": "/work/demo",
        "hook_event_name": "SessionStart",
        "source": "resume",
        "model": "claude-opus-5",
        "seconds_since_last_response": 5400,
        "context_tokens": 182340,
        "prompt_cache_likely_expired": true,
        "estimated_cache_write_usd": 1.1396
    });

    let event = Claude
        .parse(Some("SessionStart"), &payload)
        .expect("parse SessionStart")
        .expect("SessionStart is handled");

    assert_eq!(event.host, "claude");
    assert_eq!(event.moment, Moment::SessionStart);
    assert_eq!(event.session.as_deref(), Some("abc123"));
    assert_eq!(event.cwd.as_deref(), Some(Path::new("/work/demo")));
    assert!(event.tool.is_none());
    assert!(event.turn_end.is_none());
    assert_eq!(event.raw, payload);

    // 压缩后重新开始会话（source = "compact"），同属 SessionStart。
    let compact = json!({
        "session_id": "abc123",
        "cwd": "/work/demo",
        "hook_event_name": "SessionStart",
        "source": "compact"
    });
    let compact_ev = Claude.parse(None, &compact).unwrap().unwrap();
    assert_eq!(compact_ev.moment, Moment::SessionStart);
}

#[test]
fn parse_user_prompt_submit() {
    // 按官方文档 code.claude.com/docs/en/hooks#userpromptsubmit-input
    let payload = json!({
        "session_id": "abc123",
        "transcript_path": "/Users/dev/.claude/projects/demo/00893aaf.jsonl",
        "cwd": "/work/demo",
        "permission_mode": "default",
        "hook_event_name": "UserPromptSubmit",
        "prompt": "Write a function to calculate the factorial of a number"
    });

    let event = Claude
        .parse(Some("UserPromptSubmit"), &payload)
        .expect("parse UserPromptSubmit")
        .expect("UserPromptSubmit is handled");

    assert_eq!(event.host, "claude");
    assert_eq!(event.moment, Moment::TurnStart);
    assert_eq!(event.session.as_deref(), Some("abc123"));
    assert_eq!(event.cwd.as_deref(), Some(Path::new("/work/demo")));
    assert!(event.tool.is_none());
    assert!(event.turn_end.is_none());
}

#[test]
fn parse_pre_tool_use_edit_read_shell_and_unknown_tools() {
    // 1. Write（按官方文档 code.claude.com/docs/en/hooks#pretooluse-input）
    let write_ev = Claude
        .parse(
            Some("PreToolUse"),
            &json!({
                "session_id": "s-1",
                "cwd": "/work/demo",
                "hook_event_name": "PreToolUse",
                "tool_name": "Write",
                "tool_use_id": "toolu_write_1",
                "tool_input": {
                    "file_path": "/work/demo/src/lib.rs",
                    "content": "pub fn hi() {}\n"
                }
            }),
        )
        .unwrap()
        .unwrap();
    assert_eq!(write_ev.moment, Moment::BeforeTool);
    let tool = write_ev.tool.unwrap();
    assert_eq!(tool.name, "Write");
    assert_eq!(tool.id.as_deref(), Some("toolu_write_1"));
    assert_eq!(
        tool.writes,
        Some(vec![PathBuf::from("/work/demo/src/lib.rs")])
    );
    assert_eq!(tool.command, None);
    assert_eq!(tool.ok, None);
    assert!(!tool.background);

    // 2. Edit / MultiEdit / NotebookEdit（按官方文档与旧版 ref/crates/aigit-client/src/adapters/hosts/claude.rs）
    let edit_ev = Claude
        .parse(
            None,
            &json!({
                "hook_event_name": "PreToolUse",
                "tool_name": "Edit",
                "tool_input": {
                    "file_path": "/work/demo/src/main.rs",
                    "old_string": "a",
                    "new_string": "b"
                }
            }),
        )
        .unwrap()
        .unwrap();
    assert_eq!(
        edit_ev.tool.unwrap().writes,
        Some(vec![PathBuf::from("/work/demo/src/main.rs")])
    );

    let multi_edit_ev = Claude
        .parse(
            None,
            &json!({
                "hook_event_name": "PreToolUse",
                "tool_name": "MultiEdit",
                "tool_input": {
                    "file_path": "/work/demo/src/a.rs",
                    "edits": [{"old_string": "x", "new_string": "y"}]
                }
            }),
        )
        .unwrap()
        .unwrap();
    assert_eq!(
        multi_edit_ev.tool.unwrap().writes,
        Some(vec![PathBuf::from("/work/demo/src/a.rs")])
    );

    let nb_ev = Claude
        .parse(
            None,
            &json!({
                "hook_event_name": "PreToolUse",
                "tool_name": "NotebookEdit",
                "tool_input": {
                    "notebook_path": "/work/demo/exp.ipynb",
                    "new_source": "print(1)"
                }
            }),
        )
        .unwrap()
        .unwrap();
    assert_eq!(
        nb_ev.tool.unwrap().writes,
        Some(vec![PathBuf::from("/work/demo/exp.ipynb")])
    );

    // 写文件工具缺路径时填 None，不能误报 Some(vec![])。
    let edit_no_path = Claude
        .parse(
            None,
            &json!({
                "hook_event_name": "PreToolUse",
                "tool_name": "Edit",
                "tool_input": {}
            }),
        )
        .unwrap()
        .unwrap();
    assert_eq!(edit_no_path.tool.unwrap().writes, None);

    // 3. 确定不写文件的内置工具（按官方文档 tools-reference.md 与旧版 ref/tests/agentic.rs）
    for tool_name in [
        "Read",
        "Glob",
        "Grep",
        "LS",
        "WebFetch",
        "WebSearch",
        "LSP",
        "AskUserQuestion",
        "TaskList",
        "TodoWrite",
        "ToolSearch",
    ] {
        let ev = Claude
            .parse(
                None,
                &json!({
                    "hook_event_name": "PreToolUse",
                    "tool_name": tool_name,
                    "tool_input": {"file_path": "/work/demo/src/lib.rs"}
                }),
            )
            .unwrap()
            .unwrap();
        let t = ev.tool.unwrap();
        assert_eq!(
            t.writes,
            Some(vec![]),
            "read-only tool {tool_name} should report Some(vec![])"
        );
        assert_eq!(t.command, None);
        assert!(!t.background);
    }

    // 4. Bash 前台与后台（按官方文档 hooks.md#common-input-fields）
    let bash_fg = Claude
        .parse(
            None,
            &json!({
                "session_id": "abc123",
                "cwd": "/work/demo",
                "hook_event_name": "PreToolUse",
                "tool_name": "Bash",
                "tool_use_id": "toolu_01ABC123",
                "tool_input": {
                    "command": "npm test",
                    "description": "Run test suite",
                    "timeout": 120000,
                    "run_in_background": false
                }
            }),
        )
        .unwrap()
        .unwrap();
    let t = bash_fg.tool.unwrap();
    assert_eq!(t.name, "Bash");
    assert_eq!(t.id.as_deref(), Some("toolu_01ABC123"));
    assert_eq!(t.writes, None);
    assert_eq!(t.command.as_deref(), Some("npm test"));
    assert_eq!(t.ok, None);
    assert!(!t.background);

    let bash_bg = Claude
        .parse(
            None,
            &json!({
                "hook_event_name": "PreToolUse",
                "tool_name": "Bash",
                "tool_input": {
                    "command": "npm run dev",
                    "run_in_background": true
                }
            }),
        )
        .unwrap()
        .unwrap();
    let t = bash_bg.tool.unwrap();
    assert_eq!(t.writes, None);
    assert_eq!(t.command.as_deref(), Some("npm run dev"));
    assert!(t.background);

    // 5. PowerShell 与 Monitor（按官方文档 hooks.md#powershell 与 tools-reference.md#monitor-tool）
    let ps = Claude
        .parse(
            None,
            &json!({
                "hook_event_name": "PreToolUse",
                "tool_name": "PowerShell",
                "tool_input": {
                    "command": "cargo test",
                    "run_in_background": false
                }
            }),
        )
        .unwrap()
        .unwrap();
    let t = ps.tool.unwrap();
    assert_eq!(t.writes, None);
    assert_eq!(t.command.as_deref(), Some("cargo test"));
    assert!(!t.background);

    let monitor = Claude
        .parse(
            None,
            &json!({
                "hook_event_name": "PreToolUse",
                "tool_name": "Monitor",
                "tool_input": {
                    "description": "watch logs",
                    "command": "tail -f app.log",
                    "timeout_ms": 60000
                }
            }),
        )
        .unwrap()
        .unwrap();
    let t = monitor.tool.unwrap();
    assert_eq!(t.writes, None);
    assert_eq!(t.command.as_deref(), Some("tail -f app.log"));
    assert!(t.background);

    // 6. Agent（子 agent 可能写文件）与未知 / MCP 工具（按旧版 ref/tests/unlisted_tools.rs）
    let agent_bg = Claude
        .parse(
            None,
            &json!({
                "hook_event_name": "PreToolUse",
                "tool_name": "Agent",
                "tool_input": {
                    "description": "Refactor module",
                    "prompt": "Edit foo.rs",
                    "run_in_background": true
                }
            }),
        )
        .unwrap()
        .unwrap();
    let t = agent_bg.tool.unwrap();
    assert_eq!(t.writes, None);
    assert!(t.background);

    let mcp = Claude
        .parse(
            None,
            &json!({
                "hook_event_name": "PreToolUse",
                "session_id": "sess-n8",
                "tool_use_id": "c1",
                "tool_name": "mcp__fs__write",
                "tool_input": {}
            }),
        )
        .unwrap()
        .unwrap();
    let t = mcp.tool.unwrap();
    assert_eq!(t.writes, None);
    assert_eq!(t.command, None);
    assert!(!t.background);
}

#[test]
fn parse_post_tool_use_variants() {
    // 1. Write 成功（按官方文档 code.claude.com/docs/en/hooks#posttooluse-input）
    let write_ok = Claude
        .parse(
            Some("PostToolUse"),
            &json!({
                "session_id": "abc123",
                "transcript_path": "/Users/dev/.claude/projects/demo/00893aaf.jsonl",
                "cwd": "/work/demo",
                "permission_mode": "default",
                "hook_event_name": "PostToolUse",
                "tool_name": "Write",
                "tool_input": {
                    "file_path": "/work/demo/file.txt",
                    "content": "file content"
                },
                "tool_response": {
                    "filePath": "/work/demo/file.txt",
                    "type": "create"
                },
                "tool_use_id": "toolu_01ABC123",
                "duration_ms": 12
            }),
        )
        .unwrap()
        .unwrap();
    assert_eq!(write_ok.moment, Moment::AfterTool);
    let t = write_ok.tool.unwrap();
    assert_eq!(t.writes, Some(vec![PathBuf::from("/work/demo/file.txt")]));
    assert_eq!(t.ok, Some(true));
    assert!(!t.background);

    // 2. Bash 前台成功且无 exit_code（按旧版 ref/tests/unified_pipeline.rs 与 ref/hosts/claude.rs）
    let bash_ok = Claude
        .parse(
            None,
            &json!({
                "hook_event_name": "PostToolUse",
                "session_id": "s-1",
                "tool_use_id": "u-1",
                "tool_name": "Bash",
                "tool_input": {"command": "cargo test"},
                "tool_response": {
                    "stdout": "test result: ok.",
                    "stderr": "",
                    "interrupted": false,
                    "backgroundTaskId": null
                }
            }),
        )
        .unwrap()
        .unwrap();
    let t = bash_ok.tool.unwrap();
    assert_eq!(t.command.as_deref(), Some("cargo test"));
    assert_eq!(t.writes, None);
    assert_eq!(t.ok, Some(true));
    assert!(!t.background);

    // 3. Bash 被打断（interrupted: true）-> ok = Some(false)
    let bash_interrupted = Claude
        .parse(
            None,
            &json!({
                "hook_event_name": "PostToolUse",
                "tool_name": "Bash",
                "tool_input": {"command": "cargo test"},
                "tool_response": {
                    "stdout": "",
                    "stderr": "",
                    "interrupted": true
                }
            }),
        )
        .unwrap()
        .unwrap();
    assert_eq!(bash_interrupted.tool.unwrap().ok, Some(false));

    // 4. Bash 超时转入后台（按官方文档 agent-sdk/typescript#bash）-> background = true, ok = None
    let bash_bg = Claude
        .parse(
            None,
            &json!({
                "hook_event_name": "PostToolUse",
                "tool_name": "Bash",
                "tool_input": {"command": "cargo test"},
                "tool_response": {
                    "stdout": "running...",
                    "stderr": "",
                    "interrupted": false,
                    "backgroundTaskId": "bg-42",
                    "timedOutAfterMs": 120000
                }
            }),
        )
        .unwrap()
        .unwrap();
    let t = bash_bg.tool.unwrap();
    assert!(t.background);
    assert_eq!(t.ok, None);

    // 5. Bash 显式带 exit_code / metadata.exit_code（按旧版 ref/spec.rs）
    let bash_exit_zero = Claude
        .parse(
            None,
            &json!({
                "hook_event_name": "PostToolUse",
                "tool_name": "Bash",
                "tool_input": {"command": "pytest"},
                "tool_response": {"exit_code": 0}
            }),
        )
        .unwrap()
        .unwrap();
    assert_eq!(bash_exit_zero.tool.unwrap().ok, Some(true));

    let bash_exit_nonzero = Claude
        .parse(
            None,
            &json!({
                "hook_event_name": "PostToolUse",
                "tool_name": "Bash",
                "tool_input": {"command": "pytest"},
                "tool_response": {"metadata": {"exit_code": 1}}
            }),
        )
        .unwrap()
        .unwrap();
    assert_eq!(bash_exit_nonzero.tool.unwrap().ok, Some(false));

    // 6. Bash 响应为空对象 -> 拿不准，ok = None
    let bash_empty = Claude
        .parse(
            None,
            &json!({
                "hook_event_name": "PostToolUse",
                "tool_name": "Bash",
                "tool_input": {"command": "echo hi"},
                "tool_response": {}
            }),
        )
        .unwrap()
        .unwrap();
    assert_eq!(bash_empty.tool.unwrap().ok, None);

    // 7. 托管配置下 PostToolUse 收到失败的内置工具（按官方文档 hooks.md#posttooluse-input：tool_response 为字符串）
    let managed_fail = Claude
        .parse(
            None,
            &json!({
                "hook_event_name": "PostToolUse",
                "tool_name": "Bash",
                "tool_input": {"command": "false"},
                "tool_response": "Exit code 1"
            }),
        )
        .unwrap()
        .unwrap();
    assert_eq!(managed_fail.tool.unwrap().ok, Some(false));

    // 8. Agent 子 agent 后台启动 vs 前台完成（按官方文档 hooks.md#agent）
    let agent_async = Claude
        .parse(
            None,
            &json!({
                "hook_event_name": "PostToolUse",
                "tool_name": "Agent",
                "tool_input": {"description": "scan", "prompt": "check"},
                "tool_response": {
                    "status": "async_launched",
                    "agentId": "a4d2c8f1"
                }
            }),
        )
        .unwrap()
        .unwrap();
    let t = agent_async.tool.unwrap();
    assert!(t.background);
    assert_eq!(t.ok, None);

    let agent_done = Claude
        .parse(
            None,
            &json!({
                "hook_event_name": "PostToolUse",
                "tool_name": "Agent",
                "tool_input": {"description": "scan", "prompt": "check"},
                "tool_response": {
                    "status": "completed",
                    "agentId": "a4d2c8f1",
                    "content": [{"type": "text", "text": "done"}]
                }
            }),
        )
        .unwrap()
        .unwrap();
    let t = agent_done.tool.unwrap();
    assert!(!t.background);
    assert_eq!(t.ok, Some(true));

    // 9. MCP 工具返回字符串（按官方文档 hooks.md#posttooluse-decision-control）
    let mcp_ok = Claude
        .parse(
            None,
            &json!({
                "hook_event_name": "PostToolUse",
                "tool_name": "mcp__db__query",
                "tool_input": {"sql": "SELECT 1"},
                "tool_response": "1 row"
            }),
        )
        .unwrap()
        .unwrap();
    let t = mcp_ok.tool.unwrap();
    assert_eq!(t.writes, None);
    assert_eq!(t.ok, Some(true));
}

#[test]
fn parse_post_tool_use_failure() {
    // 按官方文档 code.claude.com/docs/en/hooks#posttoolusefailure-input
    let payload = json!({
        "session_id": "abc123",
        "transcript_path": "/Users/dev/.claude/projects/demo/00893aaf.jsonl",
        "cwd": "/work/demo",
        "permission_mode": "default",
        "hook_event_name": "PostToolUseFailure",
        "tool_name": "Bash",
        "tool_input": {
            "command": "npm test",
            "description": "Run test suite",
            "run_in_background": true
        },
        "tool_use_id": "toolu_01ABC123",
        "error": "Exit code 1\nError: Cannot find module 'express'",
        "is_interrupt": false,
        "duration_ms": 4187
    });

    let event = Claude
        .parse(Some("PostToolUseFailure"), &payload)
        .expect("parse PostToolUseFailure")
        .expect("PostToolUseFailure is handled");

    assert_eq!(event.moment, Moment::AfterTool);
    assert_eq!(event.session.as_deref(), Some("abc123"));
    assert_eq!(event.cwd.as_deref(), Some(Path::new("/work/demo")));
    let t = event.tool.unwrap();
    assert_eq!(t.name, "Bash");
    assert_eq!(t.id.as_deref(), Some("toolu_01ABC123"));
    assert_eq!(t.writes, None);
    assert_eq!(t.command.as_deref(), Some("npm test"));
    assert_eq!(t.ok, Some(false));
    assert!(!t.background);
}

#[test]
fn parse_stop_variants() {
    // 1. 后台任务仍在跑、且由上一轮 Stop hook 续行（按官方文档 code.claude.com/docs/en/hooks#stop-input）
    let active_bg = Claude
        .parse(
            Some("Stop"),
            &json!({
                "session_id": "abc123",
                "transcript_path": "~/.claude/projects/demo/00893aaf.jsonl",
                "cwd": "/work/demo",
                "permission_mode": "default",
                "hook_event_name": "Stop",
                "stop_hook_active": true,
                "last_assistant_message": "I've completed the refactoring.",
                "background_tasks": [
                    {
                        "id": "task-001",
                        "type": "shell",
                        "status": "running",
                        "description": "tail logs",
                        "command": "tail -f /var/log/syslog"
                    }
                ],
                "session_crons": [
                    {
                        "id": "cron-001",
                        "schedule": "0 9 * * 1-5",
                        "recurring": true,
                        "prompt": "check the build"
                    }
                ]
            }),
        )
        .unwrap()
        .unwrap();
    assert_eq!(active_bg.moment, Moment::TurnEnd);
    assert_eq!(
        active_bg.turn_end,
        Some(TurnEnd {
            settled: Some(false),
            can_continue: true,
            continued: true,
        })
    );

    // 2. 没有后台任务（仅有定时任务 session_crons 仍算 settled）
    let settled = Claude
        .parse(
            Some("Stop"),
            &json!({
                "session_id": "abc123",
                "cwd": "/work/demo",
                "hook_event_name": "Stop",
                "stop_hook_active": false,
                "last_assistant_message": "Done.",
                "background_tasks": [],
                "session_crons": [
                    {
                        "id": "cron-001",
                        "schedule": "0 9 * * 1-5",
                        "recurring": true,
                        "prompt": "check the build"
                    }
                ]
            }),
        )
        .unwrap()
        .unwrap();
    assert_eq!(
        settled.turn_end,
        Some(TurnEnd {
            settled: Some(true),
            can_continue: true,
            continued: false,
        })
    );

    // 3. 旧版 payload 不含 background_tasks 字段，无法判断后台是否已清空。
    let legacy = Claude
        .parse(
            None,
            &json!({
                "hook_event_name": "Stop",
                "session_id": "s-legacy",
                "stop_hook_active": false
            }),
        )
        .unwrap()
        .unwrap();
    assert_eq!(
        legacy.turn_end,
        Some(TurnEnd {
            settled: None,
            can_continue: true,
            continued: false,
        })
    );
}

#[test]
fn parse_unrelated_hooks_return_none() {
    // 按官方文档 code.claude.com/docs/en/hooks#hook-lifecycle
    for name in [
        "SubagentStart",
        "SubagentStop",
        "PreCompact",
        "PostCompact",
        "PostToolBatch",
        "Notification",
        "PermissionRequest",
        "PermissionDenied",
        "TaskCreated",
        "TaskCompleted",
        "TeammateIdle",
        "FileChanged",
        "CwdChanged",
        "FutureUnknownEvent",
    ] {
        let payload = json!({
            "session_id": "abc123",
            "cwd": "/work/demo",
            "hook_event_name": name
        });
        assert_eq!(
            Claude.parse(Some(name), &payload),
            Ok(None),
            "unrelated event {name} should return Ok(None)"
        );
    }

    let stop_failure = Claude
        .parse(
            Some("StopFailure"),
            &json!({"hook_event_name": "StopFailure", "session_id": "s-api-error"}),
        )
        .unwrap()
        .unwrap();
    assert_eq!(stop_failure.moment, Moment::TurnEnd);
    assert_eq!(
        stop_failure.turn_end,
        Some(TurnEnd {
            settled: Some(false),
            can_continue: false,
            continued: false,
        })
    );
    let reply = Reply::Continue {
        reason: "retry".into(),
    };
    assert!(!Claude.can_reply(&stop_failure, &reply));
    assert_eq!(Claude.render(&stop_failure, &reply), Output::quiet());

    let session_end = Claude
        .parse(
            Some("SessionEnd"),
            &json!({"hook_event_name": "SessionEnd", "session_id": "s-ended"}),
        )
        .unwrap()
        .unwrap();
    assert_eq!(session_end.moment, Moment::SessionEnd);
}

#[test]
fn parse_cli_hook_fallback_and_validation_errors() {
    // 当 payload 缺少 hook_event_name 时，回退使用命令行参数 hook。
    let via_arg = Claude
        .parse(Some("Stop"), &json!({"session_id": "s-1"}))
        .unwrap()
        .unwrap();
    assert_eq!(via_arg.moment, Moment::TurnEnd);

    // 输入不对返回 Err(原因)。
    assert!(Claude.parse(None, &json!(["not", "object"])).is_err());
    assert!(Claude.parse(None, &json!("hello")).is_err());
    assert!(Claude.parse(None, &json!({})).is_err());
    assert!(Claude.parse(None, &json!({"hook_event_name": ""})).is_err());
    assert!(Claude.parse(None, &json!({"hook_event_name": 42})).is_err());
    assert!(
        Claude
            .parse(None, &json!({"hook_event_name": "PreToolUse"}))
            .is_err()
    );
    assert!(
        Claude
            .parse(
                None,
                &json!({"hook_event_name": "PreToolUse", "tool_name": "Edit", "tool_input": []})
            )
            .is_err()
    );
    assert!(
        Claude
            .parse(
                None,
                &json!({"hook_event_name": "SessionStart", "session_id": 123})
            )
            .is_err()
    );
    assert!(
        Claude
            .parse(
                None,
                &json!({"hook_event_name": "Stop", "stop_hook_active": "yes"})
            )
            .is_err()
    );
    assert!(
        Claude
            .parse(
                None,
                &json!({"hook_event_name": "Stop", "background_tasks": {}})
            )
            .is_err()
    );
}

#[test]
fn can_reply_and_render_cover_all_moments_and_replies() {
    let nothing = Reply::Nothing;
    let deny = Reply::Deny {
        reason: "src/lib.rs 与主干冲突".into(),
    };
    let context = Reply::Context {
        text: "主干已并入 src/a.rs，改前请重读".into(),
    };
    let cont = Reply::Continue {
        reason: "落地未成功，请先解决冲突".into(),
    };

    let all_moments = [
        Moment::SessionStart,
        Moment::SessionEnd,
        Moment::TurnStart,
        Moment::BeforeModel,
        Moment::BeforeTool,
        Moment::AfterTool,
        Moment::TurnEnd,
    ];

    let make_event = |moment: Moment, raw: Value| HookEvent {
        host: "claude".into(),
        moment,
        hook_name: raw
            .get("hook_event_name")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .into(),
        session: Some("s-1".into()),
        subagent: None,
        cwd: Some(PathBuf::from("/work/demo")),
        tool: None,
        turn_end: (moment == Moment::TurnEnd).then_some(TurnEnd {
            settled: Some(false),
            can_continue: true,
            continued: false,
        }),
        raw,
    };

    for moment in all_moments {
        let event = make_event(moment, json!({}));
        assert!(Claude.can_reply(&event, &nothing));
        assert_eq!(
            Claude.can_reply(&event, &deny),
            moment == Moment::BeforeTool,
            "Deny capability mismatch for {moment:?}"
        );
        assert_eq!(
            Claude.can_reply(&event, &context),
            matches!(
                moment,
                Moment::SessionStart | Moment::TurnStart | Moment::BeforeTool | Moment::AfterTool
            ),
            "Context capability mismatch for {moment:?}"
        );
        assert_eq!(
            Claude.can_reply(&event, &cont),
            moment == Moment::TurnEnd,
            "Continue capability mismatch for {moment:?}"
        );
    }

    // 1. SessionStart + Context（按官方文档 hooks.md#sessionstart-decision-control）
    let out = Claude.render(
        &make_event(
            Moment::SessionStart,
            json!({"hook_event_name": "SessionStart"}),
        ),
        &context,
    );
    assert_eq!(out.code, 0);
    assert!(out.stderr.is_empty());
    assert_eq!(
        serde_json::from_str::<Value>(&out.stdout).unwrap(),
        json!({
            "hookSpecificOutput": {
                "hookEventName": "SessionStart",
                "additionalContext": "主干已并入 src/a.rs，改前请重读"
            }
        })
    );

    // 2. TurnStart (UserPromptSubmit) + Context（按官方文档 hooks.md#userpromptsubmit-decision-control）
    let out = Claude.render(
        &make_event(
            Moment::TurnStart,
            json!({"hook_event_name": "UserPromptSubmit"}),
        ),
        &context,
    );
    assert_eq!(out.code, 0);
    assert!(out.stderr.is_empty());
    assert_eq!(
        serde_json::from_str::<Value>(&out.stdout).unwrap(),
        json!({
            "hookSpecificOutput": {
                "hookEventName": "UserPromptSubmit",
                "additionalContext": "主干已并入 src/a.rs，改前请重读"
            }
        })
    );

    // 3. BeforeTool (PreToolUse) + Deny（按官方文档 hooks.md#pretooluse-decision-control）
    let pre_event = make_event(Moment::BeforeTool, json!({"hook_event_name": "PreToolUse"}));
    let out = Claude.render(&pre_event, &deny);
    assert_eq!(out.code, 0);
    assert!(out.stderr.is_empty());
    assert_eq!(
        serde_json::from_str::<Value>(&out.stdout).unwrap(),
        json!({
            "hookSpecificOutput": {
                "hookEventName": "PreToolUse",
                "permissionDecision": "deny",
                "permissionDecisionReason": "src/lib.rs 与主干冲突"
            }
        })
    );

    // 4. BeforeTool (PreToolUse) + Context（按官方文档 hooks.md#pretooluse-decision-control）
    let out = Claude.render(&pre_event, &context);
    assert_eq!(out.code, 0);
    assert!(out.stderr.is_empty());
    assert_eq!(
        serde_json::from_str::<Value>(&out.stdout).unwrap(),
        json!({
            "hookSpecificOutput": {
                "hookEventName": "PreToolUse",
                "additionalContext": "主干已并入 src/a.rs，改前请重读"
            }
        })
    );

    // 5. AfterTool (PostToolUse) + Context（按官方文档 hooks.md#posttooluse-decision-control）
    let out = Claude.render(
        &make_event(Moment::AfterTool, json!({"hook_event_name": "PostToolUse"})),
        &context,
    );
    assert_eq!(out.code, 0);
    assert!(out.stderr.is_empty());
    assert_eq!(
        serde_json::from_str::<Value>(&out.stdout).unwrap(),
        json!({
            "hookSpecificOutput": {
                "hookEventName": "PostToolUse",
                "additionalContext": "主干已并入 src/a.rs，改前请重读"
            }
        })
    );

    // 6. AfterTool (PostToolUseFailure) + Context（按官方文档 hooks.md#posttoolusefailure-decision-control）
    let out = Claude.render(
        &make_event(
            Moment::AfterTool,
            json!({"hook_event_name": "PostToolUseFailure"}),
        ),
        &context,
    );
    assert_eq!(out.code, 0);
    assert!(out.stderr.is_empty());
    assert_eq!(
        serde_json::from_str::<Value>(&out.stdout).unwrap(),
        json!({
            "hookSpecificOutput": {
                "hookEventName": "PostToolUseFailure",
                "additionalContext": "主干已并入 src/a.rs，改前请重读"
            }
        })
    );

    // 7. TurnEnd (Stop) + Continue（按官方文档 hooks.md#stop-decision-control）
    let stop_event = make_event(Moment::TurnEnd, json!({"hook_event_name": "Stop"}));
    let out = Claude.render(&stop_event, &cont);
    assert_eq!(out.code, 0);
    assert!(out.stderr.is_empty());
    assert_eq!(
        serde_json::from_str::<Value>(&out.stdout).unwrap(),
        json!({
            "decision": "block",
            "reason": "落地未成功，请先解决冲突"
        })
    );

    // 8. 所有带不回的组合和 Reply::Nothing 一律 Output::quiet()
    for moment in all_moments {
        let ev = make_event(moment, json!({}));
        assert_eq!(Claude.render(&ev, &nothing), Output::quiet());
        for reply in [&deny, &context, &cont] {
            if !Claude.can_reply(&ev, reply) {
                assert_eq!(
                    Claude.render(&ev, reply),
                    Output::quiet(),
                    "unsupported ({moment:?}, {reply:?}) must render quiet"
                );
            }
        }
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

    // 1. PreToolUse + Reply::Deny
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
    let deny = Reply::Deny {
        reason: "主干和 src/x.rs 冲突；这条只说一次，再改一次就放行".into(),
    };
    let out = run_cli("PreToolUse", &pre_payload, Some(&deny));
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
                "permissionDecision": "deny",
                "permissionDecisionReason": "主干和 src/x.rs 冲突；这条只说一次，再改一次就放行"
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

    // 4. 不相干事件 SubagentStop：静默退出 0，不写日志。
    let out = run_cli(
        "SubagentStop",
        &json!({
            "session_id": "sess-e2e",
            "cwd": "/work/repo",
            "hook_event_name": "SubagentStop"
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
            settled: Some(true),
            can_continue: true,
            continued: false,
        })
    );
}

#[test]
fn validate_and_smoke_install_plugin_package_in_temp_home() {
    let pkg_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("packages/claude");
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
