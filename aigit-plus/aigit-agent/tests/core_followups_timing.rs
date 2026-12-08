//! Regression tests for wave4/dogfood landing timing followups:
//! - #97 & #103: wave4 hook replay (check before fmt, passing test before commit,
//!   and reusing unlanded branch commit subject on non-commit landings)
//! - #112: stale `land-failed` clears after a newer version lands, hits `same_as_main`,
//!   or is reported in `status.landed` even when `status.queue` holds a later request

mod common;

use common::Scene;
use serde_json::{Value, json};
use std::fs;

fn main_subject(scene: &Scene) -> String {
    scene.git(
        &scene.repo,
        &["log", "-1", "--format=%s", "refs/aigit/main"],
    )
}

fn agy_hook(scene: &Scene, event: &str, payload: &Value) -> Value {
    let out = scene.host_hook("agy", event, payload);
    assert!(out.status.success(), "agy {event} failed: {out:?}");
    let text = String::from_utf8_lossy(&out.stdout);
    serde_json::from_str(text.trim()).unwrap_or(Value::Null)
}

/// Followups #103 & #97: replay real wave4 hook sequence (`edit` -> `cargo check`
/// before `cargo fmt` -> `cargo fmt && cargo test` -> `git commit -m "..."`).
#[test]
fn followup_97_and_103_wave4_replay_preserves_commit_and_avoids_pre_fmt_rejection() {
    let scene = Scene::new("wave4-97-103", &["a"]);
    let a = scene.dir("a");
    // Simulate repo's rustfmt pre-land hook: reject if src/lib.rs still contains `UNFORMATTED`.
    scene.pre_land(
        "cand=$(python3 -c 'import json,sys; print(json.load(sys.stdin)[\"candidate\"])')\n\
         if git show \"$cand:src/lib.rs\" | grep -q UNFORMATTED; then \
         echo '这些文件没按 rustfmt 格式化：src/lib.rs' >&2; exit 1; fi",
    );

    let pre_inv = |num: u64| {
        agy_hook(
            &scene,
            "PreInvocation",
            &json!({
                "hookEventName": "PreInvocation",
                "conversationId": "wave4-replay",
                "rootConversationId": "wave4-replay",
                "cwd": a,
                "invocationNum": num,
            }),
        );
    };
    let run_cmd = |id: &str, cmd: &str| {
        agy_hook(
            &scene,
            "PostToolUse",
            &json!({
                "hookEventName": "PostToolUse",
                "conversationId": "wave4-replay",
                "rootConversationId": "wave4-replay",
                "cwd": a,
                "toolCall": {"id": id, "name": "run_command", "args": {"CommandLine": cmd}},
                "result": "Command exited with code 0.\nCommand output:\nok\n",
                "error": "",
            }),
        );
    };

    // 1. Edit unformatted file.
    pre_inv(1);
    let p = scene.write("a", "src/lib.rs", "pub fn x() { /* UNFORMATTED */ 97; }\n");
    agy_hook(
        &scene,
        "PostToolUse",
        &json!({
            "hookEventName": "PostToolUse",
            "conversationId": "wave4-replay",
            "rootConversationId": "wave4-replay",
            "cwd": a,
            "toolCall": {"id": "c1", "name": "edit_file", "args": {"Path": p}},
            "result": "ok",
            "error": "",
        }),
    );

    // 2. #103: Run `cargo check` BEFORE `cargo fmt` -> must NOT enqueue / get rejected!
    pre_inv(2);
    run_cmd("c2", "cargo check -p demo");
    assert!(
        scene.queue().is_empty(),
        "#103: cargo check before cargo fmt must not land prematurely: {:?}",
        scene.queue()
    );

    // 3. #97: Run `cargo fmt && cargo clippy && cargo test` -> must NOT steal upcoming git commit!
    pre_inv(3);
    scene.write("a", "src/lib.rs", "pub fn x() {\n    97;\n}\n");
    run_cmd(
        "c3",
        "cargo fmt -p demo && cargo clippy && cargo test -p demo",
    );
    assert!(
        scene.queue().is_empty(),
        "#97: passing test right before git commit must not steal commit: {:?}",
        scene.queue()
    );

    // 4. Next invocation: agent runs `git commit -m "..."` -> succeeds and lands with agent's message!
    pre_inv(4);
    scene.git(&a, &["add", "src/lib.rs"]);
    scene.git(&a, &["commit", "-qm", "feat: 真实提交说明（#97/#103）"]);
    run_cmd(
        "c4",
        "git add src/lib.rs && git commit -m 'feat: 真实提交说明（#97/#103）'",
    );
    scene.settle();

    let q = scene.queue();
    assert_eq!(q.len(), 1, "expected exactly 1 clean landing: {q:?}");
    assert_eq!(q[0]["state"], "landed", "{q:?}");
    assert_eq!(main_subject(&scene), "feat: 真实提交说明（#97/#103）");
    assert_eq!(
        scene.on_main("src/lib.rs").as_deref(),
        Some("pub fn x() {\n    97;\n}\n")
    );
}

/// Followups #97 (unified landing message): when a non-commit signal (e.g. TurnEnd)
/// lands a directory that already has an unlanded local commit on its branch, it
/// reuses that commit's subject instead of falling back to `dir：files`; and never
/// reuses an already-landed commit subject for later uncommitted edits.
#[test]
fn followup_97_non_commit_landing_reuses_unlanded_branch_commit_subject() {
    let scene = Scene::new("msg-reuse-97", &["a"]);
    let a = scene.dir("a");
    scene.session_start("a", "s1");

    // Agent commits while an unrelated dirty file exists -> Signal 2 skips because not clean.
    scene.edit("a", "s1", "src/lib.rs", "pub fn x() { 971; }\n");
    scene.git(&a, &["add", "src/lib.rs"]);
    scene.git(&a, &["commit", "-qm", "refactor: 分支上的真实说明"]);
    let scratch = scene.write("a", "scratch.tmp", "temp\n");
    scene.bash("a", "s1", "git commit -m 'refactor: 分支上的真实说明'");
    assert!(scene.queue().is_empty());

    // Scratch file removed, then turn ends -> Signal 1 lands and reuses the unlanded branch subject.
    fs::remove_file(scratch).unwrap();
    assert!(scene.stop("a", "s1", Some(0), false).is_null());
    assert_eq!(main_subject(&scene), "refactor: 分支上的真实说明");

    // Subsequent uncommitted edit (no new branch commit) must NOT reuse the old landed subject.
    scene.edit("a", "s1", "g.txt", "after reuse\n");
    assert!(scene.stop("a", "s1", Some(0), false).is_null());
    assert_eq!(main_subject(&scene), "a：g.txt");
}

/// Followups #112: once a newer version of the same change lands (or is noop /
/// already on main), stale `land-failed` from an earlier rejected version must
/// disappear from `aigit agent status` and must NOT fire on subsequent hooks
/// (including agy `PreInvocation` when `land-failed` was queued in `due`, and
/// when `status.queue` is occupied by a newer pending request).
#[test]
fn followup_112_stale_rejection_clears_after_newer_version_lands_or_noop() {
    // Part 1: agy `due` land-failed cleared before PreInvocation once newer version lands
    // (even without `on-event` installed).
    let scene = Scene::new("f112-agy-due", &["a"]);
    let a = scene.dir("a");
    scene.pre_land(
        "cand=$(python3 -c 'import json,sys; print(json.load(sys.stdin)[\"candidate\"])')\n\
         if git show \"$cand:src/lib.rs\" | grep -q BADFMT; then \
         echo '这些文件没按 rustfmt 格式化：src/lib.rs' >&2; exit 1; fi",
    );

    let p = scene.write("a", "src/lib.rs", "pub fn x() { /* BADFMT */ }\n");
    agy_hook(
        &scene,
        "PostToolUse",
        &json!({
            "hookEventName": "PostToolUse",
            "conversationId": "c112",
            "rootConversationId": "c112",
            "cwd": a,
            "toolCall": {"id": "e1", "name": "edit_file", "args": {"Path": p}},
            "result": "ok",
            "error": "",
        }),
    );
    let _ = scene.aigit(&a, &["land", "--no-wait"]);
    scene.settle();

    // Agent formats src/lib.rs -> PostToolUse learns #1 rejected -> queues land-failed in `due`.
    scene.write("a", "src/lib.rs", "pub fn x() {\n    112;\n}\n");
    agy_hook(
        &scene,
        "PostToolUse",
        &json!({
            "hookEventName": "PostToolUse",
            "conversationId": "c112",
            "rootConversationId": "c112",
            "cwd": a,
            "toolCall": {"id": "e2", "name": "edit_file", "args": {"Path": p}},
            "result": "ok",
            "error": "",
        }),
    );

    // Newer formatted version lands (before PreInvocation runs, no on-event installed).
    let l2 = scene.aigit(&a, &["land"]);
    assert_eq!(l2["ok"], true, "{l2}");
    scene.settle();

    let pre_reply = agy_hook(
        &scene,
        "PreInvocation",
        &json!({
            "hookEventName": "PreInvocation",
            "conversationId": "c112",
            "rootConversationId": "c112",
            "cwd": a,
            "invocationNum": 5,
        }),
    );
    assert_eq!(
        pre_reply,
        json!({}),
        "#112: PreInvocation must not emit stale land-failed after newer version landed: {pre_reply}"
    );
    assert_eq!(
        scene.agent_status("a")["held"],
        json!([]),
        "#112: status held must be empty after newer version landed"
    );

    // Part 2: `noop` / `same_as_main` also clears stale `land-failed`.
    let scene2 = Scene::new("f112-same-as-main", &["a"]);
    scene2.pre_land("echo 'rustfmt fail' >&2; exit 1");
    scene2.session_start("a", "s1");
    scene2.edit("a", "s1", "src/lib.rs", "pub fn bad() {}\n");
    scene2.prompt("a", "s1");
    scene2.edit("a", "s1", "docs/note.md", "# note\n");
    scene2.settle();
    scene2.prompt("a", "s1");
    assert!(
        scene2.agent_status("a")["held"]
            .as_array()
            .unwrap()
            .iter()
            .any(|h| h["key"] == "land-failed"),
        "precondition: land-failed must be held"
    );

    fs::remove_file(scene2.dir("a").join("docs/note.md")).unwrap();
    scene2.edit("a", "s1", "src/lib.rs", "pub fn x() {}\n");
    let stop_ans = scene2.stop("a", "s1", Some(0), false);
    assert!(
        stop_ans.is_null(),
        "#112: reverting to main (same_as_main) must clear stale land-failed instead of blocking: {stop_ans}"
    );
    assert_eq!(scene2.agent_status("a")["held"], json!([]));

    // Part 3: newer v2 landed externally AND v3 is pending in `status.queue` ->
    // `status.landed` reconciles and clears v1's stale `land-failed`.
    let scene3 = Scene::new("f112-status-landed", &["a"]);
    let a3 = scene3.dir("a");
    scene3.pre_land(
        "cand=$(python3 -c 'import json,sys; print(json.load(sys.stdin)[\"candidate\"])')\n\
         if git show \"$cand:src/lib.rs\" | grep -q BADFMT; then \
           echo 'rustfmt fail' >&2; exit 1; \
         elif git show \"$cand:src/lib.rs\" | grep -q PENDING; then \
           echo '{\"decision\":\"pending\",\"reason\":\"wait\"}'; \
         fi",
    );
    scene3.session_start("a", "s1");
    scene3.edit("a", "s1", "src/lib.rs", "pub fn x() { /* BADFMT */ }\n");
    scene3.prompt("a", "s1");
    scene3.edit("a", "s1", "docs/tmp.md", "# tmp\n");
    scene3.settle();
    scene3.prompt("a", "s1");
    assert!(
        scene3.agent_status("a")["held"]
            .as_array()
            .unwrap()
            .iter()
            .any(|h| h["key"] == "land-failed"),
        "precondition: v1 land-failed held"
    );
    // Land formatted v2 externally, then enqueue pending v3 so `status.queue` shows v3 (not v2).
    scene3.write("a", "src/lib.rs", "pub fn x() {\n    2;\n}\n");
    let _ = scene3.aigit(&a3, &["land"]);
    scene3.settle();
    scene3.write("a", "src/lib.rs", "pub fn x() { /* PENDING */ }\n");
    let _ = scene3.aigit(&a3, &["land", "--no-wait"]);
    scene3.settle();

    scene3.prompt("a", "s1");
    assert!(
        scene3.agent_status("a")["held"]
            .as_array()
            .unwrap()
            .iter()
            .all(|h| h["key"] != "land-failed"),
        "#112: status.landed must clear stale v1 land-failed even when v3 occupies status.queue: {}",
        scene3.agent_status("a")
    );
}
