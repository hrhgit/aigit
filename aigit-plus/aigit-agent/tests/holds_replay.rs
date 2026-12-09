//! Real wave4-log replay tests, agy `task_id` / `schedule` / `manage_task`
//! guards (II.6), and `agy/bg.rs` header-only classification tests (II.7).

mod common;

use common::{Scene, wait_center_idle, wait_for};
use serde_json::{Value, json};
use std::fs;
use std::path::Path;
use std::time::Duration;

fn held(scene: &Scene, dir: &str) -> bool {
    scene.aigit(&scene.dir(dir), &["hold", "--list"])["held"] == true
}

fn load_fixture(name: &str, dir: &Path) -> Vec<(u64, String, String, Value)> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name);
    let raw = fs::read_to_string(&path).unwrap_or_else(|e| panic!("read {path:?}: {e}"));
    let dir_str = dir.to_string_lossy();
    raw.lines()
        .filter(|l| !l.trim().is_empty())
        .map(|line| {
            let replaced = line.replace("$DIR", &dir_str);
            let rec: Value = serde_json::from_str(&replaced).unwrap();
            (
                rec["source_line"].as_u64().unwrap(),
                rec["host"].as_str().unwrap().to_string(),
                rec["hook_name"].as_str().unwrap().to_string(),
                rec["payload"].clone(),
            )
        })
        .collect()
}

fn b_lands_and_a_follows(scene: &Scene, text: &str) -> bool {
    scene.edit("b", "sb", "g.txt", text);
    assert!(scene.stop("b", "sb", Some(0), false).is_null());
    assert_eq!(scene.on_main("g.txt").unwrap(), text);
    let read = |dir: &str| std::fs::read_to_string(scene.dir(dir).join("g.txt")).ok();
    wait_for("main came into c", || read("c").as_deref() == Some(text));
    wait_center_idle(&scene.data(), &[], Duration::from_secs(30));
    read("a").as_deref() == Some(text)
}

#[test]
fn agy_background_turn_end_skips_landing_until_fully_idle() {
    let scene = Scene::new("bg-agy", &["a"]);
    let dir = scene.dir("a");
    scene.edit("a", "conv-1", "src/lib.rs", "pub fn x() { 9; }\n");
    let stop_waiting = json!({
        "hookEventName": "Stop",
        "conversationId": "conv-1",
        "rootConversationId": "conv-1",
        "cwd": dir,
        "terminationReason": "NO_TOOL_CALL",
        "fullyIdle": false,
        "error": "",
        "continuationActive": false
    });
    let out = scene.host_hook("agy", "Stop", &stop_waiting);
    assert!(out.status.success(), "{out:?}");
    assert_eq!(
        serde_json::from_slice::<Value>(&out.stdout).unwrap(),
        json!({})
    );
    assert!(String::from_utf8_lossy(&out.stderr).contains("后台命令还在跑，这一版先不落地"));
    assert!(scene.queue().is_empty());

    let stop_idle = json!({
        "hookEventName": "Stop",
        "conversationId": "conv-1",
        "rootConversationId": "conv-1",
        "cwd": dir,
        "terminationReason": "NO_TOOL_CALL",
        "fullyIdle": true,
        "error": "",
        "continuationActive": false
    });
    let out = scene.host_hook("agy", "Stop", &stop_idle);
    assert!(out.status.success(), "{out:?}");
    assert_eq!(scene.on_main("src/lib.rs").unwrap(), "pub fn x() { 9; }\n");
}

#[test]
fn agy_stop_with_fully_idle_false_acquires_hold_to_block_catch_up() {
    let scene = Scene::new("bg-agy-hold", &["a", "b", "c"]);
    let dir_a = scene.dir("a");
    scene.edit("a", "conv-bg", "src/lib.rs", "pub fn x() { 10; }\n");

    let stop_waiting = json!({
        "hookEventName": "Stop",
        "conversationId": "conv-bg",
        "rootConversationId": "conv-bg",
        "cwd": dir_a,
        "terminationReason": "NO_TOOL_CALL",
        "fullyIdle": false,
        "error": "",
        "continuationActive": false
    });
    assert!(
        scene
            .host_hook("agy", "Stop", &stop_waiting)
            .status
            .success()
    );
    assert!(held(&scene, "a"));
    assert!(!b_lands_and_a_follows(&scene, "from b while agy runs\n"));

    let stop_idle = json!({
        "hookEventName": "Stop",
        "conversationId": "conv-bg",
        "rootConversationId": "conv-bg",
        "cwd": dir_a,
        "terminationReason": "NO_TOOL_CALL",
        "fullyIdle": true,
        "error": "",
        "continuationActive": false
    });
    assert!(scene.host_hook("agy", "Stop", &stop_idle).status.success());
    assert_eq!(scene.on_main("src/lib.rs").unwrap(), "pub fn x() { 10; }\n");
    wait_for("agy hold released", || !held(&scene, "a"));
    assert!(b_lands_and_a_follows(&scene, "from b after agy finished\n"));
}

/// Replay 1 (`agentfix8-hooks.jsonl` L681–715): async `run_command` promotes on
/// `PreInvocation`, blocks Signal 5 while `manage_task` reports RUNNING, and
/// releases on `manage_task(kill)`.
#[test]
fn replay_agentfix8_async_run_command_keeps_hold_and_blocks_signal5_until_cancelled() {
    let scene = Scene::new("s08-agentfix8", &["a"]);
    scene.config("aigit-agent.idleSteps", "5");
    let dir_a = scene.dir("a");
    let events = load_fixture("agentfix8_async_run_command.jsonl", &dir_a);
    let edit_target = "aigit-plus/aigit-agent/src/core/hold.rs";
    scene.write("a", edit_target, "pub fn wip_before_test() {}\n");

    for (line, host, hook_name, payload) in &events {
        if *line == 683 {
            scene.write("a", edit_target, "pub fn wip_during_async_test() {}\n");
        }
        let out = scene.host_hook(host, hook_name, payload);
        assert!(out.status.success(), "line {line}: {out:?}");
        if *line == 686 {
            assert!(held(&scene, "a"));
        }
        if *line == 709 {
            assert!(held(&scene, "a"));
            assert!(scene.queue().is_empty(), "{:?}", scene.queue());
        }
    }
    assert!(!held(&scene, "a"));
}

/// Replay 2 (`agentfix6-hooks.jsonl` L205–248): `PostToolUse` finishing an async
/// `run_command` after `Stop(fullyIdle: false)` releases its background hold.
#[test]
fn replay_agentfix6_post_stop_bg_releases_on_post_tool_use() {
    let scene = Scene::new("s08-agentfix6", &["a"]);
    let dir_a = scene.dir("a");
    let events = load_fixture("agentfix6_post_stop_bg_release.jsonl", &dir_a);
    let session = "7564cf21-ee70-4c05-a76e-2bceb8fa0c92";

    for (line, host, hook_name, payload) in &events {
        let out = scene.host_hook(host, hook_name, payload);
        assert!(out.status.success(), "line {line}: {out:?}");
        if *line == 236 || *line == 246 {
            assert!(held(&scene, "a"));
        }
        if *line == 237 || *line == 247 {
            assert!(!held(&scene, "a"));
        }
    }

    scene.write("a", "src/lib.rs", "pub fn after_bg() {}\n");
    let edit1 = json!({
        "hookEventName": "PostToolUse",
        "conversationId": session,
        "rootConversationId": session,
        "cwd": dir_a,
        "error": "",
        "result": "ok",
        "toolCall": {"id": "e1", "name": "write_file", "args": {"Path": dir_a.join("src/lib.rs")}}
    });
    assert!(
        scene
            .host_hook("agy", "PostToolUse", &edit1)
            .status
            .success()
    );
    let stop = json!({
        "hookEventName": "Stop",
        "conversationId": session,
        "rootConversationId": session,
        "cwd": dir_a,
        "terminationReason": "NO_TOOL_CALL",
        "fullyIdle": true,
        "error": "",
        "continuationActive": false
    });
    assert!(scene.host_hook("agy", "Stop", &stop).status.success());
    assert_eq!(
        scene.on_main("src/lib.rs").as_deref(),
        Some("pub fn after_bg() {}\n")
    );
}

/// Replay 3 (`webarch-hooks.jsonl` L308–369): overlapping async `run_command`
/// and `schedule` keep the hold until both finish.
#[test]
fn replay_webarch_schedule_and_async_run_command() {
    let scene = Scene::new("s08-webarch", &["a"]);
    let dir_a = scene.dir("a");
    let events = load_fixture("webarch_schedule_and_bg.jsonl", &dir_a);

    for (line, host, hook_name, payload) in &events {
        let out = scene.host_hook(host, hook_name, payload);
        assert!(out.status.success(), "line {line}: {out:?}");
        if *line == 348 {
            assert!(held(&scene, "a"));
        }
        if *line == 367 {
            assert!(!held(&scene, "a"));
        }
    }
}

/// Replay 4 (`kiface-b-hooks.jsonl` L386–387): bg/fg `git commit` while bg runs
/// defers landing and preserves branch commit subject.
#[test]
fn replay_kiface_b_bg_commit_and_fg_commit_during_bg_defer_landing_preserving_subject() {
    let scene = Scene::new("m09-kiface-b", &["a"]);
    let dir_a = scene.dir("a");
    let session = "f3f80789-8514-41ab-ab27-4252c8536932";
    scene.session_start("a", session);
    let events = load_fixture("kiface_b_bg_commit.jsonl", &dir_a);

    assert!(
        scene
            .host_hook(&events[0].1, &events[0].2, &events[0].3)
            .status
            .success()
    );
    scene.write("a", "f.txt", "bg commit work\n");
    scene.git(&dir_a, &["add", "f.txt"]);
    scene.git(
        &dir_a,
        &["commit", "-qm", "feat: commit while bg test runs"],
    );
    assert!(
        scene
            .host_hook(&events[1].1, &events[1].2, &events[1].3)
            .status
            .success()
    );
    assert!(held(&scene, "a"));
    assert!(scene.queue().is_empty());

    scene.write("a", "g.txt", "fg commit during bg\n");
    scene.git(&dir_a, &["add", "g.txt"]);
    scene.git(
        &dir_a,
        &["commit", "-qm", "feat: preserve subject after bg"],
    );
    scene.bash(
        "a",
        session,
        "git commit -m 'feat: preserve subject after bg'",
    );
    assert!(scene.queue().is_empty());

    assert!(scene.stop("a", session, Some(0), false).is_null());
    assert_eq!(
        scene.on_main("g.txt").as_deref(),
        Some("fg commit during bg\n")
    );
    let subj = scene.git(
        &scene.repo,
        &["log", "-1", "--format=%s", "refs/aigit/main"],
    );
    assert_eq!(subj, "feat: preserve subject after bg");
}

/// II.6: guard real wave4 `<conversationId>/task-<stepIdx>` format from
/// `agentfix10-hooks.jsonl` L88/L117, and verify confirmed background `schedule`
/// is released by both `manage_task(kill)` and `manage_task(status: DONE)`.
#[test]
fn agy_real_task_id_format_and_schedule_released_by_manage_task() {
    let scene = Scene::new("agy-task-id-guard", &["a"]);
    let dir_a = scene.dir("a");
    let conv = "4749f202-0d56-4302-8688-bbfa24da4dc3";

    // Real capture shape from `agentfix10-hooks.jsonl` L88 + L117:
    // PreToolUse(stepIdx=82) -> PreInvocation -> manage_task(status, TaskId=<conv>/task-82, Status: DONE).
    let pre_cmd = json!({
        "hookEventName": "PreToolUse",
        "conversationId": conv,
        "rootConversationId": conv,
        "cwd": dir_a,
        "stepIdx": 82,
        "toolCall": {
            "id": "call_17493866848773165239",
            "name": "run_command",
            "args": {"CommandLine": "cargo build --release", "WaitMsBeforeAsync": 10000}
        }
    });
    assert!(
        scene
            .host_hook("agy", "PreToolUse", &pre_cmd)
            .status
            .success()
    );
    let pre_inv = json!({
        "hookEventName": "PreInvocation",
        "conversationId": conv,
        "rootConversationId": conv,
        "cwd": dir_a,
        "invocationNum": 3
    });
    assert!(
        scene
            .host_hook("agy", "PreInvocation", &pre_inv)
            .status
            .success()
    );
    assert!(held(&scene, "a"));

    let status_done = json!({
        "hookEventName": "PostToolUse",
        "conversationId": conv,
        "rootConversationId": conv,
        "cwd": dir_a,
        "error": "",
        "stepIdx": 108,
        "result": format!("Task: {conv}/task-82\nStatus: DONE\nLog output:\nFinished\n"),
        "toolCall": {
            "id": "call_13411753881857869680",
            "name": "manage_task",
            "args": {"Action": "status", "TaskId": format!("{conv}/task-82")}
        }
    });
    assert!(
        scene
            .host_hook("agy", "PostToolUse", &status_done)
            .status
            .success()
    );
    assert!(
        !held(&scene, "a"),
        "real <conv>/task-<stepIdx> status DONE must release promoted hold"
    );

    // Confirmed background `schedule` (PostToolUse background=true) released by manage_task(kill)
    // and by manage_task(status: DONE).
    for (step, call_id, manage_args, manage_res) in [
        (
            207,
            "call_sched_kill",
            json!({"Action": "kill", "TaskId": format!("{conv}/task-207")}),
            format!("Task \"{conv}/task-207\" cancelled."),
        ),
        (
            215,
            "call_sched_done",
            json!({"Action": "status", "TaskId": format!("{conv}/task-215")}),
            format!("Task: {conv}/task-215\nStatus: DONE\n"),
        ),
    ] {
        let post_sched = json!({
            "hookEventName": "PostToolUse",
            "conversationId": conv,
            "rootConversationId": conv,
            "cwd": dir_a,
            "error": "",
            "stepIdx": step,
            "result": format!("Scheduled background task {conv}/task-{step}."),
            "toolCall": {
                "id": call_id,
                "name": "schedule",
                "args": {"DurationSeconds": 60, "Prompt": "check"}
            }
        });
        assert!(
            scene
                .host_hook("agy", "PostToolUse", &post_sched)
                .status
                .success()
        );
        assert!(held(&scene, "a"), "confirmed bg schedule must hold dir");

        let post_manage = json!({
            "hookEventName": "PostToolUse",
            "conversationId": conv,
            "rootConversationId": conv,
            "cwd": dir_a,
            "error": "",
            "stepIdx": step + 2,
            "result": manage_res,
            "toolCall": {
                "id": format!("mgr-{step}"),
                "name": "manage_task",
                "args": manage_args
            }
        });
        assert!(
            scene
                .host_hook("agy", "PostToolUse", &post_manage)
                .status
                .success()
        );
        assert!(
            !held(&scene, "a"),
            "manage_task must release confirmed background schedule task-{step}"
        );
    }
}

/// II.7 & S-08: `agy/bg.rs` inspects `Duration:` only in `result_header` (not
/// body stdout) and classifies `invoke_subagent` strictly from the result header
/// (not body words like `started`/`conversationId`); dsh sync subagent stays non-bg.
#[test]
fn agy_bg_header_only_classification_and_dsh_sync_subagent() {
    let agy = aigit_agent::hosts::by_name("agy").unwrap();
    let parse = |name: &str, args: Value, result: Value| {
        agy.parse(
            Some("PostToolUse"),
            &json!({
                "hookEventName": "PostToolUse",
                "conversationId": "c1",
                "cwd": "/tmp",
                "error": "",
                "result": result,
                "toolCall": {"id": "id1", "name": name, "args": args}
            }),
        )
        .unwrap()
        .unwrap()
        .tool
        .unwrap()
    };

    // II.7(a): `\nDuration:` inside body output of a backgrounded `run_command` must NOT
    // falsely classify it as finished.
    let bg_with_body_duration = parse(
        "run_command",
        json!({"CommandLine": "cargo test", "WaitMsBeforeAsync": 500}),
        json!(
            "Command is running in the background (task id: c1/task-9).\n\n\n\n\nCommand output:\nDuration: 3s\nstill building...\n"
        ),
    );
    assert_eq!(bg_with_body_duration.background, Some(true));
    assert_eq!(
        parse(
            "run_command",
            json!({"CommandLine": "echo hi"}),
            json!("Duration: 1s\nCommand exited with code 0.\n"),
        )
        .background,
        Some(false)
    );

    // II.7(b): `invoke_subagent` classified by header only, never body text.
    assert_eq!(
        parse(
            "invoke_subagent",
            json!({"TypeName": "research"}),
            json!("Summary report\nWe started investigating conversationId abc-123 and launched 2 checks."),
        )
        .background,
        Some(false)
    );
    assert_eq!(
        parse(
            "invoke_subagent",
            json!({"TypeName": "research"}),
            json!("Launched subagent conversationId: sub-42\nRole: Researcher"),
        )
        .background,
        Some(true)
    );
    assert_eq!(
        parse(
            "invoke_subagent",
            json!({"TypeName": "research"}),
            json!({"status": "completed", "output": "done"}),
        )
        .background,
        Some(false)
    );

    // Completed schedule & sync/async workflow checks.
    assert_eq!(
        parse(
            "schedule",
            json!({"DurationSeconds": 90}),
            json!("Duration: 1m30s")
        )
        .background,
        Some(false)
    );
    assert_eq!(
        parse(
            "run_workflow",
            json!({"WaitMsBeforeAsync": 5000}),
            json!("Duration: 2s\nWorkflow completed with 3 results."),
        )
        .background,
        Some(false)
    );
    assert_eq!(
        parse(
            "run_workflow",
            json!({"WaitMsBeforeAsync": 0}),
            json!("Workflow is running in the background (task id: c1/wf-1)."),
        )
        .background,
        Some(true)
    );

    // dsh synchronous `subagent` stays non-background at both before-tool and after-tool.
    let dsh = aigit_agent::hosts::by_name("dsh").unwrap();
    let dsh_after = dsh
        .parse(
            Some("after-tool"),
            &json!({
                "tool_name": "subagent",
                "tool_input": {"prompt": "quick check"},
                "tool_result": {"is_error": false, "value": {"kind": "completed", "summary": "ok"}}
            }),
        )
        .unwrap()
        .unwrap()
        .tool
        .unwrap();
    assert_eq!(dsh_after.background, Some(false));
    let dsh_before = dsh
        .parse(
            Some("before-tool"),
            &json!({"tool_name": "subagent", "tool_input": {"prompt": "quick check"}}),
        )
        .unwrap()
        .unwrap()
        .tool
        .unwrap();
    assert_eq!(dsh_before.background, Some(false));
}
