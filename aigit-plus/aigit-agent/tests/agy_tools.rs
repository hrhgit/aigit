//! Tool hook parse tests (`PreToolUse`, `PostToolUse`)
//! for the Antigravity (`agy`) host adapter.

use aigit_agent::{
    contract::{Host, Moment, Tool},
    hosts::agy::Agy,
};
use serde_json::json;
use std::path::PathBuf;

#[test]
fn parse_pre_tool_use_edit_and_readonly_tools() {
    let host = Agy;

    let edit_payload = json!({
        "hookEventName": "PreToolUse",
        "cwd": "/workspace/project",
        "conversationId": "conv-edit",
        "stepIdx": 4,
        "toolCall": {
            "id": "toolu_edit_1",
            "name": "edit_file",
            "args": {"Path": "src/lib.rs", "Target": "old", "Replacement": "new"}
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
            whole_file_writes: vec![],
            reads: vec![],
            read_ranges: vec![],
            looks: vec![],
            command: None,
            ok: None,
            background: Some(false),
            task_id: None,
        })
    );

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
        assert_eq!(ev.tool.unwrap().writes, Some(expected), "{tool_name}");
    }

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
        let tool = host.parse(None, &p).unwrap().unwrap().tool.unwrap();
        assert_eq!(tool.writes, Some(vec![]), "{tool_name}");
        assert_eq!(tool.command, None);
        assert_eq!(tool.ok, None);
    }
}

#[test]
fn parse_pre_tool_use_shell_background_and_mcp() {
    let host = Agy;

    let shell_payload = json!({
        "toolCall": {
            "id": "toolu_01",
            "name": "run_command",
            "args": {"CommandLine": "npm test", "WaitMsBeforeAsync": 5000}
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
            whole_file_writes: vec![],
            reads: vec![],
            read_ranges: vec![],
            looks: vec![],
            command: Some("npm test".into()),
            ok: None,
            background: None,
            task_id: Some("ec33ebf9-0cba-4100-8142-c61503f6c587/task-19".into()),
        })
    );

    let daemon_payload = json!({
        "hookEventName": "PreToolUse",
        "conversationId": "conv-bg",
        "toolCall": {
            "id": "toolu_bg",
            "name": "run_command",
            "args": {"CommandLine": "npm run dev", "WaitMsBeforeAsync": 500, "IsDaemon": true}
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
fn parse_post_tool_use_run_command_exit_headers() {
    let host = Agy;
    for (cmd, result, expected_ok, expected_bg) in [
        (
            "echo \"background task mentioned in stdout\"",
            "Command exited with code 0.\n\nCommand output:\nbackground task mentioned in stdout\r\n",
            Some(true),
            Some(false),
        ),
        (
            "sh -c \"echo failing; exit 101\"",
            "Command exited with code 101.\n\nCommand output:\nfailing\r\n",
            Some(false),
            Some(false),
        ),
        (
            "sleep 3",
            "Duration: 3s\nCommand exited with code 0.\n\nNo output from the command.",
            Some(true),
            Some(false),
        ),
        (
            "cargo test",
            "Duration: 2s\nCommand exited with code 101.\n\nCommand output:\nbackground task in stdout\r\n",
            Some(false),
            Some(false),
        ),
        (
            "cargo test",
            "Created At: 2026-12-07T16:26:08-08:00\nCompleted At: 2026-12-07T16:26:09-08:00\nOutput truncated to last 200 lines.\nCommand exited with code 0.\n\nCommand output:\nrunning in the background task test\r\n",
            Some(true),
            Some(false),
        ),
        (
            "cargo test",
            "Created At: 2026-12-07T16:26:08-08:00\nCompleted At: 2026-12-07T16:26:09-08:00\nCommand exited with code 101.\nOutput truncated.\n\nCommand output:\ntest failed\r\n",
            Some(false),
            Some(false),
        ),
        (
            "cargo test",
            "Created At: 2026-12-07T16:26:08-08:00\nCompleted At: 2026-12-07T16:26:09-08:00\nCommand exited with code -1.\n\nCommand output:\nkilled\r\n",
            Some(false),
            Some(false),
        ),
    ] {
        let payload = live_agy_run_command(cmd, result);
        let tool = host.parse(None, &payload).unwrap().unwrap().tool.unwrap();
        assert_eq!(tool.ok, expected_ok, "{result}");
        assert_eq!(tool.background, expected_bg, "{result}");
    }
}

#[test]
fn parse_post_tool_use_run_command_missing_background_and_non_shell() {
    let host = Agy;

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

    let bg_header = live_agy_run_command(
        "cargo test",
        "Created At: 2026-12-07T16:28:52-08:00\nCompleted At: 2026-12-07T16:28:53-08:00\nTool is running as a background task with task id: conv-1/task-1\nTask logs are available at: file:///tmp/task-1.log",
    );
    let tool = host.parse(None, &bg_header).unwrap().unwrap().tool.unwrap();
    assert_eq!(tool.background, Some(true));
    assert_eq!(tool.ok, None);

    let read_payload = json!({
        "hookEventName": "PostToolUse",
        "conversationId": "conv-read",
        "error": "",
        "result": "Command exited with code 101.\n",
        "toolCall": {"id": "r1", "name": "read_file", "args": { "Path": "tests/agy_tools.rs" }}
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
