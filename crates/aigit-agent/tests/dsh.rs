use aigit_agent::contract::{HookEvent, Host, Moment, Output, Reply};
use aigit_agent::hosts::dsh::Dsh;
use serde_json::{Value, json};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};

static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

struct TempSandbox {
    root: PathBuf,
}

impl TempSandbox {
    fn new(label: &str) -> Self {
        let base = if let Some(dir) = std::env::var_os("TMPDIR") {
            PathBuf::from(dir)
        } else if Path::new("/dev/shm/aigit-agent-ws").is_dir() {
            PathBuf::from("/dev/shm/aigit-agent-ws/tmp-dsh")
        } else {
            std::env::temp_dir()
        };
        let id = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let root = base.join(format!(
            "aigit-dsh-test-{}-{}-{id}",
            std::process::id(),
            label
        ));
        fs::create_dir_all(&root).expect("create temp sandbox");
        Self { root }
    }

    fn apply_isolated_env(&self, cmd: &mut Command) {
        let home = self.root.join("home");
        let dsh_home = self.root.join("dsh-home");
        let agents_home = self.root.join("agents-home");
        let xdg_config = self.root.join("xdg-config");
        let xdg_cache = self.root.join("xdg-cache");
        let xdg_data = self.root.join("xdg-data");
        let pnpm_home = self.root.join("pnpm-home");
        let npm_cache = self.root.join("npm-cache");
        let tmp = self.root.join("tmp");
        for dir in [
            &home,
            &dsh_home,
            &agents_home,
            &xdg_config,
            &xdg_cache,
            &xdg_data,
            &pnpm_home,
            &npm_cache,
            &tmp,
        ] {
            fs::create_dir_all(dir).expect("create isolated env subdir");
        }
        cmd.env("HOME", &home)
            .env("DSH_HOME", &dsh_home)
            .env("DSH_AGENTS_HOME", &agents_home)
            .env("XDG_CONFIG_HOME", &xdg_config)
            .env("XDG_CACHE_HOME", &xdg_cache)
            .env("XDG_DATA_HOME", &xdg_data)
            .env("PNPM_HOME", &pnpm_home)
            .env("npm_config_cache", &npm_cache)
            .env("TMPDIR", &tmp);
    }
}

impl Drop for TempSandbox {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn package_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("packages/dsh")
}

// ---------------------------------------------------------------------------
// 1. parse: session-start (`agent/created` & `compaction/end`)
// ---------------------------------------------------------------------------

#[test]
fn parse_session_start_from_agent_created_and_compaction() {
    // 按 @deepseek-ai/dsh-agent 的 runtime-types.d.ts（Events['agent/created']，
    // source: 'startup' | 'resume' | 'clear' | 'compact'）及 packages/dsh 桥接载荷。
    let startup = json!({
        "hook": "session-start",
        "dsh_event": "agent/created",
        "session_id": "session-1111-2222",
        "cwd": "/work/repo-a",
        "source": "startup"
    });
    let ev = Dsh
        .parse(Some("session-start"), &startup)
        .expect("parse ok")
        .expect("relevant hook");
    assert_eq!(ev.host, "dsh");
    assert_eq!(ev.moment, Moment::SessionStart);
    assert_eq!(ev.session.as_deref(), Some("session-1111-2222"));
    assert_eq!(ev.cwd.as_deref(), Some(Path::new("/work/repo-a")));
    assert_eq!(ev.tool, None);
    assert_eq!(ev.turn_end, None);
    assert_eq!(ev.raw, startup);

    // 直接传 dsh 原生 Cordis 事件名 `agent/created` 也应识别为 SessionStart。
    let resume = json!({
        "session_id": "session-1111-2222",
        "cwd": "/work/repo-a",
        "source": "resume"
    });
    let ev_resume = Dsh
        .parse(Some("agent/created"), &resume)
        .expect("parse ok")
        .expect("relevant hook");
    assert_eq!(ev_resume.moment, Moment::SessionStart);

    // 按 @deepseek-ai/dsh-compaction-basic（session.append('compaction/end', lifecycle)）：
    // 无 error 字段代表压缩成功，对应压缩后重开上下文；有 error 字段时不算重开，返回 Ok(None)。
    let compacted = json!({
        "session_id": "session-1111-2222",
        "cwd": "/work/repo-a",
        "source": "compact"
    });
    let ev_compact = Dsh
        .parse(Some("compaction/end"), &compacted)
        .expect("parse ok")
        .expect("relevant hook");
    assert_eq!(ev_compact.moment, Moment::SessionStart);

    let failed_compact = json!({
        "session_id": "session-1111-2222",
        "cwd": "/work/repo-a",
        "error": "summarizer failed"
    });
    assert_eq!(
        Dsh.parse(Some("compaction/end"), &failed_compact)
            .expect("parse ok"),
        None
    );
}

#[test]
fn parse_session_end_and_subagent_identity() {
    let ended = Dsh
        .parse(
            Some("session-end"),
            &json!({
                "hook": "session-end",
                "dsh_event": "session/disposed",
                "session_id": "session-ended"
            }),
        )
        .unwrap()
        .unwrap();
    assert_eq!(ended.moment, Moment::SessionEnd);
    assert!(!Dsh.can_reply(
        &ended,
        &Reply::Context {
            text: "too late".into(),
        }
    ));

    let child_tool = Dsh
        .parse(
            Some("before-tool"),
            &json!({
                "tool_name": "read",
                "subagent": {"id": "child-session", "kind": "reviewer"}
            }),
        )
        .unwrap()
        .unwrap();
    assert_eq!(
        child_tool.subagent,
        Some(aigit_agent::contract::Subagent {
            id: Some("child-session".into()),
            kind: Some("reviewer".into()),
        })
    );
}

// ---------------------------------------------------------------------------
// 2. parse: turn-start & before-model (`agent/pre-step`)
// ---------------------------------------------------------------------------

#[test]
fn parse_turn_start_and_before_model_from_pre_step() {
    // 按 @deepseek-ai/dsh-agent 的 Events['agent/pre-step']（{ agent, messages, turn, step }）
    // 以及旧版 ref/adapters/dsh/src/index.ts 与 plugin.test.ts 中对 agent/pre-step 的挂接：
    // step == 1 为一轮刚开始（TurnStart），step >= 2 为同一轮内再次调模型前（BeforeModel）。
    let step1 = json!({
        "hook": "turn-start",
        "dsh_event": "agent/pre-step",
        "session_id": "session-pre",
        "cwd": "/work",
        "turn": 1,
        "step": 1
    });
    let ev1 = Dsh
        .parse(Some("turn-start"), &step1)
        .expect("parse ok")
        .expect("turn start");
    assert_eq!(ev1.moment, Moment::TurnStart);
    assert_eq!(ev1.session.as_deref(), Some("session-pre"));
    assert_eq!(ev1.cwd.as_deref(), Some(Path::new("/work")));

    let step2 = json!({
        "hook": "before-model",
        "dsh_event": "agent/pre-step",
        "session_id": "session-pre",
        "cwd": "/work",
        "turn": 1,
        "step": 2
    });
    let ev2 = Dsh
        .parse(Some("before-model"), &step2)
        .expect("parse ok")
        .expect("before model");
    assert_eq!(ev2.moment, Moment::BeforeModel);

    // 直接使用原生事件名 `agent/pre-step` 时按 step 自动区分 TurnStart / BeforeModel。
    assert_eq!(
        Dsh.parse(
            Some("agent/pre-step"),
            &json!({"session_id": "s", "step": 1})
        )
        .unwrap()
        .unwrap()
        .moment,
        Moment::TurnStart
    );
    assert_eq!(
        Dsh.parse(
            Some("agent/pre-step"),
            &json!({"session_id": "s", "step": 3})
        )
        .unwrap()
        .unwrap()
        .moment,
        Moment::BeforeModel
    );
}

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
    assert!(!write_tool.background);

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
    assert!(bash_tool.background);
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
    assert!(!unknown_tool.background);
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
    assert!(!edit_ok.background);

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
    assert!(!bash_zero.background);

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
    assert!(!bash_fail.background);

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
    assert!(bash_promoted.background);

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
    assert!(bash_bg.background);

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
    assert!(subagent_started.background);
}

// ---------------------------------------------------------------------------
// 5. parse: turn-end (`agent/turn-stopping` & `turn/end`) + ignored/invalid
// ---------------------------------------------------------------------------

#[test]
fn parse_turn_end_settled_and_continued_variants() {
    // 1) 正常收尾且无后台任务：按 @deepseek-ai/dsh-agent Events['agent/turn-stopping']
    //    及旧版 ref/adapters/dsh/src/index.ts。
    let settled = Dsh
        .parse(
            Some("turn-end"),
            &json!({
                "hook": "turn-end",
                "dsh_event": "agent/turn-stopping",
                "session_id": "s-turn",
                "cwd": "/work",
                "turn": 2,
                "stop_reason": "completed",
                "active_jobs": 0,
                "active_subagents": 0,
                "continued": false
            }),
        )
        .unwrap()
        .unwrap();
    assert_eq!(settled.moment, Moment::TurnEnd);
    assert_eq!(
        settled.turn_end.unwrap(),
        aigit_agent::contract::TurnEnd {
            settled: Some(true),
            can_continue: true,
            continued: false,
        }
    );

    // 2) 同一轮已被 steer 续跑过、但仍有后台 bash 任务在跑：settled=false, continued=true。
    let bg_running = Dsh
        .parse(
            Some("agent/turn-stopping"),
            &json!({
                "session_id": "s-turn",
                "cwd": "/work",
                "stop_reason": "completed",
                "active_jobs": 1,
                "active_subagents": 0,
                "continued": true
            }),
        )
        .unwrap()
        .unwrap()
        .turn_end
        .unwrap();
    assert_eq!(bg_running.settled, Some(false));
    assert!(bg_running.continued);
    assert!(bg_running.can_continue);

    // 3) 被用户打断或模型报错结束：按 @deepseek-ai/dsh-session types.d.ts（TurnEndReasonMap:
    //    `{ kind: "aborted", reason: { kind: "user" } }` / `{ kind: "error", error: ... }`）。
    for reason in [
        json!({"kind": "aborted", "reason": {"kind": "user"}}),
        json!({"kind": "error", "error": {"code": "RATE_LIMIT", "message": "429"}}),
        json!("max-tokens"),
    ] {
        let cut_short = Dsh
            .parse(
                Some("turn/end"),
                &json!({
                    "session_id": "s-turn",
                    "stop_reason": reason
                }),
            )
            .unwrap()
            .unwrap()
            .turn_end
            .unwrap();
        assert_eq!(
            cut_short.settled,
            Some(false),
            "reason {reason} must not be settled"
        );
        assert!(!cut_short.can_continue);
    }

    // 缺少任一活动状态计数时报告未知。
    let unknown = Dsh
        .parse(Some("turn-end"), &json!({"stop_reason": "completed"}))
        .unwrap()
        .unwrap();
    assert_eq!(unknown.turn_end.unwrap().settled, None);

    let incomplete_activity = Dsh
        .parse(
            Some("turn-end"),
            &json!({
                "stop_reason": "completed",
                "active_jobs": 0
            }),
        )
        .unwrap()
        .unwrap();
    assert_eq!(incomplete_activity.turn_end.unwrap().settled, None);
}

#[test]
fn parse_ignores_unrelated_hooks_and_rejects_bad_inputs() {
    for unrelated in [
        "agent/status",
        "agent/disposed",
        "tools/change",
        "session/event",
    ] {
        assert_eq!(
            Dsh.parse(Some(unrelated), &json!({"session_id": "s"}))
                .expect("unrelated hook should be Ok(None)"),
            None
        );
    }

    // 非对象、缺少 hook 名、命令行与载荷 hook 冲突、工具调用缺少 tool_name、字段类型不对均返回 Err。
    assert!(
        Dsh.parse(Some("session-start"), &json!(["not-an-object"]))
            .is_err()
    );
    assert!(Dsh.parse(None, &json!({"session_id": "s"})).is_err());
    assert!(
        Dsh.parse(
            Some("before-tool"),
            &json!({"hook": "turn-end", "tool_name": "read"}),
        )
        .is_err()
    );
    assert!(
        Dsh.parse(Some("before-tool"), &json!({"session_id": "s"}))
            .is_err()
    );
    assert!(
        Dsh.parse(
            Some("before-tool"),
            &json!({"tool_name": "read", "tool_input": "not-an-object"}),
        )
        .is_err()
    );
    assert!(
        Dsh.parse(
            Some("turn-end"),
            &json!({"session_id": "s", "continued": "yes"}),
        )
        .is_err()
    );
}

// ---------------------------------------------------------------------------
// 6. can_reply & render: full Moment × Reply matrix
// ---------------------------------------------------------------------------

#[test]
fn can_reply_and_render_cover_every_moment_and_reply() {
    let moments = [
        Moment::SessionStart,
        Moment::SessionEnd,
        Moment::TurnStart,
        Moment::BeforeModel,
        Moment::BeforeTool,
        Moment::AfterTool,
        Moment::TurnEnd,
    ];
    let replies = [
        Reply::Nothing,
        Reply::Deny {
            reason: "src/x.rs 与主干冲突".into(),
        },
        Reply::Context {
            text: "主干刚并进你的目录".into(),
        },
        Reply::Continue {
            reason: "落地被退回，请继续处理".into(),
        },
    ];

    for moment in moments {
        let event = HookEvent {
            host: "dsh".into(),
            moment,
            hook_name: String::new(),
            session: Some("s-render".into()),
            subagent: None,
            cwd: Some(PathBuf::from("/work")),
            tool: None,
            turn_end: (moment == Moment::TurnEnd).then_some(aigit_agent::contract::TurnEnd {
                settled: Some(false),
                can_continue: true,
                continued: false,
            }),
            raw: json!({}),
        };

        for reply in &replies {
            let out = Dsh.render(&event, reply);
            match (moment, reply) {
                (_, Reply::Nothing) => {
                    assert!(Dsh.can_reply(&event, reply));
                    assert_eq!(out, Output::quiet());
                }
                (Moment::BeforeTool, Reply::Deny { reason }) => {
                    assert!(Dsh.can_reply(&event, reply));
                    assert_eq!(out.code, 0);
                    assert_eq!(out.stderr, "");
                    let body: Value = serde_json::from_str(&out.stdout).unwrap();
                    assert_eq!(body, json!({"action": "deny", "reason": reason}));
                }
                (
                    Moment::SessionStart
                    | Moment::TurnStart
                    | Moment::BeforeModel
                    | Moment::BeforeTool
                    | Moment::AfterTool,
                    Reply::Context { text },
                ) => {
                    assert!(Dsh.can_reply(&event, reply));
                    assert_eq!(out.code, 0);
                    assert_eq!(out.stderr, "");
                    let body: Value = serde_json::from_str(&out.stdout).unwrap();
                    assert_eq!(body, json!({"action": "context", "text": text}));
                }
                (Moment::TurnEnd, Reply::Continue { reason }) => {
                    assert!(Dsh.can_reply(&event, reply));
                    assert_eq!(out.code, 0);
                    assert_eq!(out.stderr, "");
                    let body: Value = serde_json::from_str(&out.stdout).unwrap();
                    assert_eq!(body, json!({"action": "continue", "reason": reason}));
                }
                _ => {
                    assert!(
                        !Dsh.can_reply(&event, reply),
                        "unexpected can_reply=true for ({moment:?}, {reply:?})"
                    );
                    assert_eq!(
                        out,
                        Output::quiet(),
                        "unsupported ({moment:?}, {reply:?}) must render quiet"
                    );
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// 7. End-to-end: `aigit-agent` binary + `packages/dsh` JS plugin bridge
// ---------------------------------------------------------------------------

#[test]
fn e2e_aigit_agent_binary_logs_event_and_renders_reply() {
    let sandbox = TempSandbox::new("e2e-cli");
    let log_path = sandbox.root.join("events.jsonl");
    let exe = env!("CARGO_BIN_EXE_aigit-agent");

    let payload = json!({
        "hook": "before-tool",
        "dsh_event": "tools/pre-execute",
        "session_id": "session-e2e-1",
        "cwd": "/work/demo",
        "tool_name": "edit",
        "call_id": "call-e2e-1",
        "tool_input": {
            "file_path": "src/main.rs",
            "old_string": "fn a()",
            "new_string": "fn b()"
        }
    });
    let reply_env = serde_json::to_string(&Reply::Deny {
        reason: "src/main.rs 正和主干冲突".into(),
    })
    .unwrap();

    let mut cmd = Command::new(exe);
    sandbox.apply_isolated_env(&mut cmd);
    let mut child = cmd
        .args(["hook", "dsh", "before-tool"])
        .env("AIGIT_AGENT_LOG", &log_path)
        .env("AIGIT_AGENT_REPLY", &reply_env)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn aigit-agent");

    child
        .stdin
        .take()
        .unwrap()
        .write_all(payload.to_string().as_bytes())
        .expect("write payload");
    let output = child.wait_with_output().expect("wait aigit-agent");

    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(output.stderr.is_empty());

    let stdout_json: Value = serde_json::from_slice(&output.stdout).expect("stdout JSON");
    assert_eq!(
        stdout_json,
        json!({"action": "deny", "reason": "src/main.rs 正和主干冲突"})
    );

    let logged_line = fs::read_to_string(&log_path).expect("read AIGIT_AGENT_LOG");
    let logged_event: HookEvent =
        serde_json::from_str(logged_line.trim()).expect("parse logged HookEvent");
    assert_eq!(logged_event.host, "dsh");
    assert_eq!(logged_event.moment, Moment::BeforeTool);
    assert_eq!(logged_event.session.as_deref(), Some("session-e2e-1"));
    assert_eq!(logged_event.cwd.as_deref(), Some(Path::new("/work/demo")));
    assert_eq!(
        logged_event.tool.as_ref().unwrap().writes,
        Some(vec![PathBuf::from("src/main.rs")])
    );
}

#[test]
fn e2e_dsh_js_plugin_drives_aigit_agent_binary() {
    let sandbox = TempSandbox::new("e2e-node-bridge");
    let log_path = sandbox.root.join("bridge-events.jsonl");
    let work_dir = sandbox.root.join("worktree");
    fs::create_dir_all(&work_dir).unwrap();

    let exe = env!("CARGO_BIN_EXE_aigit-agent");
    let plugin_module = package_dir().join("lib/index.js");
    let script_path = sandbox.root.join("drive.mjs");

    // 用真实 Node 加载 packages/dsh/lib/index.js，驱动各 Cordis 事件与真实 aigit-agent 进程交互。
    let script = r#"
import assert from 'node:assert/strict'
import { pathToFileURL } from 'node:url'

const [pluginPath, exe, workDir] = process.argv.slice(2)
const plugin = await import(pathToFileURL(pluginPath).href)

const handlers = new Map()
const ctx = {
  on(event, fn) { handlers.set(event, fn) },
  get() { return undefined },
}
plugin.apply(ctx, { executable: exe })

const injected = []
const steered = []
const session = { id: 'session-js-1', header: { cwd: workDir } }
const agent = {
  id: session.id,
  session,
  inject(msg) { injected.push(msg.content[0].text) },
  steer(msg) { steered.push(msg.content[0].text) },
}
const childSession = {
  id: 'session-child-1',
  header: { cwd: workDir, origin: 'subagent', agentPreset: 'reviewer' },
}
const childAgent = { id: childSession.id, session: childSession }

// 1. SessionStart -> Context via agent.inject
process.env.AIGIT_AGENT_REPLY = JSON.stringify({ kind: 'context', text: '开工提醒' })
await handlers.get('agent/created')({ agent, source: 'startup' })
assert.deepEqual(injected, ['开工提醒'])

// 2. TurnStart (step 1) & BeforeModel (step 2) -> Context appended to decision.messages
const preStep = handlers.get('agent/pre-step')
const userMsg = { id: 'u1', role: 'user', content: [{ type: 'text', text: 'hi' }], source: { kind: 'user' } }
const d1 = await preStep({ agent, turn: 1, step: 1, messages: [userMsg] }, async () => ({ kind: 'enter', messages: [userMsg] }))
assert.equal(d1.messages.length, 2)
assert.equal(d1.messages[1].source.kind, 'aigit')

const d2 = await preStep({ agent, turn: 1, step: 2, messages: [] }, async () => ({ kind: 'enter', messages: [] }))
assert.equal(d2.messages.length, 1)

// 3. BeforeTool -> Deny
process.env.AIGIT_AGENT_REPLY = JSON.stringify({ kind: 'deny', reason: '冲突拦截一次' })
const preTool = handlers.get('tools/pre-execute')
const denied = await preTool(
  { name: 'write', callId: 'c1', arguments: { file_path: 'a.txt', content: 'x' }, agent: childAgent },
  async () => ({ kind: 'allow' }),
)
assert.deepEqual(denied, { kind: 'deny', reason: '冲突拦截一次' })

// 4. AfterTool -> Context appended to additionalContexts
process.env.AIGIT_AGENT_REPLY = JSON.stringify({ kind: 'context', text: '版本已记下' })
const postTool = handlers.get('tools/post-execute')
const accepted = await postTool(
  { name: 'bash', callId: 'c2', arguments: { command: 'cargo test' }, agent },
  { isError: false, value: { kind: 'foreground', cwd: workDir, exitCode: 0, signal: null, timedOut: false, aborted: false } },
  async () => ({ kind: 'accept', additionalContexts: [] }),
)
assert.equal(accepted.additionalContexts.length, 1)
assert.equal(accepted.additionalContexts[0].content[0].text, '版本已记下')

// 5. TurnEnd -> first call steers (continued=false), second call in same turn reports continued=true
process.env.AIGIT_AGENT_REPLY = JSON.stringify({ kind: 'continue', reason: '落地未过，接着修' })
await handlers.get('agent/turn-stopping')({ agent, turn: 1 })
assert.deepEqual(steered, ['落地未过，接着修'])

process.env.AIGIT_AGENT_REPLY = JSON.stringify({ kind: 'nothing' })
await handlers.get('agent/turn-stopping')({ agent, turn: 1 })

// 6. SessionEnd -> event is observed from dsh's session/disposed lifecycle.
await handlers.get('session/disposed')(session)
"#;
    fs::write(&script_path, script).unwrap();

    let mut cmd = Command::new("node");
    sandbox.apply_isolated_env(&mut cmd);
    let out = cmd
        .arg(&script_path)
        .arg(&plugin_module)
        .arg(exe)
        .arg(&work_dir)
        .env("AIGIT_AGENT_LOG", &log_path)
        .output()
        .expect("run node bridge test");

    assert!(
        out.status.success(),
        "node bridge failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );

    let events: Vec<HookEvent> = fs::read_to_string(&log_path)
        .expect("read bridge log")
        .lines()
        .map(|line| serde_json::from_str(line).expect("parse HookEvent"))
        .collect();
    let moments: Vec<Moment> = events.iter().map(|e| e.moment).collect();
    assert_eq!(
        moments,
        vec![
            Moment::SessionStart,
            Moment::TurnStart,
            Moment::BeforeModel,
            Moment::BeforeTool,
            Moment::AfterTool,
            Moment::TurnEnd,
            Moment::TurnEnd,
            Moment::SessionEnd,
        ]
    );
    assert_eq!(events[4].tool.as_ref().unwrap().ok, Some(true));
    assert_eq!(
        events[3].subagent.as_ref().unwrap().id.as_deref(),
        Some("session-child-1")
    );
    assert_eq!(
        events[3].subagent.as_ref().unwrap().kind.as_deref(),
        Some("reviewer")
    );
    assert!(!events[5].turn_end.as_ref().unwrap().continued);
    assert!(events[6].turn_end.as_ref().unwrap().continued);
    assert_eq!(events[7].hook_name, "session-end");
    assert_eq!(events[7].raw["dsh_event"], "session/disposed");
}

// ---------------------------------------------------------------------------
// 8. Offline plugin bundle verification via `dsh` CLI (in temporary HOME)
// ---------------------------------------------------------------------------

#[test]
fn verify_dsh_plugin_package_offline_with_temp_home() {
    let sandbox = TempSandbox::new("dsh-cli-verify");
    let pkg_dir = package_dir();

    // 1) 用 dsh 自己的插件管理命令装入临时 HOME 的 headless profile
    let mut add_cmd = Command::new("dsh");
    sandbox.apply_isolated_env(&mut add_cmd);
    let add_out = add_cmd
        .args(["plugin", "--profile", "headless", "add"])
        .arg(&pkg_dir)
        .output()
        .expect("run dsh plugin add");
    assert!(
        add_out.status.success(),
        "dsh plugin add failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&add_out.stdout),
        String::from_utf8_lossy(&add_out.stderr)
    );

    let profile_manifest_path = sandbox.root.join("dsh-home/profiles/headless/package.json");
    let profile_manifest: Value =
        serde_json::from_str(&fs::read_to_string(&profile_manifest_path).unwrap()).unwrap();
    let bundles = profile_manifest["dsh"]["profile"]["bundles"]
        .as_array()
        .expect("dsh.profile.bundles array");
    assert!(
        bundles.iter().any(|b| b.as_str() == Some("aigit-dsh")),
        "expected aigit-dsh in bundles, got {bundles:?}"
    );

    // 2) 离线导出合并后的配置树（--dump-config），确认 patch 层被正确合成
    let mut dump_cmd = Command::new("dsh");
    sandbox.apply_isolated_env(&mut dump_cmd);
    let dump_out = dump_cmd
        .args(["--profile", "headless", "--dump-config"])
        .output()
        .expect("run dsh --dump-config");
    assert!(
        dump_out.status.success(),
        "dsh --dump-config failed:\n{}",
        String::from_utf8_lossy(&dump_out.stderr)
    );
    let dump_yaml = String::from_utf8_lossy(&dump_out.stdout);
    assert!(dump_yaml.contains("aigit-dsh"), "dump missing bundle label");
    assert!(
        dump_yaml.contains("id: aigit-agent"),
        "dump missing inserted plugin entry"
    );

    // 3) 离线导入全部插件模块并校验配置 schema（--dump-config-schema）
    let mut schema_cmd = Command::new("dsh");
    sandbox.apply_isolated_env(&mut schema_cmd);
    let schema_out = schema_cmd
        .args(["--profile", "headless", "--dump-config-schema"])
        .output()
        .expect("run dsh --dump-config-schema");
    assert!(
        schema_out.status.success(),
        "dsh --dump-config-schema failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&schema_out.stdout),
        String::from_utf8_lossy(&schema_out.stderr)
    );
    let schema_json: Value = serde_json::from_slice(&schema_out.stdout).expect("parse schema JSON");
    assert_eq!(schema_json["x-cordis"]["complete"], json!(true));
    let entries = schema_json["x-cordis"]["entries"]
        .as_array()
        .expect("x-cordis.entries");
    assert!(
        entries.iter().any(|e| e["id"] == "aigit-agent"
            && e["name"] == "aigit-dsh"
            && e["status"] != "error"),
        "expected healthy aigit-agent entry in schema dump"
    );

    // 4) 用 dsh 自己的插件管理命令卸载
    let mut rm_cmd = Command::new("dsh");
    sandbox.apply_isolated_env(&mut rm_cmd);
    let rm_out = rm_cmd
        .args(["plugin", "--profile", "headless", "remove", "aigit-dsh"])
        .output()
        .expect("run dsh plugin remove");
    assert!(
        rm_out.status.success(),
        "dsh plugin remove failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&rm_out.stdout),
        String::from_utf8_lossy(&rm_out.stderr)
    );
    let after_rm: Value =
        serde_json::from_str(&fs::read_to_string(&profile_manifest_path).unwrap()).unwrap();
    let bundles_after = after_rm["dsh"]["profile"]["bundles"].as_array().unwrap();
    assert!(
        !bundles_after
            .iter()
            .any(|b| b.as_str() == Some("aigit-dsh"))
    );
}
