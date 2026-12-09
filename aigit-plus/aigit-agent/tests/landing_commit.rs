//! Clean agent commit landing boundary, `Aigit-Catch-Up` trailer detection,
//! legacy catch-up title fallback, and external/human commit non-misattribution
//! (docs/plus/agent/README.md, "什么时候落地").

mod common;

use common::{Scene, base, post_tool, wait_for};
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

/// Wait until `dir` has finished catching up to current `refs/aigit/main`
/// (`base == main` and no in-progress merge).
fn wait_caught_up(scene: &Scene, dir_name: &str, file: &str, expected: &str) {
    let dir = scene.dir(dir_name);
    let main = scene.git(&scene.repo, &["rev-parse", "refs/aigit/main"]);
    wait_for("main came into workdir", || {
        if fs::read_to_string(dir.join(file)).ok().as_deref() != Some(expected) {
            return false;
        }
        let st = scene.aigit(&dir, &["status", "--no-plugins"]);
        st["base"].as_str() == Some(main.as_str()) && st["merging"].is_null()
    });
}

#[test]
fn commit_with_clean_directory_lands_that_commit() {
    let scene = Scene::new("commit", &["a"]);
    let a = scene.dir("a");
    scene.edit("a", "s1", "src/lib.rs", "pub fn x() { 4; }\n");
    scene.git(&a, &["commit", "-qam", "make x four"]);
    scene.bash("a", "s1", "git commit -am 'make x four'");
    let version = scene.version("a");
    let (asked, _) = newest(&scene).expect("asked to land");
    assert_eq!(asked, version);
    scene.settle();
    assert_eq!(scene.on_main("src/lib.rs").unwrap(), "pub fn x() { 4; }\n");
    assert_eq!(main_subject(&scene), "make x four");
    assert!(Scene::said(&scene.edit("a", "s1", "src/lib.rs", "pub fn x() { 44; }\n")).is_empty());
    assert_eq!(scene.agent_status("a")["held"], json!([]));
}

#[test]
fn commit_leaving_uncommitted_work_does_not_land() {
    let scene = Scene::new("commit-dirty", &["a"]);
    let a = scene.dir("a");
    scene.edit("a", "s1", "src/lib.rs", "pub fn x() { 5; }\n");
    scene.git(&a, &["commit", "-qam", "half"]);
    scene.write("a", "g.txt", "half written\n");
    scene.bash("a", "s1", "git commit -am half");
    assert!(scene.queue().is_empty());
}

#[test]
fn commit_right_after_main_catch_up_still_counts_as_commit() {
    let scene = Scene::new("commit-after-catchup", &["a", "b"]);
    let a = scene.dir("a");
    scene.session_start("a", "sa");
    scene.edit("a", "sa", "src/lib.rs", "pub fn x() { 21; }\n");

    scene.edit("b", "sb", "g.txt", "from b\n");
    assert!(scene.stop("b", "sb", Some(0), false).is_null());
    wait_caught_up(&scene, "a", "g.txt", "from b\n");

    scene.git(&a, &["add", "src/lib.rs"]);
    scene.git(&a, &["commit", "-qm", "commit after catchup"]);
    scene.bash("a", "sa", "git commit -m 'commit after catchup'");
    scene.settle();
    assert_eq!(scene.on_main("src/lib.rs").unwrap(), "pub fn x() { 21; }\n");
    assert_eq!(main_subject(&scene), "commit after catchup");
}

#[test]
fn commit_followed_by_main_catch_up_uses_trailer_and_lands() {
    let scene = Scene::new("commit-before-catchup", &["a", "b"]);
    let a = scene.dir("a");
    scene.session_start("a", "sa");
    scene.edit("a", "sa", "src/lib.rs", "pub fn x() { 22; }\n");

    scene.git(&a, &["add", "src/lib.rs"]);
    scene.git(&a, &["commit", "-qm", "commit before catchup"]);
    scene.edit("b", "sb", "g.txt", "from b2\n");
    assert!(scene.stop("b", "sb", Some(0), false).is_null());
    wait_caught_up(&scene, "a", "g.txt", "from b2\n");

    // Verify kernel wrote the `Aigit-Catch-Up:` trailer on the catch-up merge commit.
    let head_body = scene.git(&a, &["log", "-1", "--format=%B", "HEAD"]);
    assert!(
        head_body.contains("Aigit-Catch-Up: "),
        "catch-up merge commit must carry Aigit-Catch-Up trailer: {head_body}"
    );

    scene.bash("a", "sa", "git commit -m 'commit before catchup'");
    scene.settle();
    assert_eq!(scene.on_main("src/lib.rs").unwrap(), "pub fn x() { 22; }\n");
    assert_eq!(main_subject(&scene), "commit before catchup");
}

#[test]
fn pure_catch_up_with_prior_local_commit_does_not_count_as_commit() {
    let scene = Scene::new("catchup-only", &["a", "b"]);
    let a = scene.dir("a");
    scene.session_start("a", "sa");
    scene.edit("a", "sa", "src/lib.rs", "pub fn x() { 23; }\n");
    scene.git(&a, &["commit", "-qam", "wip local"]);
    scene.write("a", "tmp.txt", "dirty\n");
    scene.bash("a", "sa", "git commit -am 'wip local'");
    fs::remove_file(a.join("tmp.txt")).unwrap();

    scene.edit("b", "sb", "g.txt", "from b3\n");
    assert!(scene.stop("b", "sb", Some(0), false).is_null());
    wait_caught_up(&scene, "a", "g.txt", "from b3\n");
    let entries_before = scene.queue().len();
    scene.bash("a", "sa", "ls");
    assert_eq!(
        scene.queue().len(),
        entries_before,
        "catch-up merge alone must not trigger commit landing"
    );
    assert_eq!(scene.on_main("src/lib.rs").unwrap(), "pub fn x() {}\n");
}

#[test]
fn first_after_tool_commit_lands_without_prior_session_start() {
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
        "M-17: first AfterTool commit with no prior agent_head must still land"
    );
    assert_eq!(main_subject(&scene), "first tool commit");
}

#[test]
fn wave4_replay_preserves_commit_and_avoids_pre_fmt_rejection() {
    let scene = Scene::new("wave4-97-103", &["a"]);
    let a = scene.dir("a");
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
            "PreToolUse",
            &json!({
                "hookEventName": "PreToolUse",
                "conversationId": "wave4-replay",
                "rootConversationId": "wave4-replay",
                "cwd": a,
                "toolCall": {"id": id, "name": "run_command", "args": {"CommandLine": cmd}},
            }),
        );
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

    pre_inv(2);
    run_cmd("c2", "cargo check -p demo");
    assert!(scene.queue().is_empty());

    pre_inv(3);
    scene.write("a", "src/lib.rs", "pub fn x() {\n    97;\n}\n");
    run_cmd(
        "c3",
        "cargo fmt -p demo && cargo clippy && cargo test -p demo",
    );
    assert!(scene.queue().is_empty());

    pre_inv(4);
    agy_hook(
        &scene,
        "PreToolUse",
        &json!({
            "hookEventName": "PreToolUse",
            "conversationId": "wave4-replay",
            "rootConversationId": "wave4-replay",
            "cwd": a,
            "toolCall": {"id": "c4", "name": "run_command", "args": {"CommandLine": "git add src/lib.rs && git commit -m 'feat: 真实提交说明（#97/#103）'"}},
        }),
    );
    scene.git(&a, &["add", "src/lib.rs"]);
    scene.git(&a, &["commit", "-qm", "feat: 真实提交说明（#97/#103）"]);
    agy_hook(
        &scene,
        "PostToolUse",
        &json!({
            "hookEventName": "PostToolUse",
            "conversationId": "wave4-replay",
            "rootConversationId": "wave4-replay",
            "cwd": a,
            "toolCall": {"id": "c4", "name": "run_command", "args": {"CommandLine": "git add src/lib.rs && git commit -m 'feat: 真实提交说明（#97/#103）'"}},
            "result": "Command exited with code 0.\nCommand output:\nok\n",
            "error": "",
        }),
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

#[test]
fn non_commit_landing_reuses_unlanded_and_bg_deferred_branch_commit_subject() {
    let scene = Scene::new("msg-reuse-97", &["a"]);
    let a = scene.dir("a");
    scene.session_start("a", "s1");

    // 1. Dirty sibling skips commit landing; TurnEnd reuses unlanded branch subject.
    scene.edit("a", "s1", "src/lib.rs", "pub fn x() { 971; }\n");
    scene.git(&a, &["add", "src/lib.rs"]);
    scene.git(&a, &["commit", "-qm", "refactor: 分支上的真实说明"]);
    let scratch = scene.write("a", "scratch.tmp", "temp\n");
    scene.bash("a", "s1", "git commit -m 'refactor: 分支上的真实说明'");
    assert!(scene.queue().is_empty());

    fs::remove_file(scratch).unwrap();
    assert!(scene.stop("a", "s1", Some(0), false).is_null());
    assert_eq!(main_subject(&scene), "refactor: 分支上的真实说明");

    // 2. Subsequent uncommitted edit must NOT reuse already-landed subject (kernel `last_landed.head`).
    scene.edit("a", "s1", "g.txt", "after reuse\n");
    assert!(scene.stop("a", "s1", Some(0), false).is_null());
    assert_eq!(main_subject(&scene), "a：g.txt");

    // 3. Clean commit while background command holds workdir is deferred, then TurnEnd reuses title.
    let mut bg = post_tool(
        &a,
        "s1",
        "Bash",
        json!({"command": "sleep 30", "run_in_background": true}),
    );
    bg["tool_response"] = json!({"backgroundTaskId": "bg-commit"});
    scene.hook(&bg);
    scene.edit("a", "s1", "src/lib.rs", "pub fn x() { 972; }\n");
    scene.git(&a, &["add", "src/lib.rs"]);
    scene.git(&a, &["commit", "-qm", "chore: 后台期间的提交"]);
    scene.bash("a", "s1", "git commit -m 'chore: 后台期间的提交'");
    assert_eq!(
        scene.on_main("src/lib.rs").as_deref(),
        Some("pub fn x() { 971; }\n"),
        "background hold must defer commit landing"
    );
    assert!(scene.stop("a", "s1", Some(0), false).is_null());
    assert_eq!(main_subject(&scene), "chore: 后台期间的提交");
}

/// #01-7: on hosts without `TurnStart` (agy), a human commit made between turns
/// is observed at `PreInvocation` (`BeforeModel`) via direct `.git` HEAD read and
/// is NOT misattributed as an agent commit on the next tool call.
#[test]
fn human_commit_between_turns_in_agy_does_not_land_as_agent_commit() {
    let scene = Scene::new("agy-human-commit", &["a"]);
    let a = scene.dir("a");
    let conv = "conv-human";

    agy_hook(
        &scene,
        "SessionStart",
        &json!({"hookEventName": "SessionStart", "conversationId": conv, "rootConversationId": conv, "cwd": a}),
    );
    agy_hook(
        &scene,
        "Stop",
        &json!({
            "hookEventName": "Stop",
            "conversationId": conv,
            "rootConversationId": conv,
            "cwd": a,
            "terminationReason": "NO_TOOL_CALL",
            "fullyIdle": true,
            "error": "",
            "continuationActive": false,
        }),
    );

    // Human makes a local commit between turns while agy is idle.
    scene.write("a", "f.txt", "human wip commit\n");
    scene.git(&a, &["add", "f.txt"]);
    scene.git(&a, &["commit", "-qm", "human between turns"]);

    // Turn 2 starts in agy with PreInvocation (no TurnStart), then a shell `ls`.
    agy_hook(
        &scene,
        "PreInvocation",
        &json!({"hookEventName": "PreInvocation", "conversationId": conv, "rootConversationId": conv, "cwd": a, "invocationNum": 2}),
    );
    agy_hook(
        &scene,
        "PostToolUse",
        &json!({
            "hookEventName": "PostToolUse",
            "conversationId": conv,
            "rootConversationId": conv,
            "cwd": a,
            "toolCall": {"id": "t-ls", "name": "run_command", "args": {"CommandLine": "ls"}},
            "result": "Command exited with code 0.\n",
            "error": "",
        }),
    );
    assert!(
        scene.queue().is_empty(),
        "#01-7: human commit between turns must not be landed as agent commit: {:?}",
        scene.queue()
    );
    assert_eq!(scene.on_main("f.txt").as_deref(), Some("one\ntwo\nthree\n"));
}

/// #01-6c: a failed write tool after a catch-up merge must NOT pollute state with
/// non-existent or unedited paths, and must not trigger landing.
#[test]
fn failed_write_after_catch_up_does_not_pollute_state() {
    let scene = Scene::new("failed-write-catchup", &["a", "b"]);
    scene.session_start("a", "sa");
    scene.edit("a", "sa", "src/lib.rs", "pub fn a() {}\n");

    scene.edit("b", "sb", "g.txt", "from b\n");
    assert!(scene.stop("b", "sb", Some(0), false).is_null());
    wait_caught_up(&scene, "a", "g.txt", "from b\n");

    let entries_before = scene.queue().len();
    let mut failed = base(&scene.dir("a"), "sa", "PostToolUseFailure");
    failed["tool_name"] = json!("Edit");
    failed["tool_input"] = json!({"file_path": scene.dir("a").join("docs/nope.md")});
    failed["error"] = json!("old_string not found");
    scene.hook(&failed);

    assert_eq!(scene.queue().len(), entries_before);
    let raw = scene.state("a").to_string();
    assert!(
        !raw.contains("docs/nope.md"),
        "#01-6c: failed write after catch-up must not pollute state: {raw}"
    );
}
