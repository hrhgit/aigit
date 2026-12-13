//! Tool hook parse tests (`PreToolUse`, `PostToolUse`) for the Codex host adapter.

use aigit_agent::contract::{Host, Moment, Tool};
use aigit_agent::hosts::codex::Codex;
use serde_json::json;
use std::path::PathBuf;

#[test]
fn parse_pre_tool_use_apply_patch() {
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
            whole_file_writes: vec![PathBuf::from("src/added.rs")],
            reads: vec![],
            read_ranges: vec![],
            looks: vec![],
            command: None,
            ok: None,
            background: Some(false),
            task_id: None,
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
}

#[test]
fn parse_pre_tool_use_edit_tools() {
    let host = Codex;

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

    // 按 codex-cli 0.173.0 实测：Bash PreToolUse 无后台标记 -> background: None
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
            whole_file_writes: vec![],
            reads: vec![],
            read_ranges: vec![],
            looks: vec![],
            command: Some("cargo test -p aigit-agent".into()),
            ok: None,
            background: None,
            task_id: None,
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
    assert_eq!(tool.background, Some(true));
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
fn parse_pre_tool_use_shell_explicit_background_flags() {
    let host = Codex;
    for (tool_name, input, expected) in [
        ("Bash", json!({"command": "echo hi"}), None),
        (
            "Bash",
            json!({"command": "echo hi", "run_in_background": false}),
            Some(false),
        ),
        (
            "Bash",
            json!({"command": "echo hi", "background": false}),
            Some(false),
        ),
        (
            "exec_command",
            json!({"cmd": "sleep 5", "run_in_background": true}),
            Some(true),
        ),
        ("apply_patch", json!({"input": ""}), Some(false)),
    ] {
        let payload = json!({
            "hook_event_name": "PreToolUse",
            "tool_name": tool_name,
            "tool_input": input,
        });
        let bg = host
            .parse(None, &payload)
            .unwrap()
            .unwrap()
            .tool
            .unwrap()
            .background;
        assert_eq!(bg, expected, "tool={tool_name}");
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
            whole_file_writes: vec![],
            reads: vec![],
            read_ranges: vec![],
            looks: vec![],
            command: Some("cargo test".into()),
            ok: Some(true),
            background: Some(false),
            task_id: None,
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
    assert_eq!(tool.background, Some(true));
    assert_eq!(tool.ok, None);

    let bg_task_payload = json!({
        "hook_event_name": "PostToolUse",
        "tool_name": "Bash",
        "tool_input": { "command": "tail -f app.log" },
        "tool_response": { "backgroundTaskId": "bg_1" }
    });
    let ev = host.parse(None, &bg_task_payload).unwrap().unwrap();
    assert_eq!(ev.tool.unwrap().background, Some(true));
}

#[test]
fn parse_post_tool_use_background_clears_ok_and_response_precedes_top_level() {
    let host = Codex;

    // 顶层 success=true 但 exec_command 转入后台（无 exit_code 且带 process_id）-> ok 必须为 None
    let bg_with_success = json!({
        "hook_event_name": "PostToolUse",
        "tool_name": "exec_command",
        "tool_input": { "cmd": "cargo test" },
        "success": true,
        "tool_response": { "process_id": 4242, "output": "running..." }
    });
    let tool = host
        .parse(None, &bg_with_success)
        .unwrap()
        .unwrap()
        .tool
        .unwrap();
    assert_eq!(tool.background, Some(true));
    assert_eq!(tool.ok, None);

    // 顶层 success=true 但 run_in_background=true -> ok 必须为 None
    let run_bg_with_success = json!({
        "hook_event_name": "PostToolUse",
        "tool_name": "Bash",
        "tool_input": { "command": "cargo test", "run_in_background": true },
        "success": true,
        "tool_response": { "status": "completed" }
    });
    let tool = host
        .parse(None, &run_bg_with_success)
        .unwrap()
        .unwrap()
        .tool
        .unwrap();
    assert_eq!(tool.background, Some(true));
    assert_eq!(tool.ok, None);

    // 顶层 is_error=false 但 tool_response.exit_code=1 -> 必须优先按 exit_code 判失败
    let exit_nonzero_over_is_error = json!({
        "hook_event_name": "PostToolUse",
        "tool_name": "Bash",
        "tool_input": { "command": "cargo test" },
        "is_error": false,
        "tool_response": { "exit_code": 1, "stdout": "FAILED" }
    });
    let tool = host
        .parse(None, &exit_nonzero_over_is_error)
        .unwrap()
        .unwrap()
        .tool
        .unwrap();
    assert_eq!(tool.background, Some(false));
    assert_eq!(tool.ok, Some(false));

    // 顶层 success=true 但 metadata.exit_code=101 -> Some(false)
    let meta_exit_over_success = json!({
        "hook_event_name": "PostToolUse",
        "tool_name": "Bash",
        "tool_input": { "command": "cargo test" },
        "success": true,
        "tool_response": { "metadata": { "exit_code": 101 } }
    });
    let tool = host
        .parse(None, &meta_exit_over_success)
        .unwrap()
        .unwrap()
        .tool
        .unwrap();
    assert_eq!(tool.ok, Some(false));

    // 顶层 success=true 但 tool_response.interrupted=true -> Some(false)
    let interrupted_over_success = json!({
        "hook_event_name": "PostToolUse",
        "tool_name": "Bash",
        "tool_input": { "command": "cargo test" },
        "success": true,
        "tool_response": { "interrupted": true }
    });
    let tool = host
        .parse(None, &interrupted_over_success)
        .unwrap()
        .unwrap()
        .tool
        .unwrap();
    assert_eq!(tool.ok, Some(false));
}
