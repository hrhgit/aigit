//! Tool hook parse tests (`before-tool`, `after-tool`) for the dsh host adapter.

use aigit_agent::contract::{Host, Moment};
use aigit_agent::hosts::dsh::Dsh;
use serde_json::json;
use std::path::PathBuf;

// ---------------------------------------------------------------------------
// 3. parse: before-tool (`tools/pre-execute`)
// ---------------------------------------------------------------------------

#[test]
fn parse_before_tool_file_writes_reads_and_shell() {
    // 1) write / edit：按 @deepseek-ai/dsh-tool-fs README（参数 `file_path`）
    //    及旧版 ref/adapters/dsh/src/index.ts（兼容 `file_path ?? path`）。
    let write_payload = json!({
        "hook": "before-tool",
        "dsh_event": "tools/pre-execute",
        "session_id": "s-tool",
        "cwd": "/example",
        "tool_name": "write",
        "call_id": "call-w1",
        "tool_input": {
            "file_path": "src/lib.rs",
            "content": "pub fn ok() {}\n"
        }
    });
    let write_ev = Dsh
        .parse(Some("before-tool"), &write_payload)
        .unwrap()
        .unwrap();
    assert_eq!(write_ev.moment, Moment::BeforeTool);
    let write_tool = write_ev.tool.unwrap();
    assert_eq!(write_tool.name, "write");
    assert_eq!(write_tool.id.as_deref(), Some("call-w1"));
    assert_eq!(write_tool.writes, Some(vec![PathBuf::from("src/lib.rs")]));
    assert_eq!(write_tool.command, None);
    assert_eq!(write_tool.ok, None);
    assert_eq!(write_tool.background, Some(false));

    // 2) apply_patch：按 @deepseek-ai/dsh-tool-fs 与 @deepseek-ai/dsh-fs-patch，
    //    以及旧版 ref/adapters/dsh/plugin.test.ts（`*** Update File: before` + `*** Move to: after`）：
    //    覆盖新增、修改、删除、移动两头，且不把补丁正文里的 `+*** Delete File:` 误算成目标路径。
    let patch_payload = json!({
        "hook": "before-tool",
        "session_id": "s-tool",
        "cwd": "/example",
        "tool_name": "apply_patch",
        "call_id": "call-p1",
        "tool_input": {
            "input": "*** Begin Patch\n*** Add File: src/new.rs\n+*** Delete File: fake_in_content.rs\n*** Update File: src/before.rs\n*** Move to: src/after.rs\n@@\n-old\n+new\n*** Delete File: src/obsolete.rs\n*** End Patch"
        }
    });
    let patch_tool = Dsh
        .parse(Some("before-tool"), &patch_payload)
        .unwrap()
        .unwrap()
        .tool
        .unwrap();
    assert_eq!(
        patch_tool.writes,
        Some(vec![
            PathBuf::from("src/new.rs"),
            PathBuf::from("src/before.rs"),
            PathBuf::from("src/after.rs"),
            PathBuf::from("src/obsolete.rs"),
        ])
    );

    // 3) str_replace_editor：按 @deepseek-ai/dsh-tool-str-replace-editor README
    //    （`command` 为 `view` | `create` | `str_replace` | `insert`）
    //    及旧版 ref/crates/aigit-client/src/adapters/hosts/dsh.rs（`is_edit_tool`）：
    //    `view` 不写文件（Some(vec![])），其余三个写 `path`。
    let view_payload = json!({
        "tool_name": "str_replace_editor",
        "call_id": "call-sre-1",
        "tool_input": {
            "command": "view",
            "path": "/example/src/lib.rs"
        }
    });
    let view_tool = Dsh
        .parse(Some("tools/pre-execute"), &view_payload)
        .unwrap()
        .unwrap()
        .tool
        .unwrap();
    assert_eq!(view_tool.writes, Some(vec![]));

    let replace_payload = json!({
        "tool_name": "str_replace_editor",
        "call_id": "call-sre-2",
        "tool_input": {
            "command": "str_replace",
            "path": "/example/src/lib.rs",
            "old_str": "a",
            "new_str": "b"
        }
    });
    let replace_tool = Dsh
        .parse(Some("tools/pre-execute"), &replace_payload)
        .unwrap()
        .unwrap()
        .tool
        .unwrap();
    assert_eq!(
        replace_tool.writes,
        Some(vec![PathBuf::from("/example/src/lib.rs")])
    );

    // 4) 确定不写文件的工具：按 @deepseek-ai/dsh-tool-fs（`read`）与
    //    @deepseek-ai/dsh-tool-fs-search（`glob`、`grep`）。
    for (tool_name, input) in [
        ("read", json!({"file_path": "README.md"})),
        ("glob", json!({"pattern": "**/*.rs"})),
        ("grep", json!({"pattern": "HookEvent"})),
    ] {
        let ro_tool = Dsh
            .parse(
                Some("before-tool"),
                &json!({"tool_name": tool_name, "tool_input": input}),
            )
            .unwrap()
            .unwrap()
            .tool
            .unwrap();
        assert_eq!(ro_tool.writes, Some(vec![]), "tool {tool_name}");
    }

    // 5) shell 与未知工具：按 @deepseek-ai/dsh-tool-bash README
    //    （参数 `description`、`command`、`run_in_background`）：writes 为 None，填 command 与 background。
    let bash_bg = json!({
        "tool_name": "bash",
        "call_id": "call-b1",
        "tool_input": {
            "description": "Run test suite in background",
            "command": "cargo test",
            "run_in_background": true
        }
    });
    let bash_tool = Dsh
        .parse(Some("before-tool"), &bash_bg)
        .unwrap()
        .unwrap()
        .tool
        .unwrap();
    assert_eq!(bash_tool.writes, None);
    assert_eq!(bash_tool.command.as_deref(), Some("cargo test"));
    assert_eq!(bash_tool.background, Some(true));
    assert_eq!(bash_tool.ok, None);

    let mcp_unknown = json!({
        "tool_name": "mcp__docs__lookup",
        "tool_input": {"query": "cordis"}
    });
    let unknown_tool = Dsh
        .parse(Some("before-tool"), &mcp_unknown)
        .unwrap()
        .unwrap()
        .tool
        .unwrap();
    assert_eq!(unknown_tool.writes, None);
    assert_eq!(unknown_tool.command, None);
    assert_eq!(unknown_tool.background, Some(false));
}

// ---------------------------------------------------------------------------
// 4. parse: after-tool (`tools/post-execute`)
// ---------------------------------------------------------------------------

#[test]
fn parse_after_tool_outcomes_and_background_modes() {
    // 1) 普通编辑工具成功与失败：按 @deepseek-ai/dsh-tools contracts.d.ts（ToolExecutionResult.isError）。
    let edit_ok = Dsh
        .parse(
            Some("after-tool"),
            &json!({
                "session_id": "s-after",
                "cwd": "/work",
                "tool_name": "edit",
                "call_id": "c-1",
                "tool_input": {"file_path": "a.rs", "old_string": "1", "new_string": "2"},
                "tool_result": {"is_error": false}
            }),
        )
        .unwrap()
        .unwrap()
        .tool
        .unwrap();
    assert_eq!(edit_ok.ok, Some(true));
    assert_eq!(edit_ok.writes, Some(vec![PathBuf::from("a.rs")]));
    assert_eq!(edit_ok.background, Some(false));

    let edit_err = Dsh
        .parse(
            Some("after-tool"),
            &json!({
                "tool_name": "edit",
                "tool_input": {"file_path": "a.rs", "old_string": "1", "new_string": "2"},
                "tool_result": {"is_error": true}
            }),
        )
        .unwrap()
        .unwrap()
        .tool
        .unwrap();
    assert_eq!(edit_err.ok, Some(false));

    // 2) 一次性 bash 前台退出码、超时转后台（promoted）与直接后台（background）：
    //    按 @deepseek-ai/dsh-tool-bash（非零退出不设 isError，而是 value: { kind: 'foreground', exitCode }；
    //    超时转后台为 value: { kind: 'promoted', jobId }；后台启动为 value: { kind: 'background', jobId }）
    //    及旧版 ref/adapters/dsh/plugin.test.ts（meta: { kind: 'foreground', exitCode }）。
    let bash_zero = Dsh
        .parse(
            Some("after-tool"),
            &json!({
                "tool_name": "bash",
                "tool_input": {"command": "cargo check"},
                "tool_result": {
                    "is_error": false,
                    "value": {
                        "kind": "foreground",
                        "cwd": "/work",
                        "exitCode": 0,
                        "signal": null,
                        "timedOut": false,
                        "aborted": false
                    }
                }
            }),
        )
        .unwrap()
        .unwrap()
        .tool
        .unwrap();
    assert_eq!(bash_zero.ok, Some(true));
    assert_eq!(bash_zero.command.as_deref(), Some("cargo check"));
    assert_eq!(bash_zero.background, Some(false));

    let bash_fail = Dsh
        .parse(
            Some("after-tool"),
            &json!({
                "tool_name": "bash",
                "tool_input": {"command": "cargo test"},
                "tool_result": {
                    "is_error": false,
                    "meta": {"kind": "foreground", "exitCode": 1}
                }
            }),
        )
        .unwrap()
        .unwrap()
        .tool
        .unwrap();
    assert_eq!(bash_fail.ok, Some(false));
    assert_eq!(bash_fail.background, Some(false));

    let bash_promoted = Dsh
        .parse(
            Some("after-tool"),
            &json!({
                "tool_name": "bash",
                "tool_input": {"command": "sleep 60"},
                "tool_result": {
                    "is_error": false,
                    "value": {"kind": "promoted", "jobId": "bash-1234", "timeoutMs": 5000}
                }
            }),
        )
        .unwrap()
        .unwrap()
        .tool
        .unwrap();
    assert_eq!(bash_promoted.ok, None);
    assert_eq!(bash_promoted.background, Some(true));

    let bash_bg = Dsh
        .parse(
            Some("after-tool"),
            &json!({
                "tool_name": "bash",
                "tool_input": {"command": "npm run watch", "run_in_background": true},
                "tool_result": {
                    "is_error": false,
                    "value": {"kind": "background", "jobId": "bash-5678", "cwd": "/work"}
                }
            }),
        )
        .unwrap()
        .unwrap()
        .tool
        .unwrap();
    assert_eq!(bash_bg.ok, None);
    assert_eq!(bash_bg.background, Some(true));

    // 3) 持久 bash（@deepseek-ai/dsh-tool-bash-persistent README）：
    //    输出末尾追加 `[Command finished with exit code N]`，或交互等待 stdin 时无标记（填 None）。
    let persistent_ok = Dsh
        .parse(
            Some("after-tool"),
            &json!({
                "tool_name": "bash",
                "tool_input": {"command": "pytest"},
                "tool_result": {
                    "is_error": false,
                    "status_tail": "3 passed in 0.12s\n[Command finished with exit code 0]"
                }
            }),
        )
        .unwrap()
        .unwrap()
        .tool
        .unwrap();
    assert_eq!(persistent_ok.ok, Some(true));

    let persistent_unknown = Dsh
        .parse(
            Some("after-tool"),
            &json!({
                "tool_name": "bash",
                "tool_input": {"command": "python3 -i"},
                "tool_result": {
                    "is_error": false,
                    "status_tail": ">>> "
                }
            }),
        )
        .unwrap()
        .unwrap()
        .tool
        .unwrap();
    assert_eq!(persistent_unknown.ok, None);

    // 4) apply_patch 部分提交停止：按 @deepseek-ai/dsh-tool-fs README（进入提交后即使中途失败
    //    isError 仍为 false，靠 operations[*].status 与 cancelled 判断是否全部完成）。
    let patch_partial = Dsh
        .parse(
            Some("after-tool"),
            &json!({
                "tool_name": "apply_patch",
                "tool_input": {"input": "*** Begin Patch\n*** Update File: a.txt\n@@\n-a\n+b\n*** End Patch"},
                "tool_result": {
                    "is_error": false,
                    "value": {
                        "phase": "commit",
                        "cancelled": false,
                        "affectedPaths": ["a.txt"],
                        "operations": [
                            {"index": 0, "kind": "update", "path": "a.txt", "status": "failed"}
                        ]
                    }
                }
            }),
        )
        .unwrap()
        .unwrap()
        .tool
        .unwrap();
    assert_eq!(patch_partial.ok, Some(false));

    // 5) subagent 后台启动：按 @deepseek-ai/dsh-tool-subagent（value: { kind: 'activation', subagentId }）。
    let subagent_started = Dsh
        .parse(
            Some("after-tool"),
            &json!({
                "tool_name": "subagent",
                "tool_input": {"description": "Check tests", "prompt": "run tests"},
                "tool_result": {
                    "is_error": false,
                    "value": {"kind": "activation", "subagentId": "session-child-1"}
                }
            }),
        )
        .unwrap()
        .unwrap()
        .tool
        .unwrap();
    assert_eq!(subagent_started.ok, Some(true));
    assert_eq!(subagent_started.background, Some(true));
}
