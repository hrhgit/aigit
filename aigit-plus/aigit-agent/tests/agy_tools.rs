//! Tool hook parse tests (`PreToolUse`, `PostToolUse`)
//! for the Antigravity (`agy`) host adapter.

use aigit_agent::{
    contract::{Host, Moment, Tool},
    hosts::agy::Agy,
};
use serde_json::json;
use std::path::PathBuf;

#[test]
fn parse_pre_tool_use_edit_readonly_shell_and_background() {
    let host = Agy;

    // 1. 当前编辑工具 edit_file / write_file（按 docs/hooks.md "Supported tools"）
    let edit_payload = json!({
        "hookEventName": "PreToolUse",
        "cwd": "/workspace/project",
        "conversationId": "conv-edit",
        "stepIdx": 4,
        "toolCall": {
            "id": "toolu_edit_1",
            "name": "edit_file",
            "args": {
                "Path": "src/lib.rs",
                "Target": "old",
                "Replacement": "new"
            }
        }
    });
    let edit_ev = host.parse(None, &edit_payload).unwrap().unwrap();
    assert_eq!(edit_ev.moment, Moment::BeforeTool);
    assert_eq!(
        edit_ev.tool,
        Some(Tool {
            name: "edit_file".into(),
            id: Some("toolu_edit_1".into()),
            writes: Some(vec![PathBuf::from("src/lib.rs")]),
            reads: vec![],
            looks: vec![],
            command: None,
            ok: None,
            background: Some(false),
            task_id: None,
        })
    );

    // 2. 旧版/历史编辑工具名与参数键 TargetFile / file_path / path / multi_edit_file
    // （按旧版 ref/crates/aigit-client/src/adapters/hosts/agy.rs `is_edit_tool` 与 `edit_tool_paths`）
    for (tool_name, args, expected_paths) in [
        (
            "write_file",
            json!({"Path": "/workspace/project/new.rs", "Content": "fn a() {}\n"}),
            vec!["/workspace/project/new.rs"],
        ),
        (
            "write_to_file",
            json!({"TargetFile": "a.txt", "CodeContent": "hi"}),
            vec!["a.txt"],
        ),
        (
            "replace_file_content",
            json!({"TargetFile": "b.txt"}),
            vec!["b.txt"],
        ),
        (
            "multi_replace_file_content",
            json!({"file_path": "c.txt"}),
            vec!["c.txt"],
        ),
        (
            "delete_file",
            json!({"path": "obsolete.rs"}),
            vec!["obsolete.rs"],
        ),
        (
            "multi_edit_file",
            json!({"Edits": [{"Path": "src/a.rs"}, {"Path": "src/b.rs"}, {"Path": "src/a.rs"}]}),
            vec!["src/a.rs", "src/b.rs"],
        ),
    ] {
        let p = json!({
            "hookEventName": "PreToolUse",
            "conversationId": "conv-edit",
            "toolCall": { "id": "t-w", "name": tool_name, "args": args }
        });
        let ev = host.parse(None, &p).unwrap().unwrap();
        let expected: Vec<PathBuf> = expected_paths.into_iter().map(PathBuf::from).collect();
        assert_eq!(
            ev.tool.unwrap().writes,
            Some(expected),
            "unexpected writes for {tool_name}"
        );
    }

    // 3. 只读与搜索工具（按 docs/hooks.md "Supported tools" 与旧版 tests/unified_pipeline.rs）
    for (tool_name, args) in [
        ("read_file", json!({"Path": "src.rs"})),
        ("search_web", json!({"query": "antigravity hooks"})),
        ("manage_task", json!({"Action": "status", "TaskId": "bg-1"})),
    ] {
        let p = json!({
            "hookEventName": "PreToolUse",
            "conversationId": "conv-1",
            "toolCall": { "id": "t1", "name": tool_name, "args": args }
        });
        let ev = host.parse(None, &p).unwrap().unwrap();
        let tool = ev.tool.unwrap();
        assert_eq!(tool.writes, Some(vec![]), "{tool_name} should not write");
        assert_eq!(tool.command, None);
        assert_eq!(tool.ok, None);
    }

    // 4. Shell 工具 run_command（按 docs/hooks.md "PreToolUse" 输入样例）
    let shell_payload = json!({
        "toolCall": {
            "id": "toolu_01",
            "name": "run_command",
            "args": {
                "CommandLine": "npm test",
                "WaitMsBeforeAsync": 5000
            }
        },
        "stepIdx": 19,
        "hookEventName": "PreToolUse",
        "cwd": "/workspace/project",
        "conversationId": "ec33ebf9-0cba-4100-8142-c61503f6c587",
        "workspacePaths": ["/workspace/project"],
        "modelName": "gemini-3.6-flash-medium"
    });
    let shell_ev = host.parse(None, &shell_payload).unwrap().unwrap();
    assert_eq!(
        shell_ev.tool,
        Some(Tool {
            name: "run_command".into(),
            id: Some("toolu_01".into()),
            writes: None,
            reads: vec![],
            looks: vec![],
            command: Some("npm test".into()),
            ok: None,
            background: None,
            task_id: Some("ec33ebf9-0cba-4100-8142-c61503f6c587/task-19".into()),
        })
    );

    // 5. 后台工具：run_command(IsDaemon=true) 与 invoke_subagent（按 docs/hooks.md "Supported tools"）
    let daemon_payload = json!({
        "hookEventName": "PreToolUse",
        "conversationId": "conv-bg",
        "toolCall": {
            "id": "toolu_bg",
            "name": "run_command",
            "args": {
                "CommandLine": "npm run dev",
                "WaitMsBeforeAsync": 500,
                "IsDaemon": true
            }
        }
    });
    let daemon_tool = host
        .parse(None, &daemon_payload)
        .unwrap()
        .unwrap()
        .tool
        .unwrap();
    assert_eq!(daemon_tool.background, None);
    assert_eq!(daemon_tool.command.as_deref(), Some("npm run dev"));
    assert_eq!(daemon_tool.writes, None);

    let subagent_payload = json!({
        "hookEventName": "PreToolUse",
        "conversationId": "conv-bg",
        "toolCall": {
            "id": "toolu_sub",
            "name": "invoke_subagent",
            "args": { "TypeName": "research", "Role": "Reader", "Prompt": "inspect" }
        }
    });
    let subagent_tool = host
        .parse(None, &subagent_payload)
        .unwrap()
        .unwrap()
        .tool
        .unwrap();
    assert_eq!(subagent_tool.background, None);
    assert_eq!(subagent_tool.writes, None);

    // 6. 认不出的外部 MCP 工具（按 docs/hooks.md "call_mcp_tool"）
    let mcp_payload = json!({
        "hookEventName": "PreToolUse",
        "conversationId": "conv-mcp",
        "toolCall": {
            "id": "toolu_mcp",
            "name": "call_mcp_tool",
            "args": { "ServerName": "db", "ToolName": "query", "Arguments": {} }
        }
    });
    let mcp_tool = host
        .parse(None, &mcp_payload)
        .unwrap()
        .unwrap()
        .tool
        .unwrap();
    assert_eq!(mcp_tool.writes, None);
    assert_eq!(mcp_tool.background, Some(false));
}

#[test]
fn parse_post_tool_use_success_failure_and_background_result() {
    let host = Agy;

    // 1. 成功执行的 run_command（按旧版 ref/crates/aigit-client/src/adapters/tests/unified_pipeline.rs）
    let ok_payload = json!({
        "hookEventName": "PostToolUse",
        "conversationId": "conv-2",
        "cwd": "/workspace/project",
        "toolCall": {
            "id": "p1",
            "name": "run_command",
            "args": { "CommandLine": "cargo test" }
        },
        "error": "",
        "result": "Command exited with code 0"
    });
    let ok_ev = host.parse(None, &ok_payload).unwrap().unwrap();
    assert_eq!(ok_ev.moment, Moment::AfterTool);
    assert_eq!(
        ok_ev.tool,
        Some(Tool {
            name: "run_command".into(),
            id: Some("p1".into()),
            writes: None,
            reads: vec![],
            looks: vec![],
            command: Some("cargo test".into()),
            ok: Some(true),
            background: Some(false),
            task_id: None,
        })
    );

    // 2. 失败的 run_command（按 docs/hooks.md "PostToolUse" 样例）
    let err_payload = json!({
        "toolCall": {
            "id": "toolu_01",
            "name": "run_command",
            "args": {
                "CommandLine": "npm test",
                "WaitMsBeforeAsync": 5000
            }
        },
        "stepIdx": 5,
        "error": "exit status 1",
        "hookEventName": "PostToolUse",
        "cwd": "/workspace/project",
        "conversationId": "ec33ebf9-0cba-4100-8142-c61503f6c587",
        "workspacePaths": ["/workspace/project"],
        "modelName": "gemini-3.6-flash-medium"
    });
    let err_tool = host
        .parse(None, &err_payload)
        .unwrap()
        .unwrap()
        .tool
        .unwrap();
    assert_eq!(err_tool.ok, Some(false));
    assert_eq!(err_tool.command.as_deref(), Some("npm test"));

    // 3. 非字符串 error（对象或布尔真）也按失败处理（按旧版 tests/unified_pipeline.rs）
    for bad_err in [json!({"message": "exit 1"}), json!(true)] {
        let p = json!({
            "hookEventName": "PostToolUse",
            "conversationId": "conv-2",
            "toolCall": { "id": "p3", "name": "run_command", "args": { "CommandLine": "cargo test" } },
            "error": bad_err
        });
        assert_eq!(
            host.parse(None, &p).unwrap().unwrap().tool.unwrap().ok,
            Some(false)
        );
    }

    // 4. agy 1.5.23+ PostToolUse 带 result 字段（按 agy changelog 1.5.23：补上 PostToolUse result 字段）
    let bg_result_payload = json!({
        "hookEventName": "PostToolUse",
        "conversationId": "conv-3",
        "toolCall": {
            "id": "p4",
            "name": "run_command",
            "args": { "CommandLine": "cargo test", "WaitMsBeforeAsync": 500 }
        },
        "error": "",
        "result": "Command is still running in the background as task bg-42."
    });
    let bg_tool = host
        .parse(None, &bg_result_payload)
        .unwrap()
        .unwrap()
        .tool
        .unwrap();
    assert_eq!(bg_tool.background, Some(true));
    assert_eq!(bg_tool.ok, None);
}

/// Real `PostToolUse` payload shape captured from `agy 1.5.25` via `.agents/hooks.json`.
fn live_agy_run_command(command: &str, result: &str) -> serde_json::Value {
    json!({
        "artifactDirectoryPath": "/home/user/.gemini/antigravity-cli/brain/dbd346e1-342d-4a10-8d7e-8a5da8d8fe73",
        "conversationId": "dbd346e1-342d-4a10-8d7e-8a5da8d8fe73",
        "cwd": "/tmp/agy-capture-h12",
        "error": "",
        "hookEventName": "PostToolUse",
        "lastUserInput": "Run checks",
        "modelName": "gemini-4-neon-high",
        "result": result,
        "rootConversationId": "dbd346e1-342d-4a10-8d7e-8a5da8d8fe73",
        "stepIdx": 2,
        "toolCall": {
            "args": {
                "CommandLine": command,
                "WaitMsBeforeAsync": 5000,
                "toolSummary": "Run shell command"
            },
            "id": "call_14894748126757220729",
            "name": "run_command"
        },
        "transcriptPath": "/home/user/.gemini/antigravity-cli/brain/dbd346e1-342d-4a10-8d7e-8a5da8d8fe73/.system_generated/logs/transcript_full.jsonl",
        "workspacePaths": ["/tmp/agy-capture-h12"]
    })
}

#[test]
fn parse_post_tool_use_run_command_multiline_headers_and_body() {
    let host = Agy;

    // 1. Live agy 1.5.25 exit 0 whose stdout mentions "background task" -> ok=Some(true), not background.
    let ok_with_bg_stdout = live_agy_run_command(
        "echo \"background task mentioned in stdout\"",
        "Command exited with code 0.\n\nCommand output:\nbackground task mentioned in stdout\r\n",
    );
    let tool = host
        .parse(None, &ok_with_bg_stdout)
        .unwrap()
        .unwrap()
        .tool
        .unwrap();
    assert_eq!(tool.ok, Some(true));
    assert_eq!(tool.background, Some(false));

    // 2. Live agy 1.5.25 exit 101 (note: error is "") -> ok=Some(false), not background.
    let fail_live = live_agy_run_command(
        "sh -c \"echo failing; exit 101\"",
        "Command exited with code 101.\n\nCommand output:\nfailing\r\n",
    );
    let tool = host.parse(None, &fail_live).unwrap().unwrap().tool.unwrap();
    assert_eq!(tool.ok, Some(false));
    assert_eq!(tool.background, Some(false));

    // 3. Live agy 1.5.25 Duration header prefix: exit 0 and exit 101 with "background task" in stdout.
    let duration_ok = live_agy_run_command(
        "sleep 3",
        "Duration: 3s\nCommand exited with code 0.\n\nNo output from the command.",
    );
    let tool = host
        .parse(None, &duration_ok)
        .unwrap()
        .unwrap()
        .tool
        .unwrap();
    assert_eq!(tool.ok, Some(true));
    assert_eq!(tool.background, Some(false));

    let duration_fail_bg_stdout = live_agy_run_command(
        "cargo test",
        "Duration: 2s\nCommand exited with code 101.\n\nCommand output:\nbackground task in stdout\r\n",
    );
    let tool = host
        .parse(None, &duration_fail_bg_stdout)
        .unwrap()
        .unwrap()
        .tool
        .unwrap();
    assert_eq!(tool.ok, Some(false));
    assert_eq!(tool.background, Some(false));

    // 4. Multi-line header with Created At / Completed At / truncation notice:
    //    exit 0 -> Some(true), exit 101 / -1 -> Some(false), stdout "background task" -> not background.
    let timestamps_ok = live_agy_run_command(
        "cargo test",
        "Created At: 2026-12-07T16:26:08-08:00\nCompleted At: 2026-12-07T16:26:09-08:00\nOutput truncated to last 200 lines.\nCommand exited with code 0.\n\nCommand output:\nrunning in the background task test\r\n",
    );
    let tool = host
        .parse(None, &timestamps_ok)
        .unwrap()
        .unwrap()
        .tool
        .unwrap();
    assert_eq!(tool.ok, Some(true));
    assert_eq!(tool.background, Some(false));

    let timestamps_fail = live_agy_run_command(
        "cargo test",
        "Created At: 2026-12-07T16:26:08-08:00\nCompleted At: 2026-12-07T16:26:09-08:00\nCommand exited with code 101.\nOutput truncated.\n\nCommand output:\ntest failed\r\n",
    );
    let tool = host
        .parse(None, &timestamps_fail)
        .unwrap()
        .unwrap()
        .tool
        .unwrap();
    assert_eq!(tool.ok, Some(false));
    assert_eq!(tool.background, Some(false));

    let neg_exit = live_agy_run_command(
        "cargo test",
        "Created At: 2026-12-07T16:26:08-08:00\nCompleted At: 2026-12-07T16:26:09-08:00\nCommand exited with code -1.\n\nCommand output:\nkilled\r\n",
    );
    let tool = host.parse(None, &neg_exit).unwrap().unwrap().tool.unwrap();
    assert_eq!(tool.ok, Some(false));
    assert_eq!(tool.background, Some(false));

    // 5. Unparseable exit code in header (even if stdout prints an exit code or "background task")
    //    -> ok=None, background=false.
    let unparseable = live_agy_run_command(
        "cargo test",
        "Created At: 2026-12-07T16:26:08-08:00\nCompleted At: 2026-12-07T16:26:09-08:00\nOutput truncated.\n\nCommand output:\nCommand exited with code 0.\nbackground task mentioned in stdout\r\n",
    );
    let tool = host
        .parse(None, &unparseable)
        .unwrap()
        .unwrap()
        .tool
        .unwrap();
    assert_eq!(tool.ok, None);
    assert_eq!(tool.background, Some(false));

    // Missing result on run_command must also return ok=None, not Some(true).
    let mut missing_result = live_agy_run_command("cargo test", "");
    missing_result.as_object_mut().unwrap().remove("result");
    let tool = host
        .parse(None, &missing_result)
        .unwrap()
        .unwrap()
        .tool
        .unwrap();
    assert_eq!(tool.ok, None);
    assert_eq!(tool.background, Some(false));

    // 6. Real background task notice in header -> background=true, ok=None.
    let bg_header = live_agy_run_command(
        "cargo test",
        "Created At: 2026-12-07T16:28:52-08:00\nCompleted At: 2026-12-07T16:28:53-08:00\nTool is running as a background task with task id: conv-1/task-1\nTask logs are available at: file:///tmp/task-1.log",
    );
    let tool = host.parse(None, &bg_header).unwrap().unwrap().tool.unwrap();
    assert_eq!(tool.background, Some(true));
    assert_eq!(tool.ok, None);

    // 7. Non-run_command tool whose result mentions an exit code string is still ok=Some(true).
    let read_payload = json!({
        "hookEventName": "PostToolUse",
        "conversationId": "conv-read",
        "error": "",
        "result": "Command exited with code 101.\n",
        "toolCall": {
            "id": "r1",
            "name": "read_file",
            "args": { "Path": "tests/agy_tools.rs" }
        }
    });
    let tool = host
        .parse(None, &read_payload)
        .unwrap()
        .unwrap()
        .tool
        .unwrap();
    assert_eq!(tool.ok, Some(true));
    assert_eq!(tool.background, Some(false));
}

#[test]
fn agy_read_only_tools_include_swarm_focus_and_marketplace() {
    let host = Agy;
    for name in [
        "update_focus",
        "read_board",
        "post_message",
        "swarm_wait",
        "search_marketplace",
        "list_plugin_accounts",
    ] {
        let payload = json!({
            "hookEventName": "PostToolUse",
            "conversationId": "conv-ro",
            "toolCall": { "id": "ro-1", "name": name, "args": {} },
            "error": ""
        });
        let tool = host.parse(None, &payload).unwrap().unwrap().tool.unwrap();
        assert_eq!(tool.writes, Some(vec![]), "expected {name} to be read-only");
    }
}
