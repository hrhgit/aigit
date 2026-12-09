//! Round 9 (`agentfix9`) real wave4-log replay and async background tool tests:
//! S-08 (`agentfix8`, `agentfix6`, `webarch` replays + completed workflow/subagent + dsh sync subagent),
//! M-09 (`kiface-b` replay bg commit + fg commit during bg).

mod common;

use common::Scene;
use serde_json::{Value, json};
use std::fs;
use std::path::Path;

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

/// S-08 replay 1 (`agentfix8-hooks.jsonl` L681–715): an async `run_command`
/// crosses `PreInvocation` without `PostToolUse`, must upgrade to a background
/// hold instead of being drained, block Signal 5 during 8+ reads and
/// `manage_task(status, RUNNING)`, and release when `manage_task(kill)` cancels it.
#[test]
fn s08_replay_agentfix8_async_run_command_keeps_hold_and_blocks_signal5_until_cancelled() {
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
            assert!(
                held(&scene, "a"),
                "S-08(agentfix8 L686): PreInvocation must upgrade async run_command to bg hold"
            );
        }
        if *line == 709 {
            assert!(
                held(&scene, "a"),
                "S-08(agentfix8 L709): hold must stay active while manage_task reports RUNNING"
            );
            assert!(
                scene.queue().is_empty(),
                "S-08(agentfix8 L709): Signal 5 must NOT land WIP while async cargo test runs: {:?}",
                scene.queue()
            );
        }
    }

    assert!(
        !held(&scene, "a"),
        "S-08(agentfix8 L715): manage_task(kill) cancelling task-405 must release bg hold"
    );
}

/// S-08 replay 2 (`agentfix6-hooks.jsonl` L205–248): after `Stop(fullyIdle: false)`
/// confirms a background `run_command`, receiving that command's `PostToolUse`
/// must release the background hold so subsequent Signal 4/5 work normally.
#[test]
fn s08_replay_agentfix6_post_stop_bg_releases_on_post_tool_use() {
    let scene = Scene::new("s08-agentfix6", &["a"]);
    let dir_a = scene.dir("a");
    let events = load_fixture("agentfix6_post_stop_bg_release.jsonl", &dir_a);
    let session = "7564cf21-ee70-4c05-a76e-2bceb8fa0c92";

    for (line, host, hook_name, payload) in &events {
        let out = scene.host_hook(host, hook_name, payload);
        assert!(out.status.success(), "line {line}: {out:?}");
        if *line == 236 || *line == 246 {
            assert!(
                held(&scene, "a"),
                "line {line}: Stop(fullyIdle:false) must keep bg hold"
            );
        }
        if *line == 237 || *line == 247 {
            assert!(
                !held(&scene, "a"),
                "S-08(agentfix6 L{line}): PostToolUse finishing sole async run_command must release bg hold"
            );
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
    let pre_inv = json!({
        "hookEventName": "PreInvocation",
        "conversationId": session,
        "rootConversationId": session,
        "cwd": dir_a,
        "invocationNum": 1
    });
    assert!(
        scene
            .host_hook("agy", "PreInvocation", &pre_inv)
            .status
            .success()
    );
    scene.write("a", "docs/guide.md", "# guide\n");
    let edit2 = json!({
        "hookEventName": "PostToolUse",
        "conversationId": session,
        "rootConversationId": session,
        "cwd": dir_a,
        "error": "",
        "result": "ok",
        "toolCall": {"id": "e2", "name": "write_file", "args": {"Path": dir_a.join("docs/guide.md")}}
    });
    assert!(
        scene
            .host_hook("agy", "PostToolUse", &edit2)
            .status
            .success()
    );
    scene.settle();
    assert_eq!(
        scene.on_main("src/lib.rs").as_deref(),
        Some("pub fn after_bg() {}\n"),
        "S-08(agentfix6): Signal 4 must fire normally once async run_command finished"
    );
}

/// S-08 replay 3 (`webarch-hooks.jsonl` L308–369): overlapping async `run_command`
/// and `schedule` timers keep the hold until BOTH finish.
#[test]
fn s08_replay_webarch_schedule_and_async_run_command() {
    let scene = Scene::new("s08-webarch", &["a"]);
    let dir_a = scene.dir("a");
    let events = load_fixture("webarch_schedule_and_bg.jsonl", &dir_a);

    for (line, host, hook_name, payload) in &events {
        let out = scene.host_hook(host, hook_name, payload);
        assert!(out.status.success(), "line {line}: {out:?}");
        if *line == 348 {
            assert!(
                held(&scene, "a"),
                "S-08(webarch L348): hold must remain while task-197 run_command is still running"
            );
        }
        if *line == 367 {
            assert!(
                !held(&scene, "a"),
                "S-08(webarch L367): completed schedule + run_command must release bg hold"
            );
        }
    }
}

/// S-08 adapter check: agy completed `schedule`, synchronous `run_workflow`, and
/// completed `invoke_subagent` do not report `background = true` at `AfterTool`.
#[test]
fn s08_agy_completed_workflow_and_subagent_do_not_stick_bg() {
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

    assert!(
        !parse(
            "schedule",
            json!({"DurationSeconds": 90}),
            json!("Duration: 1m30s")
        )
        .background
    );
    assert!(
        !parse(
            "run_workflow",
            json!({"WaitMsBeforeAsync": 5000}),
            json!("Duration: 2s\nWorkflow completed with 3 results."),
        )
        .background
    );
    assert!(
        parse(
            "run_workflow",
            json!({"WaitMsBeforeAsync": 0}),
            json!("Workflow is running in the background (task id: c1/wf-1)."),
        )
        .background
    );
    assert!(
        parse(
            "invoke_subagent",
            json!({"TypeName": "research"}),
            json!("Launched subagent conversationId: sub-42"),
        )
        .background
    );
    assert!(
        !parse(
            "invoke_subagent",
            json!({"TypeName": "research"}),
            json!({"status": "completed", "output": "done"}),
        )
        .background
    );
}

/// S-08 adapter check: dsh synchronous `subagent*` (without `run_in_background`
/// at `before-tool` or `kind: "activation"` at `after-tool`) is not background.
#[test]
fn s08_dsh_sync_subagent_does_not_stick_bg() {
    let dsh = aigit_agent::hosts::by_name("dsh").unwrap();
    let dsh_sync_sub = dsh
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
    assert!(
        !dsh_sync_sub.background,
        "S-08: dsh sync subagent without kind=activation must have background=false"
    );

    let dsh_pre_sub = dsh
        .parse(
            Some("before-tool"),
            &json!({
                "tool_name": "subagent",
                "tool_input": {"prompt": "quick check"}
            }),
        )
        .unwrap()
        .unwrap()
        .tool
        .unwrap();
    assert!(
        !dsh_pre_sub.background,
        "S-08: dsh before-tool subagent without explicit bg flag must not pre-mark background"
    );
}

/// M-09 replay (`kiface-b-hooks.jsonl` L386–387) + foreground commit while bg runs:
/// (1) background command running `git commit && cargo test` must NOT land in that step;
/// (2) foreground `git commit` while another background task runs must NOT land either;
/// (3) when the turn settles later, the preserved branch commit subject is used for landing.
#[test]
fn m09_replay_kiface_b_bg_commit_and_fg_commit_during_bg_defer_landing_preserving_subject() {
    let scene = Scene::new("m09-kiface-b", &["a"]);
    let dir_a = scene.dir("a");
    let session = "f3f80789-8514-41ab-ab27-4252c8536932";
    scene.session_start("a", session);
    let events = load_fixture("kiface_b_bg_commit.jsonl", &dir_a);

    let out_pre = scene.host_hook(&events[0].1, &events[0].2, &events[0].3);
    assert!(out_pre.status.success(), "{out_pre:?}");
    scene.write("a", "f.txt", "bg commit work\n");
    scene.git(&dir_a, &["add", "f.txt"]);
    scene.git(
        &dir_a,
        &["commit", "-qm", "feat: commit while bg test runs"],
    );
    let out_post = scene.host_hook(&events[1].1, &events[1].2, &events[1].3);
    assert!(out_post.status.success(), "{out_post:?}");

    assert!(held(&scene, "a"), "bg hold must remain active");
    assert!(
        scene.queue().is_empty(),
        "M-09(1): bg command containing git commit must NOT land immediately: {:?}",
        scene.queue()
    );
    assert_eq!(scene.on_main("f.txt").as_deref(), Some("one\ntwo\nthree\n"));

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
    assert!(
        scene.queue().is_empty(),
        "M-09(2): foreground git commit while bg task runs must NOT land immediately: {:?}",
        scene.queue()
    );

    assert!(scene.stop("a", session, Some(0), false).is_null());
    assert_eq!(
        scene.on_main("g.txt").as_deref(),
        Some("fg commit during bg\n")
    );
    let main_subject = scene.git(
        &scene.repo,
        &["log", "-1", "--format=%s", "refs/aigit/main"],
    );
    assert_eq!(
        main_subject, "feat: preserve subject after bg",
        "M-09(3): deferred landing must preserve the unlanded branch commit subject"
    );
}
