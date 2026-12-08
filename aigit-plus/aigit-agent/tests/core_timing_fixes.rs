//! Regression tests for Round 6 landing timing fixes:
//! - S-08: `model_step` across Claude (`PostToolBatch`), dsh step 1, agy subagent,
//!   and single multi-file tool touching both old batch and new place
//! - M-06: Signal 3 check right after main `catch_up` (base-only new version)
//! - M-17: First `AfterTool` commit (`state.head == None`) and Signal 5 `same_as_main`
//! - M-18: `is_check` rejects trailing `&` / quoted `;`, and concurrent Edit + check

mod common;

use common::{Scene, base, wait_for};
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

#[test]
fn s08_claude_parallel_edits_and_post_tool_batch_separate_batches() {
    let scene = Scene::new("s08-claude-batch", &["a"]);
    scene.session_start("a", "s1");
    scene.prompt("a", "s1");

    // Batch 1: parallel edits to code + doc inside the same model batch must NOT split.
    scene.edit("a", "s1", "src/a.rs", "pub fn a() {}\n");
    scene.edit("a", "s1", "docs/a.md", "# a\n");
    assert!(
        scene.queue().is_empty(),
        "S-08: parallel Claude edits in same batch must not trigger Signal 4: {:?}",
        scene.queue()
    );
    let batch1_ver = scene.version("a");

    // PostToolBatch advances model_step; batch 2 writing an unrelated dir triggers Signal 4.
    let ptb = base(&scene.dir("a"), "s1", "PostToolBatch");
    let out = scene.hook_raw(&ptb);
    assert!(out.status.success(), "{out:?}");

    scene.edit("a", "s1", "lib/b.rs", "pub fn b() {}\n");
    let q = scene.queue();
    assert_eq!(
        q.len(),
        1,
        "S-08: batch 2 new_place must land batch 1: {q:?}"
    );
    assert_eq!(q[0]["version"], batch1_ver);
    scene.settle();
    assert_eq!(
        scene.on_main("src/a.rs").as_deref(),
        Some("pub fn a() {}\n")
    );
    assert_eq!(scene.on_main("docs/a.md").as_deref(), Some("# a\n"));
    assert!(scene.on_main("lib/b.rs").is_none());
}

#[test]
fn s08_dsh_first_step_and_agy_subagent_parallel_edits_do_not_split() {
    // 1. dsh step=1 (TurnStart) parallel edits across code + doc must not split.
    let scene = Scene::new("s08-dsh-step1", &["a"]);
    let dir = scene.dir("a");
    let dsh = |hook: &str, payload: Value| {
        let out = scene.host_hook("dsh", hook, &payload);
        assert!(out.status.success(), "dsh {hook}: {out:?}");
    };
    dsh(
        "turn-start",
        json!({"hook": "turn-start", "session_id": "sd", "cwd": dir, "step": 1}),
    );
    let p1 = scene.write("a", "src/a.rs", "pub fn a() {}\n");
    dsh(
        "after-tool",
        json!({
            "hook": "after-tool", "session_id": "sd", "cwd": dir,
            "tool_name": "write", "tool_input": {"path": p1}, "is_error": false
        }),
    );
    let p2 = scene.write("a", "docs/a.md", "# a\n");
    dsh(
        "after-tool",
        json!({
            "hook": "after-tool", "session_id": "sd", "cwd": dir,
            "tool_name": "write", "tool_input": {"path": p2}, "is_error": false
        }),
    );
    assert!(
        scene.queue().is_empty(),
        "S-08: dsh step=1 parallel edits must not split: {:?}",
        scene.queue()
    );
    let ver1 = scene.version("a");
    dsh(
        "before-model",
        json!({"hook": "before-model", "session_id": "sd", "cwd": dir, "step": 2}),
    );
    let p3 = scene.write("a", "lib/b.rs", "pub fn b() {}\n");
    dsh(
        "after-tool",
        json!({
            "hook": "after-tool", "session_id": "sd", "cwd": dir,
            "tool_name": "write", "tool_input": {"path": p3}, "is_error": false
        }),
    );
    assert_eq!(scene.queue().len(), 1);
    assert_eq!(scene.queue()[0]["version"], ver1);

    // 2. agy subagent PreInvocation parallel edits must not split.
    let scene2 = Scene::new("s08-agy-sub", &["a"]);
    let dir2 = scene2.dir("a");
    agy_hook(
        &scene2,
        "PreInvocation",
        &json!({
            "hookEventName": "PreInvocation",
            "conversationId": "sub-1",
            "rootConversationId": "root-1",
            "cwd": dir2,
            "invocationNum": 1,
        }),
    );
    for (id, rel, body) in [
        ("c1", "src/a.rs", "pub fn a() {}\n"),
        ("c2", "docs/a.md", "# doc\n"),
    ] {
        let p = scene2.write("a", rel, body);
        agy_hook(
            &scene2,
            "PostToolUse",
            &json!({
                "hookEventName": "PostToolUse",
                "conversationId": "sub-1",
                "rootConversationId": "root-1",
                "cwd": dir2,
                "toolCall": {"id": id, "name": "edit_file", "args": {"Path": p}},
                "result": "ok",
                "error": "",
            }),
        );
    }
    assert!(
        scene2.queue().is_empty(),
        "S-08: agy subagent parallel edits must not split: {:?}",
        scene2.queue()
    );
}

#[test]
fn s08_single_multi_file_tool_touching_old_batch_and_new_place_does_not_land() {
    let scene = Scene::new("s08-multifile", &["a"]);
    let dir = scene.dir("a");
    let codex_patch = |patch_text: &str| {
        let out = scene.host_hook(
            "codex",
            "PostToolUse",
            &json!({
                "hook_event_name": "PostToolUse",
                "session_id": "sc",
                "cwd": dir,
                "tool_name": "apply_patch",
                "tool_input": {"input": patch_text},
                "tool_response": {"status": "completed"}
            }),
        );
        assert!(out.status.success(), "{out:?}");
    };
    let codex_pre_model = || {
        let out = scene.host_hook(
            "codex",
            "PreModelRequest",
            &json!({
                "hook_event_name": "PreModelRequest",
                "session_id": "sc",
                "cwd": dir,
            }),
        );
        assert!(out.status.success(), "{out:?}");
    };

    codex_pre_model();
    scene.write("a", "src/a.rs", "pub fn a() { 1; }\n");
    codex_patch("*** Begin Patch\n*** Update File: src/a.rs\n*** End Patch\n");
    assert!(scene.queue().is_empty());

    // Next model step: single apply_patch modifies BOTH old batch (`src/a.rs`) and new place (`docs/a.md`).
    codex_pre_model();
    scene.write("a", "src/a.rs", "pub fn a() { 2; }\n");
    scene.write("a", "docs/a.md", "# a\n");
    codex_patch(
        "*** Begin Patch\n*** Update File: src/a.rs\n*** Add File: docs/a.md\n*** End Patch\n",
    );
    assert!(
        scene.queue().is_empty(),
        "S-08: multi-file tool touching old batch + new place must NOT fire Signal 4: {:?}",
        scene.queue()
    );

    // Next model step: single apply_patch writes ONLY unrelated new places (`lib/x.rs` + `lib/y.rs`).
    let before = scene.version("a");
    codex_pre_model();
    scene.write("a", "lib/x.rs", "pub fn x() {}\n");
    scene.write("a", "lib/y.rs", "pub fn y() {}\n");
    codex_patch("*** Begin Patch\n*** Add File: lib/x.rs\n*** Add File: lib/y.rs\n*** End Patch\n");
    let q = scene.queue();
    assert_eq!(
        q.len(),
        1,
        "all-new-place multi-file write should land prior batch: {q:?}"
    );
    assert_eq!(q[0]["version"], before);
}

#[test]
fn m06_check_after_main_catch_up_still_marks_verified_and_lands_at_turn_end() {
    let scene = Scene::new("m06-catchup-check", &["a", "b"]);
    let a = scene.dir("a");
    scene.session_start("a", "sa");
    scene.edit("a", "sa", "src/lib.rs", "pub fn x() { 60; }\n");

    // `b` lands an unrelated file; `a` automatically catches up (new base, no new version yet).
    scene.edit("b", "sb", "g.txt", "from b\n");
    assert!(scene.stop("b", "sb", Some(0), false).is_null());
    wait_for("a caught up with b", || {
        fs::read_to_string(a.join("g.txt")).ok().as_deref() == Some("from b\n")
            && scene.status("a")["caught_up_from"].is_string()
    });

    // `a` runs `cargo test`: publish records a base-only version v2, but step changed 0 user files.
    scene.bash("a", "sa", "cargo test");
    let v2 = scene.version("a");
    // Pure catch-up publish must NOT count as user touching files (idle_steps increments to 1).
    assert_eq!(scene.state("a")["landing"]["idle_steps"], 1);
    // At unknown-settled Stop (like Codex / legacy Claude), Signal 3 lands the verified v2.
    assert!(scene.stop("a", "sa", None, false).is_null());
    scene.settle();
    assert_eq!(
        scene.on_main("src/lib.rs").as_deref(),
        Some("pub fn x() { 60; }\n"),
        "M-06: passing check right after catch_up must land verified version {v2}"
    );
}

#[test]
fn m17_first_after_tool_commit_lands_and_idle_same_as_main_clears_batch() {
    // Part 1: brand-new state (no SessionStart/TurnStart) committing on first AfterTool.
    let scene = Scene::new("m17-first-commit", &["a"]);
    let a = scene.dir("a");
    scene.write("a", "src/lib.rs", "pub fn x() { 17; }\n");
    scene.git(&a, &["add", "src/lib.rs"]);
    scene.git(&a, &["commit", "-qm", "first tool commit"]);
    scene.bash("a", "s1", "git commit -am 'first tool commit'");
    scene.settle();
    assert_eq!(
        scene.on_main("src/lib.rs").as_deref(),
        Some("pub fn x() { 17; }\n"),
        "M-17: first AfterTool commit with state.head==None must trigger Signal 2"
    );
    assert_eq!(main_subject(&scene), "first tool commit");

    // Part 2a: reverting back to main closes the empty change on publish, clearing `batch`.
    let scene2 = Scene::new("m17-idle-revert", &["a"]);
    scene2.session_start("a", "s1");
    scene2.edit("a", "s1", "g.txt", "temp change\n");
    scene2.edit("a", "s1", "g.txt", "g\n");
    let st = scene2.state("a");
    assert!(
        st["landing"]
            .get("batch")
            .and_then(Value::as_array)
            .is_none_or(Vec::is_empty),
        "M-17: reverting to empty change must clear batch: {st}"
    );

    // Part 2b: Signal 5 hits `same_as_main` on an open change (when `b` already
    // landed the identical content) -> must clear both `idle_steps` and `batch`.
    let scene3 = Scene::new("m17-idle-same-as-main", &["a", "b"]);
    scene3.config("aigit-agent.idleSteps", "2");
    scene3.session_start("a", "sa");
    scene3.edit("a", "sa", "g.txt", "same content\n");
    scene3.edit("b", "sb", "g.txt", "same content\n");
    assert!(scene3.stop("b", "sb", Some(0), false).is_null());
    assert_eq!(scene3.on_main("g.txt").as_deref(), Some("same content\n"));
    // `a` still has an open change & non-empty batch; 2 reads trigger Signal 5 -> `same_as_main`.
    scene3.read("a", "sa");
    scene3.read("a", "sa");
    let st3 = scene3.state("a");
    assert_eq!(
        st3["landing"]["idle_steps"], 0,
        "M-17: idle_steps reset: {st3}"
    );
    assert!(
        st3["landing"]
            .get("batch")
            .and_then(Value::as_array)
            .is_none_or(Vec::is_empty),
        "M-17: same_as_main on Signal 5 must clear batch: {st3}"
    );
}

#[test]
fn m18_check_rejects_trailing_amp_quoted_semicolon_and_concurrent_edit() {
    let scene = Scene::new("m18-check-guards", &["a"]);
    scene.session_start("a", "s1");
    scene.prompt("a", "s1");
    scene.edit("a", "s1", "src/lib.rs", "pub fn x() { 18; }\n");

    // Trailing background `&` and quoted `; cargo test` must NOT mark version verified.
    for cmd in [
        "cargo test &",
        "cargo test >/dev/null 2>&1 &",
        "cd . && cargo test &",
        "echo \"a; cargo test\"",
        "echo 'a; cargo test'",
        "echo a\\; cargo test",
    ] {
        scene.bash("a", "s1", cmd);
    }
    assert!(scene.stop("a", "s1", None, false).is_null());
    assert!(
        scene.queue().is_empty(),
        "M-18: background `&` or quoted `;` must not trigger Signal 3: {:?}",
        scene.queue()
    );

    // Concurrent Edit + Bash("cargo test") inside the same model step (agy PreInvocation)
    // must NOT mark the unverified post-Edit version as checked.
    let scene2 = Scene::new("m18-concurrent-edit-check", &["a"]);
    let dir2 = scene2.dir("a");
    agy_hook(
        &scene2,
        "PreInvocation",
        &json!({
            "hookEventName": "PreInvocation",
            "conversationId": "c1",
            "rootConversationId": "c1",
            "cwd": dir2,
            "invocationNum": 1,
        }),
    );
    let p = scene2.write("a", "src/lib.rs", "pub fn broken() {}\n");
    agy_hook(
        &scene2,
        "PostToolUse",
        &json!({
            "hookEventName": "PostToolUse",
            "conversationId": "c1",
            "rootConversationId": "c1",
            "cwd": dir2,
            "toolCall": {"id": "e1", "name": "edit_file", "args": {"Path": p}},
            "result": "ok",
            "error": "",
        }),
    );
    agy_hook(
        &scene2,
        "PostToolUse",
        &json!({
            "hookEventName": "PostToolUse",
            "conversationId": "c1",
            "rootConversationId": "c1",
            "cwd": dir2,
            "toolCall": {"id": "b1", "name": "run_command", "args": {"CommandLine": "cargo test"}},
            "result": "Command exited with code 0.\nCommand output:\nok\n",
            "error": "",
        }),
    );
    // Stop with unknown settled (missing fullyIdle): concurrent check must not have verified it.
    agy_hook(
        &scene2,
        "Stop",
        &json!({
            "hookEventName": "Stop",
            "conversationId": "c1",
            "rootConversationId": "c1",
            "cwd": dir2,
            "terminationReason": "NO_TOOL_CALL",
            "error": "",
            "continuationActive": false,
        }),
    );
    assert!(
        scene2.queue().is_empty(),
        "M-18: concurrent Edit + cargo test in same model step must not verify: {:?}",
        scene2.queue()
    );
}
