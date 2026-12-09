//! Turn-end landing boundaries, BeforeTool->AfterTool check verification,
//! single `may_land` gate, and unified late-after-end handling
//! (docs/plus/agent/README.md, "什么时候落地").

mod common;

use common::{Scene, Sub, base, post_tool, wait_for};
use serde_json::{Value, json};
use std::fs;

fn newest(scene: &Scene) -> Option<(String, String)> {
    scene.queue().first().map(|e| {
        (
            e["version"].as_str().unwrap_or("").to_string(),
            e["state"].as_str().unwrap_or("").to_string(),
        )
    })
}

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

fn held(scene: &Scene, dir: &str) -> bool {
    scene.aigit(&scene.dir(dir), &["hold", "--list"])["held"] == true
}

#[test]
fn edit_records_a_version_and_read_does_not() {
    let scene = Scene::new("record", &["a"]);
    scene.edit("a", "s1", "src/lib.rs", "pub fn x() { 1; }\n");
    let first = scene.version("a");
    scene.read("a", "s1");
    assert_eq!(scene.version("a"), first, "a read records nothing");
    scene.write("a", "made-by-shell.txt", "x\n");
    scene.bash("a", "s1", "echo x > made-by-shell.txt");
    let after = scene.version("a");
    assert_ne!(after, first);
    let tree = scene.git(&scene.dir("a"), &["ls-tree", "-r", "--name-only", &after]);
    assert!(tree.contains("made-by-shell.txt"));
    assert!(scene.queue().is_empty(), "no landing boundary yet");
}

#[test]
fn turn_end_lands_when_settled() {
    let scene = Scene::new("turn-end", &["a"]);
    scene.edit("a", "s1", "src/lib.rs", "pub fn x() { 2; }\n");
    let answer = scene.stop("a", "s1", Some(0), false);
    assert!(answer.is_null(), "landed: nothing to say, got {answer}");
    assert_eq!(scene.on_main("src/lib.rs").unwrap(), "pub fn x() { 2; }\n");
}

#[test]
fn turn_end_with_unknown_or_unsettled_state_does_not_land() {
    let scene = Scene::new("unsettled", &["a"]);
    scene.edit("a", "s1", "src/lib.rs", "pub fn x() { 3; }\n");
    // `background_tasks` missing and version unverified -> does not land.
    assert!(scene.stop("a", "s1", None, false).is_null());
    // Background work still running -> does not land.
    assert!(scene.stop("a", "s1", Some(1), false).is_null());
    assert!(scene.queue().is_empty());
    assert_eq!(scene.on_main("src/lib.rs").unwrap(), "pub fn x() {}\n");
}

#[test]
fn passing_check_requires_before_tool_snapshot_and_lands_at_turn_end() {
    let scene = Scene::new("check-verify", &["a"]);
    scene.edit("a", "s1", "src/lib.rs", "pub fn x() { 6; }\n");
    let version = scene.version("a");

    // 1. A check without `BeforeTool` snapshot does NOT verify the version.
    assert!(Scene::said(&scene.bash("a", "s1", "cargo test")).is_empty());
    assert!(scene.stop("a", "s1", None, false).is_null());
    assert!(
        scene.queue().is_empty(),
        "AfterTool without BeforeTool must not verify version"
    );

    // 2. With `foregroundHold = 0`, `BeforeTool` skips snapshot -> does NOT verify.
    scene.config("aigit-agent.foregroundHold", "0");
    assert!(Scene::said(&scene.checked_bash("a", "s1", "cargo test")).is_empty());
    assert!(scene.stop("a", "s1", None, false).is_null());
    assert!(
        scene.queue().is_empty(),
        "foregroundHold=0 skips BeforeTool so check must not verify"
    );
    scene.config("aigit-agent.foregroundHold", "600");

    // 3. A failed check (even with `BeforeTool`) does NOT verify.
    scene.pre_bash("a", "s1", "fail-chk", "cargo test");
    let mut failed = post_tool(
        &scene.dir("a"),
        "s1",
        "Bash",
        json!({"command": "cargo test"}),
    );
    failed["tool_use_id"] = json!("fail-chk");
    failed["hook_event_name"] = "PostToolUseFailure".into();
    failed["error"] = "exit 101".into();
    scene.hook(&failed);
    assert!(scene.stop("a", "s1", None, false).is_null());
    assert!(scene.queue().is_empty());

    // 4. Passing foreground check with matching `BeforeTool` + unchanged version marks verified,
    //    does not race mid-turn, and lands at unknown-settled TurnEnd.
    let said = Scene::said(&scene.checked_bash("a", "s1", "cd . && cargo test --workspace"));
    assert!(said.is_empty(), "recording check says nothing: {said}");
    assert!(scene.queue().is_empty(), "check waits until turn end");
    assert!(scene.stop("a", "s1", None, false).is_null());
    assert_eq!(newest(&scene).expect("asked").0, version);
    assert_eq!(scene.on_main("src/lib.rs").unwrap(), "pub fn x() { 6; }\n");
}

#[test]
fn background_or_nonzero_codex_check_does_not_verify() {
    let scene = Scene::new("codex-bg-check", &["a"]);
    let dir = scene.dir("a");
    scene.edit("a", "s1", "src/lib.rs", "pub fn x() { 61; }\n");

    let pre = |id: &str, name: &str, input: Value| {
        let out = scene.host_hook(
            "codex",
            "PreToolUse",
            &json!({
                "session_id": "s1",
                "cwd": dir,
                "hook_event_name": "PreToolUse",
                "tool_use_id": id,
                "tool_name": name,
                "tool_input": input,
            }),
        );
        assert!(out.status.success(), "{out:?}");
    };

    // Codex exec_command backgrounded while top-level success=true must NOT verify.
    pre("t-bg", "exec_command", json!({"cmd": "cargo test"}));
    let bg_exec = json!({
        "session_id": "s1",
        "cwd": dir,
        "hook_event_name": "PostToolUse",
        "tool_use_id": "t-bg",
        "tool_name": "exec_command",
        "tool_input": { "cmd": "cargo test" },
        "success": true,
        "tool_response": { "process_id": 4242, "output": "running..." }
    });
    assert!(
        scene
            .host_hook("codex", "PostToolUse", &bg_exec)
            .status
            .success()
    );

    // Codex Bash with top-level is_error=false but exit_code=1 must NOT verify.
    pre("t-fail", "Bash", json!({"command": "cargo test"}));
    let failed_check = json!({
        "session_id": "s1",
        "cwd": dir,
        "hook_event_name": "PostToolUse",
        "tool_use_id": "t-fail",
        "tool_name": "Bash",
        "tool_input": { "command": "cargo test" },
        "is_error": false,
        "tool_response": { "exit_code": 1, "stdout": "test failed" }
    });
    assert!(
        scene
            .host_hook("codex", "PostToolUse", &failed_check)
            .status
            .success()
    );
    assert!(scene.stop("a", "s1", None, false).is_null());
    assert!(scene.queue().is_empty());
}

#[test]
fn check_changed_files_unknown_commands_and_wrapper_flags() {
    let scene = Scene::new("check-changed", &["a"]);
    scene.edit("a", "s1", "src/lib.rs", "pub fn x() { 7; }\n");

    // Files changed while command ran -> version changed -> NOT verified.
    scene.pre_bash("a", "s1", "chg", "cargo test");
    scene.write("a", "g.txt", "generated\n");
    let mut post_chg = post_tool(
        &scene.dir("a"),
        "s1",
        "Bash",
        json!({"command": "cargo test"}),
    );
    post_chg["tool_use_id"] = json!("chg");
    scene.hook(&post_chg);

    // Pipe status is the last command's; unknown custom script is not a check.
    scene.checked_bash("a", "s1", "cargo test 2>&1 | tail -3");
    scene.checked_bash("a", "s1", "./run-checks");
    assert!(scene.stop("a", "s1", None, false).is_null());
    assert!(scene.queue().is_empty());

    // Wrapper with flags (`timeout -k 5 30 cargo test`, #01-8) IS recognized as a check.
    let version = scene.version("a");
    scene.checked_bash("a", "s1", "timeout -k 5 30 cargo test");
    assert!(scene.queue().is_empty(), "check waits until turn end");
    assert!(scene.stop("a", "s1", None, false).is_null());
    assert_eq!(newest(&scene).expect("asked").0, version);
    scene.settle();

    // Configured `aigit-agent.check` marks verified and lands at unknown-settled TurnEnd.
    scene.config("aigit-agent.check", "./run-checks");
    scene.edit("a", "s1", "src/lib.rs", "pub fn x() { 77; }\n");
    let v2 = scene.version("a");
    scene.checked_bash("a", "s1", "./run-checks --fast");
    assert!(scene.stop("a", "s1", None, false).is_null());
    assert_eq!(newest(&scene).expect("asked v2").0, v2);
}

#[test]
fn landings_not_from_a_commit_say_the_directory_and_its_files() {
    let scene = Scene::new("message", &["a"]);
    scene.edit("a", "s1", "src/lib.rs", "pub fn x() { 13; }\n");
    assert!(scene.stop("a", "s1", Some(0), false).is_null());
    assert_eq!(main_subject(&scene), "a：src/lib.rs");

    for name in ["src/d.rs", "src/b.rs", "src/c.rs", "src/a.rs"] {
        scene.edit("a", "s1", name, "fn f() {}\n");
    }
    assert!(scene.stop("a", "s1", Some(0), false).is_null());
    assert_eq!(
        main_subject(&scene),
        "a：src/a.rs、src/b.rs、src/c.rs 等 4 个文件"
    );

    scene.write("a", "g.txt", "unseen\n");
    assert!(scene.stop("a", "s1", Some(0), false).is_null());
    assert_eq!(scene.on_main("g.txt").unwrap(), "unseen\n");
    assert_eq!(main_subject(&scene), "a：g.txt");
}

#[test]
fn check_after_main_catch_up_marks_verified_and_lands_at_turn_end() {
    let scene = Scene::new("m06-catchup-check", &["a", "b"]);
    let a = scene.dir("a");
    scene.session_start("a", "sa");
    scene.edit("a", "sa", "src/lib.rs", "pub fn x() { 60; }\n");

    // `b` lands an unrelated file; `a` catches up automatically (new base, no new version yet).
    scene.edit("b", "sb", "g.txt", "from b\n");
    assert!(scene.stop("b", "sb", Some(0), false).is_null());
    wait_for("a caught up with b", || {
        fs::read_to_string(a.join("g.txt")).ok().as_deref() == Some("from b\n")
            && scene.status("a")["caught_up_from"].is_string()
    });

    // `a` runs `cargo test` with BeforeTool->AfterTool: publish records a base-only
    // version v2 (0 user files changed), so v2 is still verified!
    scene.checked_bash("a", "sa", "cargo test");
    let v2 = scene.version("a");
    assert!(scene.stop("a", "sa", None, false).is_null());
    scene.settle();
    assert_eq!(
        scene.on_main("src/lib.rs").as_deref(),
        Some("pub fn x() { 60; }\n"),
        "M-06: passing check right after catch_up must land verified version {v2}"
    );
}

#[test]
fn check_rejects_trailing_amp_quoted_semicolon_and_concurrent_edit() {
    let scene = Scene::new("m18-check-guards", &["a"]);
    scene.session_start("a", "s1");
    scene.prompt("a", "s1");
    scene.edit("a", "s1", "src/lib.rs", "pub fn x() { 18; }\n");

    for cmd in [
        "cargo test &",
        "cargo test >/dev/null 2>&1 &",
        "cd . && cargo test &",
        "echo \"a; cargo test\"",
        "echo 'a; cargo test'",
        "echo a\\; cargo test",
    ] {
        scene.checked_bash("a", "s1", cmd);
    }
    assert!(scene.stop("a", "s1", None, false).is_null());
    assert!(
        scene.queue().is_empty(),
        "M-18: background `&` or quoted `;` must not verify: {:?}",
        scene.queue()
    );

    // Concurrent Edit between BeforeTool(cargo test) and AfterTool(cargo test) creates a
    // newer version, so AfterTool sees `cur_ver != start_ver` and does NOT verify it!
    let scene2 = Scene::new("m18-concurrent-edit-check", &["a"]);
    let dir2 = scene2.dir("a");
    scene2.edit("a", "c1", "src/lib.rs", "pub fn ok() {}\n");
    agy_hook(
        &scene2,
        "PreToolUse",
        &json!({
            "hookEventName": "PreToolUse",
            "conversationId": "c1",
            "rootConversationId": "c1",
            "cwd": dir2,
            "toolCall": {"id": "b1", "name": "run_command", "args": {"CommandLine": "cargo test"}},
        }),
    );
    // Concurrent edit while cargo test is running -> records newer version!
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
        "concurrent edit during check must invalidate verification: {:?}",
        scene2.queue()
    );
}

/// #01-3: a shared-directory subagent (`Helper`) can NEVER land at any entry point
/// (`AfterTool` clean commit OR `SubagentStop`), enforced by the single `may_land` gate.
#[test]
fn helper_subagent_never_lands_at_after_tool_or_turn_end() {
    let scene = Scene::new("helper-no-land", &["a"]);
    let a = scene.dir("a");
    scene.session_start("a", "s1");

    let helper = Sub {
        id: "helper-1",
        parent: None,
    };
    scene.sub_edit("a", "s1", helper, "src/lib.rs", "pub fn from_helper() {}\n");
    scene.git(&a, &["add", "src/lib.rs"]);
    scene.git(&a, &["commit", "-qm", "helper commit"]);

    let mut post_commit = post_tool(
        &a,
        "s1",
        "Bash",
        json!({"command": "git commit -m 'helper commit'"}),
    );
    post_commit["tool_response"] = json!({"stdout": "", "stderr": "", "interrupted": false});
    let post_commit = scene.sent_by(post_commit, helper);
    scene.hook(&post_commit);
    assert!(
        scene.queue().is_empty(),
        "#01-3: Helper clean commit in AfterTool must NEVER land: {:?}",
        scene.queue()
    );

    let mut sub_stop = base(&a, "s1", "SubagentStop");
    sub_stop["stop_hook_active"] = json!(false);
    sub_stop["background_tasks"] = json!([]);
    let sub_stop = scene.sent_by(sub_stop, helper);
    scene.hook(&sub_stop);
    assert!(
        scene.queue().is_empty(),
        "#01-3: Helper SubagentStop must NEVER land: {:?}",
        scene.queue()
    );
    assert_eq!(scene.on_main("src/lib.rs").unwrap(), "pub fn x() {}\n");
}

/// #01-4: late events arriving after `SessionEnd` (`BeforeTool`, `BeforeModel`,
/// `AfterTool` clean commit, `TurnEnd`) are intercepted once at hook entry:
/// they release only the actor's holds, NEVER land, and NEVER resurrect `session.ended`.
#[test]
fn late_events_after_session_end_only_release_holds_and_never_land() {
    let scene = Scene::new("late-after-end", &["a"]);
    let a = scene.dir("a");
    scene.session_start("a", "s1");
    scene.edit("a", "s1", "src/lib.rs", "pub fn wip() {}\n");
    scene.session_end("a", "s1");
    let ended_at = scene.state("a")["session"]["ended"]
        .as_u64()
        .expect("session ended");

    // 1. Late BeforeTool must not acquire hold or resurrect session.
    scene.pre_bash("a", "s1", "late-pre", "cargo test");
    assert!(!held(&scene, "a"));

    // 2. Late BeforeModel (PostToolBatch) must not mutate session.ended.
    scene.hook(&base(&a, "s1", "PostToolBatch"));

    // 3. Late AfterTool with clean commit must NOT land.
    scene.git(&a, &["add", "src/lib.rs"]);
    scene.git(&a, &["commit", "-qm", "late commit"]);
    scene.bash("a", "s1", "git commit -m 'late commit'");
    assert!(
        scene.queue().is_empty(),
        "#01-4: late AfterTool commit after SessionEnd must not land"
    );

    // 4. Late settled Stop must NOT land or resurrect session.ended.
    assert!(scene.stop("a", "s1", Some(0), false).is_null());
    assert!(
        scene.queue().is_empty(),
        "#01-4: late TurnEnd after SessionEnd must not land"
    );
    assert_eq!(
        scene.state("a")["session"]["ended"].as_u64(),
        Some(ended_at),
        "session.ended must stay untouched after late events"
    );
    assert_eq!(scene.on_main("src/lib.rs").unwrap(), "pub fn x() {}\n");
}

/// Signal 4 (new place) and Signal 5 (idle steps) are removed: mid-turn edits across
/// places and many read steps never land, and old `aigit-agent.idleSteps` config is ignored cleanly.
#[test]
fn mid_turn_writes_and_reads_never_land_and_idle_steps_config_is_ignored() {
    let scene = Scene::new("no-signal-4-5", &["a"]);
    scene.config("aigit-agent.idleSteps", "2");
    scene.session_start("a", "s1");
    scene.edit("a", "s1", "src/lib.rs", "pub fn wip() {}\n");
    scene.edit("a", "s1", "docs/guide.md", "# wip\n");
    for _ in 0..12 {
        scene.read("a", "s1");
    }
    assert!(
        scene.queue().is_empty(),
        "mid-turn new-place edits and reads must never land: {:?}",
        scene.queue()
    );
    // `aigit-agent status` still succeeds cleanly with old `idleSteps` configured.
    let st = scene.agent_status("a");
    assert!(!st.is_null(), "status must succeed when idleSteps is set");
}
