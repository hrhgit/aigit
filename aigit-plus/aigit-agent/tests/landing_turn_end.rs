//! Turn-end landing boundaries, BeforeTool->AfterTool check verification,
//! single `may_land` gate, and unified late-after-end handling
//! (docs/plus/agent/landing.md, "落地边界").

use crate::common;

use common::wake::{agy_edit, agy_hook, agy_session_start};
use common::{
    Scene, Sub, assert_idle_unconfirmed, base, kernel_holds as held, main_subject, post_tool,
    wait_caught_up,
};
use serde_json::{Value, json};

fn newest(scene: &Scene) -> Option<(String, String)> {
    scene.queue().first().map(|e| {
        (
            e["version"].as_str().unwrap_or("").to_string(),
            e["state"].as_str().unwrap_or("").to_string(),
        )
    })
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
fn turn_end_lands_when_complete() {
    let scene = Scene::new("turn-end", &["a"]);
    scene.edit("a", "s1", "src/lib.rs", "pub fn x() { 2; }\n");
    let answer = scene.stop("a", "s1", Some(0), false);
    assert!(answer.is_null(), "landed: nothing to say, got {answer}");
    assert_eq!(scene.on_main("src/lib.rs").unwrap(), "pub fn x() { 2; }\n");
}

#[test]
fn turn_end_lands_when_unknown_and_every_time_while_bg_running() {
    let scene = Scene::new("always-land-turn-end", &["a", "b"]);
    scene.edit("a", "s1", "src/lib.rs", "pub fn x() { 3; }\n");
    // `background_tasks` missing, no background task open -> still lands current version.
    assert!(scene.stop("a", "s1", None, false).is_null());
    scene.settle();
    assert_eq!(scene.on_main("src/lib.rs").unwrap(), "pub fn x() { 3; }\n");
    // A dev server keeps running over several turns: each turn end lands the
    // uncommitted edits, keeps the hold and leaves the session idle, unconfirmed,
    // also after others landed.
    for n in 4..7 {
        let text = format!("pub fn x() {{ {n}; }}\n");
        scene.edit("a", "s1", "src/lib.rs", &text);
        assert!(scene.stop("a", "s1", Some(1), false).is_null());
        scene.settle();
        assert_eq!(scene.on_main("src/lib.rs").unwrap(), text);
        assert!(held(&scene, "a"));
        assert_idle_unconfirmed(&scene, "a");
        if n == 5 {
            scene.edit("b", "s2", "g.txt", "from b\n");
            assert!(scene.stop("b", "s2", Some(0), false).is_null());
            scene.settle();
        }
    }
    assert_eq!(scene.on_main("g.txt").unwrap(), "from b\n");
    assert!(scene.stop("a", "s1", Some(0), false).is_null());
    assert!(!held(&scene, "a"));
}

#[test]
fn passing_check_requires_before_tool_snapshot_and_lands_immediately() {
    let scene = Scene::new("check-verify", &["a"]);
    scene.edit("a", "s1", "src/lib.rs", "pub fn x() { 6; }\n");
    let version = scene.version("a");

    // 1. A check without `BeforeTool` snapshot does NOT verify or land.
    assert!(Scene::said(&scene.bash("a", "s1", "cargo test")).is_empty());
    assert!(
        scene.queue().is_empty(),
        "AfterTool without BeforeTool must not verify version"
    );

    // 2. With `foregroundHold = 0`, `BeforeTool` skips snapshot -> does NOT verify or land.
    scene.config("aigit-agent.foregroundHold", "0");
    assert!(Scene::said(&scene.checked_bash("a", "s1", "cargo test")).is_empty());
    assert!(
        scene.queue().is_empty(),
        "foregroundHold=0 skips BeforeTool so check must not verify"
    );
    scene.config("aigit-agent.foregroundHold", "600");

    // 3. A failed check (even with `BeforeTool`) does NOT verify or land.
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
    assert!(scene.queue().is_empty());

    // 4. Passing foreground check with matching `BeforeTool` + unchanged version lands IMMEDIATELY.
    let said = Scene::said(&scene.checked_bash("a", "s1", "cd . && cargo test --workspace"));
    assert!(said.is_empty(), "landing check says nothing: {said}");
    assert_eq!(newest(&scene).expect("asked immediately").0, version);
    scene.settle();
    assert_eq!(scene.on_main("src/lib.rs").unwrap(), "pub fn x() { 6; }\n");
}

#[test]
fn background_or_nonzero_codex_check_does_not_verify() {
    let scene = Scene::new("codex-bg-check", &["a"]);
    let dir = scene.dir("a");
    scene.host_reply("codex", &base(&dir, "s1", "SessionStart"));
    let path = scene.write("a", "src/lib.rs", "pub fn x() { 61; }\n");
    scene.host_reply(
        "codex",
        &post_tool(&dir, "s1", "Edit", json!({"file_path": path})),
    );
    assert!(scene.queue().is_empty());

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
    assert!(
        scene.queue().is_empty(),
        "background or failed check must not land immediately"
    );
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
    assert!(scene.queue().is_empty());

    // Wrapper with flags (`timeout -k 5 30 cargo test`, #01-8) lands immediately.
    let version = scene.version("a");
    scene.checked_bash("a", "s1", "timeout -k 5 30 cargo test");
    assert_eq!(newest(&scene).expect("asked immediately").0, version);
    scene.settle();

    // Configured `aigit-agent.check` lands immediately.
    scene.config("aigit-agent.check", "./run-checks");
    scene.edit("a", "s1", "src/lib.rs", "pub fn x() { 77; }\n");
    let v2 = scene.version("a");
    scene.checked_bash("a", "s1", "./run-checks --fast");
    assert_eq!(newest(&scene).expect("asked v2 immediately").0, v2);
}

#[test]
fn landings_not_from_a_commit_say_the_directory_and_its_files() {
    let scene = Scene::new("message", &["a"]);
    scene.edit("a", "s1", "src/lib.rs", "pub fn x() { 13; }\n");
    assert!(scene.stop("a", "s1", Some(0), false).is_null());
    scene.settle();
    assert_eq!(main_subject(&scene), "a：src/lib.rs");

    for name in ["src/d.rs", "src/b.rs", "src/c.rs", "src/a.rs"] {
        scene.edit("a", "s1", name, "fn f() {}\n");
    }
    assert!(scene.stop("a", "s1", Some(0), false).is_null());
    scene.settle();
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
fn check_after_main_catch_up_marks_verified_and_lands_immediately() {
    let scene = Scene::new("m06-catchup-check", &["a", "b"]);
    scene.session_start("a", "sa");
    scene.edit("a", "sa", "src/lib.rs", "pub fn x() { 60; }\n");

    // `b` lands an unrelated file; `a` catches up automatically (new base, no new version yet).
    scene.edit("b", "sb", "g.txt", "from b\n");
    assert!(scene.stop("b", "sb", Some(0), false).is_null());
    wait_caught_up(&scene, "a", "g.txt", "from b\n");

    // `a` runs `cargo test` with BeforeTool->AfterTool: publish records a base-only
    // version v2 (0 user files changed), so v2 is still verified and lands immediately!
    scene.checked_bash("a", "sa", "cargo test");
    scene.settle();
    assert_eq!(
        scene.on_main("src/lib.rs").as_deref(),
        Some("pub fn x() { 60; }\n"),
        "M-06: passing check right after catch_up must land verified version immediately"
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
    assert!(
        scene.queue().is_empty(),
        "M-18: background `&` or quoted `;` must not verify/land: {:?}",
        scene.queue()
    );

    // Concurrent Edit between BeforeTool(cargo test) and AfterTool(cargo test) creates a
    // newer version, so AfterTool sees `cur_ver != start_ver` and does NOT land it!
    let scene2 = Scene::new("m18-concurrent-edit-check", &["a"]);
    let dir2 = scene2.dir("a");
    agy_session_start(&scene2, "a", "c1");
    agy_edit(&scene2, "a", "c1", "src/lib.rs", "pub fn ok() {}\n");
    let checked_version = scene2.version("a");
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
    assert_ne!(scene2.version("a"), checked_version);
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
    assert!(
        scene2.queue().is_empty(),
        "concurrent edit during check must invalidate immediate check landing: {:?}",
        scene2.queue()
    );
}

/// A shared-directory subagent follows the same landing boundary as any other
/// hook actor.
#[test]
fn shared_directory_subagent_lands_at_after_tool_and_turn_end() {
    let scene = Scene::new("shared-subagent-land", &["a"]);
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
    scene.settle();
    assert_eq!(
        scene.on_main("src/lib.rs").as_deref(),
        Some("pub fn from_helper() {}\n")
    );

    scene.sub_edit("a", "s1", helper, "g.txt", "subagent turn edit\n");
    let mut sub_stop = base(&a, "s1", "SubagentStop");
    sub_stop["stop_hook_active"] = json!(false);
    sub_stop["background_tasks"] = json!([]);
    let sub_stop = scene.sent_by(sub_stop, helper);
    scene.hook(&sub_stop);
    assert_eq!(
        scene.on_main("g.txt").as_deref(),
        Some("subagent turn edit\n")
    );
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

    // 4. Late complete Stop must NOT land or resurrect session.ended.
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
