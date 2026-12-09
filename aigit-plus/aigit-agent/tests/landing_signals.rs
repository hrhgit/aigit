//! Mid-turn landing triggers (check immediate, Signal 4 new area, Signal 5 idle steps),
//! background-hold landing parity, same-version rejection deduplication across all
//! triggers, and boundary-only rejection delivery.

mod common;

use common::{Scene, base, post_tool, wait_center_idle, wait_for};
use serde_json::{Value, json};
use std::fs;
use std::time::Duration;

fn newest(scene: &Scene) -> Option<(String, String)> {
    scene.queue().first().map(|e| {
        (
            e["version"].as_str().unwrap_or("").to_string(),
            e["state"].as_str().unwrap_or("").to_string(),
        )
    })
}

fn held(scene: &Scene, dir: &str) -> bool {
    scene.aigit(&scene.dir(dir), &["hold", "--list"])["held"] == true
}

fn has_key_prefix(st: &Value, prefix: &str) -> bool {
    st["held"]
        .as_array()
        .into_iter()
        .flatten()
        .any(|w| w["key"].as_str().is_some_and(|k| k.starts_with(prefix)))
}

fn run_plugins(scene: &Scene) {
    wait_for("aigit plugin run finishes", || {
        let out = scene.aigit(&scene.repo, &["plugin", "run"]);
        out["running"] == false
    });
}

/// Background-running TurnEnd lands current version immediately, keeps the
/// background hold intact, blocks main from catching up into the directory,
/// and leaves the session busy without continuing.
#[test]
fn background_turn_end_lands_keeps_hold_and_blocks_catch_up() {
    let scene = Scene::new("bg-turn-end-land", &["a", "b", "c"]);
    let a = scene.dir("a");
    scene.session_start("a", "sa");
    scene.edit("a", "sa", "src/lib.rs", "pub fn from_bg_turn() {}\n");

    let mut bg = post_tool(
        &a,
        "sa",
        "Bash",
        json!({"command": "sleep 60", "run_in_background": true}),
    );
    bg["tool_response"] = json!({"backgroundTaskId": "bg-1"});
    scene.hook(&bg);
    assert!(held(&scene, "a"));

    let mut stop_bg = base(&a, "sa", "Stop");
    stop_bg["stop_hook_active"] = json!(false);
    stop_bg["background_tasks"] = json!([{"id": "bg-1"}]);
    let out = scene.hook_raw(&stop_bg);
    assert!(out.status.success(), "{out:?}");
    assert!(String::from_utf8_lossy(&out.stdout).trim().is_empty());
    assert!(
        !String::from_utf8_lossy(&out.stderr).contains("先不落地"),
        "must not defer background landing: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        scene.on_main("src/lib.rs").as_deref(),
        Some("pub fn from_bg_turn() {}\n"),
        "background TurnEnd must land current version"
    );
    assert!(
        held(&scene, "a"),
        "background hold must stay active after landing"
    );
    assert!(
        scene.agent_status("a")["idle"].is_null(),
        "background TurnEnd must keep session busy"
    );

    // Another directory lands g.txt; `c` catches up, but `a` stays untouched while held.
    scene.edit("b", "sb", "g.txt", "from b while a holds\n");
    assert!(scene.stop("b", "sb", Some(0), false).is_null());
    wait_for("c catches up", || {
        fs::read_to_string(scene.dir("c").join("g.txt"))
            .ok()
            .as_deref()
            == Some("from b while a holds\n")
    });
    wait_center_idle(&scene.data(), &[], Duration::from_secs(30));
    assert_eq!(
        fs::read_to_string(a.join("g.txt")).unwrap(),
        "g\n",
        "hold must keep main out of workdir while background task runs"
    );
}

/// Passing foreground check command lands immediately at `AfterTool` (without waiting
/// for TurnEnd) and produces no tool-result words on success.
#[test]
fn passing_check_lands_immediately_and_stays_silent() {
    let scene = Scene::new("check-immediate", &["a"]);
    scene.session_start("a", "s1");
    scene.edit("a", "s1", "src/lib.rs", "pub fn checked() {}\n");
    let ver = scene.version("a");

    let reply = scene.checked_bash("a", "s1", "cargo test --workspace");
    assert!(
        Scene::said(&reply).is_empty(),
        "successful check landing must stay silent: {reply}"
    );
    assert_eq!(
        newest(&scene).expect("check must enqueue immediately").0,
        ver
    );
    scene.settle();
    assert_eq!(
        scene.on_main("src/lib.rs").as_deref(),
        Some("pub fn checked() {}\n")
    );
    assert!(Scene::said(&scene.read("a", "s1")).is_empty());
}

/// Signal 4: moving to an unrelated area lands the prior version (keeping the new
/// file out), while writing code + tests or parallel edits in one `BeforeModel`
/// step do not split.
#[test]
fn signal4_new_area_lands_prior_version_and_respects_tests_and_model_step() {
    let scene = Scene::new("signal4-area", &["a"]);
    let dir = scene.dir("a");
    let conv = "conv-sig4";
    let agy = |event: &str, payload: Value| {
        let out = scene.host_hook("agy", event, &payload);
        assert!(out.status.success(), "{event}: {out:?}");
    };
    let pre_inv = |num: u64| {
        agy(
            "PreInvocation",
            json!({
                "hookEventName": "PreInvocation",
                "conversationId": conv,
                "rootConversationId": conv,
                "cwd": dir,
                "invocationNum": num,
            }),
        );
    };
    let edit_agy = |id: &str, rel: &str, body: &str| {
        let path = scene.write("a", rel, body);
        agy(
            "PostToolUse",
            json!({
                "hookEventName": "PostToolUse",
                "conversationId": conv,
                "rootConversationId": conv,
                "cwd": dir,
                "toolCall": {"id": id, "name": "edit_file", "args": {"Path": path}},
                "result": "ok",
                "error": "",
            }),
        );
    };

    agy(
        "SessionStart",
        json!({
            "hookEventName": "SessionStart",
            "conversationId": conv,
            "rootConversationId": conv,
            "cwd": dir,
        }),
    );

    // Same `BeforeModel` step: parallel edits across code + doc do NOT split.
    pre_inv(1);
    edit_agy("e1", "src/lib.rs", "pub fn step1() {}\n");
    edit_agy("e2", "docs/guide.md", "# step1\n");
    assert!(scene.queue().is_empty(), "same model step must not split");

    // Next model step: adding tests for code is still one piece of work.
    pre_inv(2);
    edit_agy("e3", "tests/step1.rs", "#[test] fn ok() {}\n");
    assert!(scene.queue().is_empty(), "tests must not trigger Signal 4");
    let before_move = scene.version("a");

    // Next model step: writing an unrelated area lands the prior version only.
    pre_inv(3);
    edit_agy("e4", "tools/other.rs", "fn other() {}\n");
    assert_eq!(newest(&scene).expect("signal 4 enqueued").0, before_move);
    scene.settle();
    assert_eq!(
        scene.on_main("src/lib.rs").as_deref(),
        Some("pub fn step1() {}\n")
    );
    assert_eq!(
        scene.on_main("tests/step1.rs").as_deref(),
        Some("#[test] fn ok() {}\n")
    );
    assert!(
        scene.on_main("tools/other.rs").is_none(),
        "new area file must stay out of prior landing"
    );

    // Hosts without `BeforeModel` (Claude Code): code + test stay together,
    // then writing an unrelated area lands silently.
    let scene2 = Scene::new("signal4-claude", &["a"]);
    scene2.session_start("a", "s1");
    scene2.prompt("a", "s1");
    scene2.edit("a", "s1", "src/lib.rs", "pub fn claude_s4() {}\n");
    scene2.edit("a", "s1", "tests/s4.rs", "#[test] fn t() {}\n");
    assert!(scene2.queue().is_empty());
    let v_before = scene2.version("a");
    let reply = scene2.edit("a", "s1", "docs/new.md", "# new\n");
    assert!(
        Scene::said(&reply).is_empty(),
        "successful Signal 4 landing must stay silent: {reply}"
    );
    assert_eq!(newest(&scene2).expect("claude signal 4").0, v_before);
    scene2.settle();
    assert_eq!(
        scene2.on_main("src/lib.rs").as_deref(),
        Some("pub fn claude_s4() {}\n")
    );
    assert!(scene2.on_main("docs/new.md").is_none());
}

/// Signal 5: `aigit-agent.idleSteps` consecutive read/non-writing steps land the
/// current version (default 10; configurable).
#[test]
fn signal5_idle_steps_lands_current_version_with_default_and_config() {
    // 1. Default idleSteps = 10.
    let scene = Scene::new("signal5-default", &["a"]);
    scene.session_start("a", "s1");
    scene.edit("a", "s1", "src/lib.rs", "pub fn idle_default() {}\n");
    let ver = scene.version("a");
    for _ in 0..9 {
        assert!(Scene::said(&scene.read("a", "s1")).is_empty());
    }
    assert!(
        scene.queue().is_empty(),
        "9 steps must not trigger default 10"
    );
    let tenth = scene.read("a", "s1");
    assert!(Scene::said(&tenth).is_empty());
    assert_eq!(newest(&scene).expect("10th step must land").0, ver);
    scene.settle();
    assert_eq!(
        scene.on_main("src/lib.rs").as_deref(),
        Some("pub fn idle_default() {}\n")
    );

    // 2. Configured idleSteps = 2.
    let scene2 = Scene::new("signal5-cfg", &["a"]);
    scene2.config("aigit-agent.idleSteps", "2");
    scene2.session_start("a", "s1");
    scene2.edit("a", "s1", "g.txt", "idle two\n");
    let v2 = scene2.version("a");
    scene2.read("a", "s1");
    assert!(scene2.queue().is_empty());
    scene2.read("a", "s1");
    assert_eq!(newest(&scene2).expect("2nd step must land").0, v2);
    scene2.settle();
    assert_eq!(scene2.on_main("g.txt").as_deref(), Some("idle two\n"));
}

/// Mid-turn rejection stays silent (no todo hung, no words sent on mid-turn hooks
/// or `on-event`, visible in `aigit-agent status` and `aigit status`); once TurnEnd
/// arrives while that rejected version is still latest, it is handed over ONCE.
#[test]
fn mid_turn_rejection_silent_until_turn_end_then_delivered_once() {
    let scene = Scene::new("mid-rej-turn-end", &["a"]);
    scene.agent(&scene.repo, &["install", "--json"]);
    scene.pre_land("echo 'rustfmt check failed' >&2; exit 1");
    scene.session_start("a", "s1");
    scene.edit("a", "s1", "src/lib.rs", "pub fn bad_fmt() {}\n");

    // Check passes -> mid-turn landing enqueued and rejected.
    let chk = scene.checked_bash("a", "s1", "cargo test");
    assert!(Scene::said(&chk).is_empty(), "{chk}");
    scene.settle();
    run_plugins(&scene);

    // Non-boundary hooks (`on-event`, `read`, `prompt`) must NOT hang todo or speak.
    assert!(Scene::said(&scene.read("a", "s1")).is_empty());
    assert!(Scene::said(&scene.prompt("a", "s1")).is_empty());
    let st = scene.agent_status("a");
    assert!(
        !has_key_prefix(&st, "land-failed:"),
        "mid-turn rejection must not hang land-failed todo before boundary: {st}"
    );
    assert_eq!(
        st["rejected"]["entry"],
        scene.queue()[0]["entry"],
        "aigit-agent status must still show active rejection: {st}"
    );
    assert!(
        st["rejected"]["reason"]
            .as_str()
            .unwrap_or("")
            .contains("rustfmt check failed"),
        "{st}"
    );

    // Boundary (TurnEnd) while rejected version is still latest: delivers ONCE.
    let stop1 = scene.stop("a", "s1", Some(0), false);
    assert_eq!(stop1["decision"], "block", "{stop1}");
    assert!(
        Scene::said(&stop1).contains("rustfmt check failed"),
        "{stop1}"
    );
    // Repeated Stop must not re-deliver or re-enqueue.
    assert!(scene.stop("a", "s1", Some(0), true).is_null());
    assert_eq!(scene.queue().len(), 1, "must not re-enqueue same version");
}

/// Mid-turn rejection followed by a newer version is NEVER delivered (neither
/// mid-turn nor at TurnEnd).
#[test]
fn mid_turn_rejection_superseded_by_newer_version_is_never_sent() {
    let scene = Scene::new("mid-rej-superseded", &["a"]);
    scene.agent(&scene.repo, &["install", "--json"]);
    scene.pre_land(
        "cand=$(python3 -c 'import json,sys; print(json.load(sys.stdin)[\"candidate\"])')\n\
         if git show \"$cand:src/lib.rs\" | grep -q BADFMT; then \
         echo 'rustfmt failed on BADFMT' >&2; exit 1; fi",
    );
    scene.session_start("a", "s1");
    scene.edit("a", "s1", "src/lib.rs", "pub fn x() { /* BADFMT */ }\n");

    // Check passes -> mid-turn landing rejected.
    scene.checked_bash("a", "s1", "cargo test");
    scene.settle();
    assert_eq!(scene.queue().len(), 1, "check must enqueue v1");
    assert_eq!(scene.queue()[0]["state"], "rejected");
    run_plugins(&scene);
    assert!(Scene::said(&scene.read("a", "s1")).is_empty());

    // Edit creates newer version v2 -> no rejection delivered, status clears rejection.
    let fix = scene.edit("a", "s1", "src/lib.rs", "pub fn x() {\n    1;\n}\n");
    assert!(
        !Scene::said(&fix).contains("没能进主干"),
        "must not deliver old mid-turn rejection on edit: {fix}"
    );
    assert!(
        scene.agent_status("a")["rejected"].is_null(),
        "newer version must clear active rejection in status"
    );

    // TurnEnd lands v2 cleanly with nothing said.
    assert!(scene.stop("a", "s1", Some(0), false).is_null());
    assert_eq!(
        scene.on_main("src/lib.rs").as_deref(),
        Some("pub fn x() {\n    1;\n}\n")
    );
}

/// Once a version is rejected on current main, NO trigger (check, commit, Signal 4,
/// Signal 5, or TurnEnd) re-enqueues that same version while main has not moved.
#[test]
fn same_rejected_version_never_requeues_across_all_triggers() {
    let scene = Scene::new("no-requeue-all", &["a"]);
    scene.config("aigit-agent.idleSteps", "2");
    scene.pre_land("echo 'always deny' >&2; exit 1");
    let a = scene.dir("a");
    scene.session_start("a", "s1");
    scene.prompt("a", "s1");
    scene.edit("a", "s1", "src/lib.rs", "pub fn v1() {}\n");

    // 1. External enqueue rejects v1 on M1 while `batch` still holds `src/lib.rs`,
    //    so EVERY hook trigger below genuinely exercises `same_rejected`.
    let enq = scene.aigit(&a, &["land", "--no-wait"]);
    assert_eq!(enq["ok"], true, "{enq}");
    scene.settle();
    assert_eq!(scene.queue().len(), 1);
    assert_eq!(scene.queue()[0]["state"], "rejected");

    // 2. Passing check on same v1, same M1 -> must NOT re-enqueue, stays silent.
    let chk = scene.checked_bash("a", "s1", "cargo check");
    assert!(
        Scene::said(&chk).is_empty(),
        "check is not a boundary: {chk}"
    );
    assert_eq!(scene.queue().len(), 1, "check must not re-enqueue v1");

    // 3. Signal 5 (idleSteps = 2) on same v1, same M1 -> must NOT re-enqueue, stays silent.
    assert!(Scene::said(&scene.read("a", "s1")).is_empty());
    assert!(Scene::said(&scene.read("a", "s1")).is_empty());
    assert_eq!(scene.queue().len(), 1, "Signal 5 must not re-enqueue v1");

    // 4. Clean commit on same tree (v1 unchanged), same M1 -> must NOT re-enqueue,
    //    AND because commit is a boundary, delivers `land-failed` ONCE on commit!
    scene.git(&a, &["add", "src/lib.rs"]);
    scene.git(&a, &["commit", "-qm", "commit v1"]);
    let commit_reply = scene.bash("a", "s1", "git commit -m 'commit v1'");
    assert_eq!(scene.queue().len(), 1, "commit must not re-enqueue v1");
    assert!(
        Scene::said(&commit_reply).contains("always deny"),
        "commit boundary must deliver active rejection once: {commit_reply}"
    );

    // 5. TurnEnd on same v1, same M1 -> must NOT re-enqueue and must NOT repeat
    //    the rejection already delivered at the commit boundary.
    assert!(scene.stop("a", "s1", Some(0), false).is_null());
    assert_eq!(scene.queue().len(), 1, "TurnEnd must not re-enqueue v1");

    // 6. Signal 4 (move to new area docs/x.md): `before` is still v1 (rejected on M1)
    //    and `batch` still holds `src/lib.rs` -> must NOT re-enqueue v1!
    scene.edit("a", "s1", "docs/x.md", "# new area\n");
    assert_eq!(
        scene.queue().len(),
        1,
        "Signal 4 must not re-enqueue already-rejected prior version v1"
    );
}
