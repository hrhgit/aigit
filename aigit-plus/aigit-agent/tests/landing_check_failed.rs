//! Failed-check landing gate: when the directory's latest completed check
//! command failed, timing signals (TurnEnd, another check
//! passing) do not auto-land until the agent commits or a check passes; versions
//! that never ran a check still land; failure state persists across sessions;
//! and when blocked, a once-only plain note is delivered on the next read or edit of
//! any file of that version.

use crate::common;

use common::{Scene, base, post_tool};
use serde_json::{Value, json};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

const EXPECTED_NOTICE: &str = "最近一次检查失败，这一版先不自动落，提交或检查通过后落";
const CONV: &str = "conv-check-failed";

fn fail_bash(scene: &Scene, dir: &str, session: &str, command: &str) -> Value {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let id = format!("fail-{}", SEQ.fetch_add(1, Ordering::Relaxed));
    scene.pre_bash(dir, session, &id, command);
    let mut payload = base(&scene.dir(dir), session, "PostToolUseFailure");
    payload["tool_name"] = json!("Bash");
    payload["tool_use_id"] = json!(id);
    payload["tool_input"] = json!({"command": command});
    payload["error"] = json!("exit status 1");
    scene.hook(&payload)
}

fn agy_hook(scene: &Scene, event: &str, payload: &Value) -> Value {
    let out = scene.host_hook("agy", event, payload);
    assert!(out.status.success(), "{event}: {out:?}");
    let text = String::from_utf8_lossy(&out.stdout);
    if text.trim().is_empty() {
        Value::Null
    } else {
        serde_json::from_str(text.trim()).expect("agy hook output is JSON")
    }
}

fn agy_said(answer: &Value) -> String {
    answer["injectSteps"][0]["systemMessage"]["systemMessage"]
        .as_str()
        .or(answer["additionalContext"].as_str())
        .or(answer["systemMessage"].as_str())
        .or(answer["reason"].as_str())
        .unwrap_or("")
        .to_string()
}

fn agy_base(dir: &Path, conv: &str, event: &str) -> Value {
    json!({
        "hookEventName": event,
        "conversationId": conv,
        "rootConversationId": conv,
        "cwd": dir,
    })
}

fn agy_pre_inv(scene: &Scene, conv: &str, num: u64) -> Value {
    let mut p = agy_base(&scene.dir("a"), conv, "PreInvocation");
    p["invocationNum"] = json!(num);
    agy_hook(scene, "PreInvocation", &p)
}

fn agy_edit(scene: &Scene, conv: &str, id: &str, rel: &str, body: &str) -> Value {
    let path = scene.write("a", rel, body);
    let mut p = agy_base(&scene.dir("a"), conv, "PostToolUse");
    p["toolCall"] = json!({"id": id, "name": "edit_file", "args": {"Path": path}});
    p["result"] = json!("ok");
    p["error"] = json!("");
    agy_hook(scene, "PostToolUse", &p)
}

fn agy_read(scene: &Scene, conv: &str, id: &str, rel: &str) -> Value {
    let path = scene.dir("a").join(rel);
    let mut p = agy_base(&scene.dir("a"), conv, "PostToolUse");
    p["toolCall"] = json!({"id": id, "name": "read_file", "args": {"Path": path}});
    p["result"] = json!("contents");
    p["error"] = json!("");
    agy_hook(scene, "PostToolUse", &p)
}

fn agy_run_command(scene: &Scene, conv: &str, step: u64, cmd: &str, code: i32) {
    let dir = scene.dir("a");
    let args = json!({"CommandLine": cmd, "WaitMsBeforeAsync": 10000});
    let mut pre = agy_base(&dir, conv, "PreToolUse");
    pre["stepIndex"] = json!(step);
    pre["toolCall"] = json!({"id": format!("call-{step}"), "name": "run_command", "args": args});
    agy_hook(scene, "PreToolUse", &pre);

    let mut post = agy_base(&dir, conv, "PostToolUse");
    post["stepIndex"] = json!(step);
    post["toolCall"] = json!({"id": format!("call-{step}"), "name": "run_command", "args": args});
    post["error"] = json!("");
    post["result"] = json!(format!("Duration: 1s\nCommand exited with code {code}.\n"));
    agy_hook(scene, "PostToolUse", &post);
}

fn agy_stop(scene: &Scene, conv: &str) -> Value {
    let mut p = agy_base(&scene.dir("a"), conv, "Stop");
    p["terminationReason"] = json!("NO_TOOL_CALL");
    p["fullyIdle"] = json!(true);
    agy_hook(scene, "Stop", &p)
}

#[test]
fn failed_check_blocks_turn_end_and_delivers_notice_once_on_first_access() {
    let scene = Scene::new("check-failed-turn-end", &["a"]);
    scene.session_start("a", "s1");
    scene.edit("a", "s1", "src/lib.rs", "pub fn broken() {}\n");
    scene.edit("a", "s1", "src/other.rs", "pub fn other() {}\n");

    let fail_reply = fail_bash(&scene, "a", "s1", "cargo test");
    assert!(Scene::said(&fail_reply).is_empty(), "{fail_reply}");
    assert_eq!(
        scene.state("a")["landing"]["check_failed"],
        json!(["cargo test"])
    );
    assert!(scene.queue().is_empty());

    // TurnEnd does not land and does not force-continue the agent.
    let stop_reply = scene.stop("a", "s1", Some(0), false);
    assert!(
        stop_reply.is_null(),
        "TurnEnd must stay silent: {stop_reply}"
    );
    assert!(
        scene.queue().is_empty(),
        "TurnEnd after failed check must not land: {:?}",
        scene.queue()
    );

    // Unrelated tools must not consume the file group's notice.
    assert!(Scene::said(&scene.read_file("a", "s1", "g.txt")).is_empty());
    assert!(Scene::said(&scene.edit("a", "s1", "g.txt", "unrelated\n")).is_empty());

    // The first successful read delivers it. Neither a later read nor a write repeats it.
    let text1 = Scene::said(&scene.read_file("a", "s1", "src/lib.rs"));
    assert!(
        text1.contains(EXPECTED_NOTICE),
        "expected notice on first read of a version file, got: {text1}"
    );
    assert!(Scene::said(&scene.read_file("a", "s1", "src/other.rs")).is_empty());
    let edit1 = scene.edit("a", "s1", "src/lib.rs", "pub fn fixing() {}\n");
    assert!(Scene::said(&edit1).is_empty(), "{edit1}");

    // Editing another file of the same version must NOT repeat it.
    let edit2 = scene.edit("a", "s1", "src/other.rs", "pub fn other2() {}\n");
    assert!(
        Scene::said(&edit2).is_empty(),
        "notice must only be spoken once: {edit2}"
    );

    // Another blocked TurnEnd still does not land and does not re-arm the notice.
    assert!(scene.stop("a", "s1", Some(0), false).is_null());
    assert!(scene.queue().is_empty());
    let edit3 = scene.edit("a", "s1", "src/lib.rs", "pub fn still_fixing() {}\n");
    assert!(
        Scene::said(&edit3).is_empty(),
        "repeated TurnEnd block must not repeat the notice: {edit3}"
    );
}

#[test]
fn failed_check_blocks_other_checks_and_agy_delivers_once_at_pre_invocation() {
    let scene = Scene::new("check-failed-agy", &["a"]);
    agy_hook(
        &scene,
        "SessionStart",
        &agy_base(&scene.dir("a"), CONV, "SessionStart"),
    );

    agy_pre_inv(&scene, CONV, 1);
    agy_edit(&scene, CONV, "e1", "src/lib.rs", "pub fn red() {}\n");
    agy_run_command(&scene, CONV, 2, "cargo test -p aigit-agent", 1);
    assert!(scene.queue().is_empty());
    assert_eq!(
        scene.state("a")["landing"]["check_failed"],
        json!(["cargo test -p aigit-agent"])
    );

    // A run of reads: must not land.
    agy_pre_inv(&scene, CONV, 2);
    for step in 3..7 {
        agy_read(&scene, CONV, &format!("r{step}"), "f.txt");
    }
    assert!(
        scene.queue().is_empty(),
        "reads after failed check must not land: {:?}",
        scene.queue()
    );

    // An edit elsewhere and another check passing: must not land `src/lib.rs`
    // and must not attach the notice to `docs/guide.md`.
    agy_pre_inv(&scene, CONV, 3);
    agy_edit(&scene, CONV, "e7", "docs/guide.md", "# doc\n");
    agy_run_command(&scene, CONV, 8, "cargo clippy --all-targets", 0);
    assert!(
        scene.queue().is_empty(),
        "another check passing must not land: {:?}",
        scene.queue()
    );
    let inv4 = agy_pre_inv(&scene, CONV, 4);
    assert!(
        agy_said(&inv4).is_empty(),
        "editing unrelated area must not deliver notice: {inv4}"
    );

    // Editing `src/lib.rs` on agy queues the note for the next PreInvocation once.
    agy_edit(&scene, CONV, "e8", "src/lib.rs", "pub fn fixing() {}\n");
    let inv5 = agy_pre_inv(&scene, CONV, 5);
    assert!(
        agy_said(&inv5).contains(EXPECTED_NOTICE),
        "agy PreInvocation must deliver notice after editing version file: {inv5}"
    );

    // A second edit + PreInvocation must stay silent.
    agy_edit(&scene, CONV, "e9", "src/lib.rs", "pub fn fixing2() {}\n");
    let inv6 = agy_pre_inv(&scene, CONV, 6);
    assert!(
        agy_said(&inv6).is_empty(),
        "notice must not repeat on agy: {inv6}"
    );
}

#[test]
fn commit_after_failed_check_lands_and_next_unchecked_change_lands_at_turn_end() {
    let scene = Scene::new("check-failed-commit", &["a"]);
    scene.session_start("a", "s1");
    scene.edit("a", "s1", "src/lib.rs", "pub fn committed() {}\n");
    fail_bash(&scene, "a", "s1", "cargo clippy --all-targets");

    // TurnEnd is blocked by the failed check.
    assert!(scene.stop("a", "s1", Some(0), false).is_null());
    assert!(scene.queue().is_empty());

    // Agent explicitly commits: Signal 1 lands despite the prior failed check.
    scene.git(&scene.dir("a"), &["add", "src/lib.rs"]);
    scene.git(&scene.dir("a"), &["commit", "-qm", "wip: commit after red"]);
    let commit_reply = scene.bash("a", "s1", "git commit -m 'wip: commit after red'");
    assert!(Scene::said(&commit_reply).is_empty(), "{commit_reply}");
    assert!(
        !scene.queue().is_empty(),
        "explicit commit after failed check must land"
    );
    scene.settle();
    assert_eq!(
        scene.on_main("src/lib.rs").as_deref(),
        Some("pub fn committed() {}\n")
    );

    // After that change landed, a new edit that never ran a check lands at TurnEnd.
    scene.edit("a", "s1", "g.txt", "fresh unchecked\n");
    assert_eq!(scene.state("a")["landing"]["check_failed"], json!(null));
    assert!(scene.stop("a", "s1", Some(0), false).is_null());
    scene.settle();
    assert_eq!(scene.on_main("g.txt").as_deref(), Some("fresh unchecked\n"));

    // A later check failure on a newer version of the same change (where an
    // earlier `last_landed` already exists) must stay blocked at TurnEnd.
    scene.edit("a", "s1", "src/lib.rs", "pub fn broken_again() {}\n");
    fail_bash(&scene, "a", "s1", "cargo test");
    assert_eq!(
        scene.state("a")["landing"]["check_failed"],
        json!(["cargo test"])
    );
    let before_stop = scene.queue().len();
    assert!(scene.stop("a", "s1", Some(0), false).is_null());
    assert_eq!(
        scene.queue().len(),
        before_stop,
        "prior last_landed must not clear a newer failed check"
    );
    assert_ne!(
        scene.on_main("src/lib.rs").as_deref(),
        Some("pub fn broken_again() {}\n")
    );
}

#[test]
fn passing_check_after_failed_check_lands_and_clears_state() {
    let scene = Scene::new("check-failed-then-pass", &["a"]);
    scene.session_start("a", "s1");
    scene.edit("a", "s1", "src/lib.rs", "pub fn v1() {}\n");
    fail_bash(&scene, "a", "s1", "cargo test");
    assert!(scene.stop("a", "s1", Some(0), false).is_null());
    assert!(scene.queue().is_empty());

    // Fix the code (gets notice once) and run a passing check -> lands immediately.
    let edit_reply = scene.edit("a", "s1", "src/lib.rs", "pub fn v2_fixed() {}\n");
    assert!(Scene::said(&edit_reply).contains(EXPECTED_NOTICE));

    let pass_reply = scene.checked_bash("a", "s1", "cargo test");
    assert!(Scene::said(&pass_reply).is_empty(), "{pass_reply}");
    assert!(
        !scene.queue().is_empty(),
        "passing check after failure must land immediately"
    );
    scene.settle();
    assert_eq!(
        scene.on_main("src/lib.rs").as_deref(),
        Some("pub fn v2_fixed() {}\n")
    );
    assert!(scene.state("a")["landing"]["check_failed"].is_null());

    // Passing check that also formats/touches files clears `check_failed` so TurnEnd lands.
    scene.edit("a", "s1", "f.txt", "unformatted\n");
    fail_bash(&scene, "a", "s1", "cargo test");
    assert!(scene.stop("a", "s1", Some(0), false).is_null());
    assert_eq!(scene.queue().len(), 1, "still only first landing");

    scene.pre_bash("a", "s1", "fmt-test", "cargo fmt && cargo test");
    scene.write("a", "f.txt", "formatted\n");
    let mut post = post_tool(
        &scene.dir("a"),
        "s1",
        "Bash",
        json!({"command": "cargo fmt && cargo test"}),
    );
    post["tool_use_id"] = json!("fmt-test");
    post["tool_response"] = json!({"stdout": "", "stderr": "", "interrupted": false});
    scene.hook(&post);
    assert!(
        scene.state("a")["landing"]["check_failed"].is_null(),
        "passing check that modified files must clear check_failed"
    );
    assert!(scene.stop("a", "s1", Some(0), false).is_null());
    scene.settle();
    assert_eq!(scene.on_main("f.txt").as_deref(), Some("formatted\n"));
}

#[test]
fn never_ran_check_and_non_check_failure_still_land_at_turn_end() {
    let scene = Scene::new("check-never-ran", &["a"]);
    scene.session_start("a", "s1");

    // Never ran any check: TurnEnd lands as usual.
    scene.edit("a", "s1", "src/lib.rs", "pub fn unchecked() {}\n");
    assert!(scene.stop("a", "s1", Some(0), false).is_null());
    scene.settle();
    assert_eq!(
        scene.on_main("src/lib.rs").as_deref(),
        Some("pub fn unchecked() {}\n")
    );

    // Non-check command failing (e.g. `grep` returning 1) does NOT block TurnEnd.
    scene.edit("a", "s1", "g.txt", "after grep miss\n");
    fail_bash(&scene, "a", "s1", "grep -q missing g.txt");
    assert!(scene.state("a")["landing"]["check_failed"].is_null());
    assert!(scene.stop("a", "s1", Some(0), false).is_null());
    scene.settle();
    assert_eq!(scene.on_main("g.txt").as_deref(), Some("after grep miss\n"));
}

#[test]
fn failed_check_persists_across_session_switch_with_and_without_session_end() {
    let scene = Scene::new("check-failed-sessions", &["a"]);

    // Session 1 edits and fails a check, then closes cleanly.
    scene.session_start("a", "s1");
    scene.edit("a", "s1", "src/lib.rs", "pub fn from_s1() {}\n");
    fail_bash(&scene, "a", "s1", "cargo test");
    assert!(scene.stop("a", "s1", Some(0), false).is_null());
    assert!(scene.queue().is_empty());
    scene.session_end("a", "s1");

    // Session 2 opens and runs only read-only commands + TurnEnd: must still NOT land.
    scene.session_start("a", "s2");
    assert_eq!(
        scene.state("a")["landing"]["check_failed"],
        json!(["cargo test"])
    );
    for _ in 0..3 {
        assert!(Scene::said(&scene.read("a", "s2")).is_empty());
    }
    assert!(scene.queue().is_empty());
    assert!(scene.stop("a", "s2", Some(0), false).is_null());
    assert!(
        scene.queue().is_empty(),
        "new session after SessionEnd must inherit failed-check state"
    );

    // Session 1's notice is not handed to session 2. But once session 2's own
    // edit is held back by the same failure, it is told as well, once.
    let held = |id: &str| {
        scene.state("a")["inbox"]["notes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|n| {
                n["key"] == "check-failed"
                    && n["to"]["ids"].as_array().unwrap().contains(&json!(id))
            })
    };
    let s2_edit = scene.edit("a", "s2", "src/lib.rs", "pub fn from_s2() {}\n");
    assert!(Scene::said(&s2_edit).contains(EXPECTED_NOTICE), "{s2_edit}");
    assert!(held("s1"), "session 1 still hears it when it is back");
    let again = scene.edit("a", "s2", "src/lib.rs", "pub fn from_s2() {}\n");
    assert!(!Scene::said(&again).contains(EXPECTED_NOTICE), "{again}");

    // Abrupt switch to session 3 (no SessionEnd, e.g. agy session switch) also preserves it.
    agy_hook(
        &scene,
        "SessionStart",
        &agy_base(&scene.dir("a"), "s3", "SessionStart"),
    );
    assert_eq!(
        scene.state("a")["landing"]["check_failed"],
        json!(["cargo test"])
    );
    agy_read(&scene, "s3", "r1", "f.txt");
    agy_stop(&scene, "s3");
    assert!(
        scene.queue().is_empty(),
        "abrupt session switch must still preserve failed-check state"
    );

    // A passing check clears the failure but still waits for the writer.
    agy_run_command(&scene, "s3", 10, "cargo test", 0);
    assert!(scene.queue().is_empty());
    scene.stop("a", "s2", Some(0), false);
    assert!(
        !scene.queue().is_empty(),
        "passing check in new session must land"
    );
    scene.settle();
    assert_eq!(
        scene.on_main("src/lib.rs").as_deref(),
        Some("pub fn from_s2() {}\n")
    );
    assert!(scene.state("a")["landing"]["check_failed"].is_null());
}

#[test]
fn stale_background_check_pass_does_not_clear_newer_version_failure() {
    let scene = Scene::new("check-stale-bg-pass", &["a"]);
    let dir = scene.dir("a");
    agy_hook(
        &scene,
        "SessionStart",
        &agy_base(&dir, CONV, "SessionStart"),
    );

    // v1 edited, background check 1 starts on v1 (same check kind as v2's failure
    // so only the stale-version guard prevents it from clearing v2's failure).
    agy_pre_inv(&scene, CONV, 1);
    agy_edit(&scene, CONV, "e1", "src/lib.rs", "pub fn v1() {}\n");
    let args1 = json!({"CommandLine": "cargo test", "WaitMsBeforeAsync": 10000});
    let mut pre1 = agy_base(&dir, CONV, "PreToolUse");
    pre1["stepIndex"] = json!(2);
    pre1["toolCall"] = json!({"id": "call-2", "name": "run_command", "args": args1});
    agy_hook(&scene, "PreToolUse", &pre1);
    agy_pre_inv(&scene, CONV, 2);

    // While check 1 is still running, agent edits v2 and runs a check on v2 that fails.
    agy_edit(&scene, CONV, "e3", "src/lib.rs", "pub fn v2_bad() {}\n");
    agy_run_command(&scene, CONV, 4, "cargo test", 1);
    assert_eq!(
        scene.state("a")["landing"]["check_failed"],
        json!(["cargo test"])
    );

    // Now the stale check 1 (which started on v1 != v2) finishes with exit 0:
    // must NOT clear `check_failed` or land v2.
    let mut post1 = agy_base(&dir, CONV, "PostToolUse");
    post1["stepIndex"] = json!(2);
    post1["toolCall"] = json!({"id": "call-2", "name": "run_command", "args": args1});
    post1["error"] = json!("");
    post1["result"] = json!("Duration: 15s\nCommand exited with code 0.\n");
    agy_hook(&scene, "PostToolUse", &post1);

    assert_eq!(
        scene.state("a")["landing"]["check_failed"],
        json!(["cargo test"]),
        "stale background check on v1 must not clear check_failed on v2"
    );
    assert!(scene.queue().is_empty());
    agy_stop(&scene, CONV);
    assert!(
        scene.queue().is_empty(),
        "TurnEnd must still not land v2 after stale v1 check passed"
    );
}

#[test]
fn stale_background_fail_and_clean_start_pass_do_not_alter_newer_version() {
    let scene = Scene::new("check-stale-bg-fail", &["a"]);
    let dir = scene.dir("a");
    agy_hook(
        &scene,
        "SessionStart",
        &agy_base(&dir, CONV, "SessionStart"),
    );

    // 1. Check 1 starts on v1, then agent fixes to v2; stale Check 1 failing on v1
    //    must NOT mark check_failed on v2 or block TurnEnd.
    agy_pre_inv(&scene, CONV, 1);
    agy_edit(&scene, CONV, "e1", "src/lib.rs", "pub fn v1_bad() {}\n");
    let args1 = json!({"CommandLine": "cargo test", "WaitMsBeforeAsync": 10000});
    let mut pre1 = agy_base(&dir, CONV, "PreToolUse");
    pre1["stepIndex"] = json!(2);
    pre1["toolCall"] = json!({"id": "call-2", "name": "run_command", "args": args1});
    agy_hook(&scene, "PreToolUse", &pre1);

    agy_pre_inv(&scene, CONV, 2);
    agy_edit(&scene, CONV, "e3", "src/lib.rs", "pub fn v2_good() {}\n");
    let mut post1 = agy_base(&dir, CONV, "PostToolUse");
    post1["stepIndex"] = json!(2);
    post1["toolCall"] = json!({"id": "call-2", "name": "run_command", "args": args1});
    post1["error"] = json!("");
    post1["result"] = json!("Duration: 15s\nCommand exited with code 1.\n");
    agy_hook(&scene, "PostToolUse", &post1);

    assert!(
        scene.state("a")["landing"]["check_failed"].is_null(),
        "stale v1 failure must not poison v2"
    );
    agy_stop(&scene, CONV);
    scene.settle();
    assert_eq!(
        scene.on_main("src/lib.rs").as_deref(),
        Some("pub fn v2_good() {}\n")
    );

    // 2. Clean repo (no active version): Check 2 starts before v3 exists, then v3 is edited
    //    and fails `cargo test`. Stale Check 2 passing must NOT clear v3's failure.
    agy_pre_inv(&scene, CONV, 3);
    let mut pre2 = agy_base(&dir, CONV, "PreToolUse");
    pre2["stepIndex"] = json!(5);
    pre2["toolCall"] = json!({"id": "call-5", "name": "run_command", "args": args1});
    agy_hook(&scene, "PreToolUse", &pre2);

    agy_pre_inv(&scene, CONV, 4);
    agy_edit(&scene, CONV, "e6", "src/lib.rs", "pub fn v3_bad() {}\n");
    agy_run_command(&scene, CONV, 7, "cargo test", 1);
    assert_eq!(
        scene.state("a")["landing"]["check_failed"],
        json!(["cargo test"])
    );

    let mut post2 = agy_base(&dir, CONV, "PostToolUse");
    post2["stepIndex"] = json!(5);
    post2["toolCall"] = json!({"id": "call-5", "name": "run_command", "args": args1});
    post2["error"] = json!("");
    post2["result"] = json!("Duration: 10s\nCommand exited with code 0.\n");
    agy_hook(&scene, "PostToolUse", &post2);

    assert_eq!(
        scene.state("a")["landing"]["check_failed"],
        json!(["cargo test"]),
        "stale clean-repo check pass must not clear v3 failure"
    );
    let queued = scene.queue().len();
    agy_stop(&scene, CONV);
    assert_eq!(scene.queue().len(), queued);
}
