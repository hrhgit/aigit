//! Tool hook parse tests (`PreToolUse`, `PostToolUse`, `PostToolUseFailure`)
//! for the Claude Code host adapter.

use aigit_agent::contract::{Host, Moment};
use aigit_agent::hosts::claude::Claude;
use serde_json::json;
use std::path::{Path, PathBuf};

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
    assert_eq!(tool.background, Some(false));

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
        assert_eq!(t.background, Some(false));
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
    assert_eq!(t.background, Some(false));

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
    assert_eq!(t.background, Some(true));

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
    assert_eq!(t.background, Some(false));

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
    assert_eq!(t.background, Some(true));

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
    assert_eq!(t.background, Some(true));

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
    assert_eq!(t.background, Some(false));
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
    assert_eq!(t.background, Some(false));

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
    assert_eq!(t.background, Some(false));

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
    assert_eq!(t.background, Some(true));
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
    assert_eq!(t.background, Some(true));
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
    assert_eq!(t.background, Some(false));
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
    assert_eq!(t.background, Some(false));
}

#[test]
fn notebook_read_is_read_only_and_records_looks() {
    let event = Claude
        .parse(
            Some("PostToolUse"),
            &json!({
                "hook_event_name": "PostToolUse",
                "tool_name": "NotebookRead",
                "tool_input": {"notebook_path": "/work/demo/a.ipynb"},
                "tool_response": {"cells": []}
            }),
        )
        .unwrap()
        .unwrap();
    let t = event.tool.unwrap();
    assert_eq!(t.writes, Some(vec![]));
    assert_eq!(t.looks, vec![Path::new("/work/demo/a.ipynb")]);
}
