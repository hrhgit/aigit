//! Clean agent commit landing boundary, `Aigit-Catch-Up` trailer detection,
//! and external/human commit non-misattribution (docs/plus/agent/landing.md, "落地边界").

use crate::common;

use common::wake::agy_hook;
use common::{Scene, base, main_subject, post_tool, wait_caught_up, wait_for};
use serde_json::json;

fn newest(scene: &Scene) -> Option<(String, String)> {
    scene.queue().first().map(|e| {
        (
            e["version"].as_str().unwrap_or("").to_string(),
            e["state"].as_str().unwrap_or("").to_string(),
        )
    })
}

#[test]
fn commit_with_clean_directory_lands_that_commit() {
    let scene = Scene::new("commit", &["a"]);
    let a = scene.dir("a");
    scene.edit("a", "s1", "src/lib.rs", "pub fn x() { 4; }\n");
    let change = scene.status("a")["status"]["change"]["id"]
        .as_str()
        .expect("open change")
        .to_string();
    scene.git(&a, &["commit", "-qam", "make x four"]);
    scene.bash("a", "s1", "git commit -am 'make x four'");
    scene.settle();
    let version = scene.aigit(&scene.repo, &["show", &change])["version"]["commit"]
        .as_str()
        .expect("a version")
        .to_string();
    let (asked, _) = newest(&scene).expect("asked to land");
    assert_eq!(asked, version);
    assert_eq!(scene.on_main("src/lib.rs").unwrap(), "pub fn x() { 4; }\n");
    assert_eq!(main_subject(&scene), "make x four");
    assert!(Scene::said(&scene.edit("a", "s1", "src/lib.rs", "pub fn x() { 44; }\n")).is_empty());
    assert_eq!(scene.agent_status("a")["held"], json!([]));
}

#[test]
fn commit_with_uncommitted_work_still_lands_with_commit_subject() {
    let scene = Scene::new("commit-dirty", &["a"]);
    let a = scene.dir("a");
    scene.edit("a", "s1", "src/lib.rs", "pub fn x() { 5; }\n");
    scene.git(&a, &["commit", "-qam", "half"]);
    scene.write("a", "g.txt", "half written\n");
    scene.bash("a", "s1", "git commit -am half");
    scene.settle();
    assert_eq!(
        scene.on_main("src/lib.rs").as_deref(),
        Some("pub fn x() { 5; }\n")
    );
    assert_eq!(scene.on_main("g.txt").as_deref(), Some("half written\n"));
    assert_eq!(main_subject(&scene), "half");
}

#[test]
fn compound_command_commit_with_publish_counts_as_commit_boundary() {
    let scene = Scene::new("commit-compound", &["a"]);
    let a = scene.dir("a");
    let conv = "conv-compound";
    agy_hook(
        &scene,
        "SessionStart",
        &json!({"hookEventName": "SessionStart", "conversationId": conv, "rootConversationId": conv, "cwd": a}),
    );
    let p = scene.write("a", "src/lib.rs", "pub fn x() { 46; }\n");
    agy_hook(
        &scene,
        "PostToolUse",
        &json!({
            "hookEventName": "PostToolUse",
            "conversationId": conv,
            "rootConversationId": conv,
            "cwd": a,
            "toolCall": {"id": "e1", "name": "edit_file", "args": {"Path": p}},
            "result": "ok",
            "error": "",
        }),
    );

    let cmd = "cargo fmt && aigit sync && git add -A && git commit -m 'plusmisc(4/6): compound' && aigit publish && aigit status";
    agy_hook(
        &scene,
        "PreToolUse",
        &json!({
            "hookEventName": "PreToolUse",
            "conversationId": conv,
            "rootConversationId": conv,
            "cwd": a,
            "toolCall": {"id": "c-comp", "name": "run_command", "args": {"CommandLine": cmd}},
        }),
    );
    scene.aigit(&a, &["sync"]);
    scene.git(&a, &["add", "-A"]);
    scene.git(&a, &["commit", "-qm", "plusmisc(4/6): compound"]);
    scene.aigit(&a, &["publish"]);
    agy_hook(
        &scene,
        "PostToolUse",
        &json!({
            "hookEventName": "PostToolUse",
            "conversationId": conv,
            "rootConversationId": conv,
            "cwd": a,
            "toolCall": {"id": "c-comp", "name": "run_command", "args": {"CommandLine": cmd}},
            "result": "Command exited with code 0.\n\nCommand output:\nok\n",
            "error": "",
        }),
    );
    scene.settle();
    assert_eq!(
        scene.on_main("src/lib.rs").as_deref(),
        Some("pub fn x() { 46; }\n")
    );
    assert_eq!(main_subject(&scene), "plusmisc(4/6): compound");
}

#[test]
fn backgrounded_command_commit_after_before_model_counts_as_commit_boundary() {
    let scene = Scene::new("commit-bg-after", &["a"]);
    let a = scene.dir("a");
    let conv = "conv-bg-commit";
    agy_hook(
        &scene,
        "SessionStart",
        &json!({"hookEventName": "SessionStart", "conversationId": conv, "rootConversationId": conv, "cwd": a}),
    );
    let p = scene.write("a", "src/lib.rs", "pub fn x() { 47; }\n");
    agy_hook(
        &scene,
        "PostToolUse",
        &json!({
            "hookEventName": "PostToolUse",
            "conversationId": conv,
            "rootConversationId": conv,
            "cwd": a,
            "toolCall": {"id": "e1", "name": "edit_file", "args": {"Path": p}},
            "result": "ok",
            "error": "",
        }),
    );

    // Command starts in PreToolUse, gets backgrounded by agy while git commit runs,
    // PreInvocation fires after HEAD moved, then delayed PostToolUse arrives.
    let cmd = "cargo fmt && aigit sync && git add -A && git commit -m 'plusmisc(4/6): bg' && aigit publish && aigit status";
    agy_hook(
        &scene,
        "PreToolUse",
        &json!({
            "hookEventName": "PreToolUse",
            "conversationId": conv,
            "rootConversationId": conv,
            "cwd": a,
            "stepIdx": 498,
            "toolCall": {"id": "c-bg", "name": "run_command", "args": {"CommandLine": cmd}},
        }),
    );
    scene.aigit(&a, &["sync"]);
    scene.git(&a, &["add", "-A"]);
    scene.git(&a, &["commit", "-qm", "plusmisc(4/6): bg"]);
    scene.aigit(&a, &["publish"]);
    agy_hook(
        &scene,
        "PreInvocation",
        &json!({
            "hookEventName": "PreInvocation",
            "conversationId": conv,
            "rootConversationId": conv,
            "cwd": a,
            "invocationNum": 2,
        }),
    );
    agy_hook(
        &scene,
        "PostToolUse",
        &json!({
            "hookEventName": "PostToolUse",
            "conversationId": conv,
            "rootConversationId": conv,
            "cwd": a,
            "stepIdx": 498,
            "toolCall": {"id": "c-bg", "name": "run_command", "args": {"CommandLine": cmd}},
            "result": "Duration: 14s\nCommand exited with code 0.\n\nCommand output:\nok\n",
            "error": "",
        }),
    );
    scene.settle();
    assert_eq!(
        scene.on_main("src/lib.rs").as_deref(),
        Some("pub fn x() { 47; }\n")
    );
    assert_eq!(main_subject(&scene), "plusmisc(4/6): bg");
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
    // Prior local commit already on branch before session starts (not made by a tool call).
    scene.write("a", "src/lib.rs", "pub fn x() { 23; }\n");
    scene.git(&a, &["commit", "-qam", "wip local"]);
    scene.aigit(&a, &["publish"]);
    scene.session_start("a", "sa");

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

fn agy_run_cmd(scene: &Scene, conv: &str, cwd: &std::path::Path, id: &str, cmd: &str) {
    agy_hook(
        scene,
        "PreToolUse",
        &json!({
            "hookEventName": "PreToolUse",
            "conversationId": conv,
            "rootConversationId": conv,
            "cwd": cwd,
            "toolCall": {"id": id, "name": "run_command", "args": {"CommandLine": cmd}},
        }),
    );
    agy_hook(
        scene,
        "PostToolUse",
        &json!({
            "hookEventName": "PostToolUse",
            "conversationId": conv,
            "rootConversationId": conv,
            "cwd": cwd,
            "toolCall": {"id": id, "name": "run_command", "args": {"CommandLine": cmd}},
            "result": "Command exited with code 0.\nCommand output:\nok\n",
            "error": "",
        }),
    );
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
        )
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

    // Mid-turn `cargo check` lands immediately -> rejected silently by pre-land hook
    // (no word injected on next PreInvocation because check is not a boundary).
    pre_inv(2);
    agy_run_cmd(&scene, "wave4-replay", &a, "c2", "cargo check -p demo");
    scene.settle();
    assert_eq!(scene.queue().len(), 1);
    assert_eq!(scene.queue()[0]["state"], "rejected");

    let pre3 = pre_inv(3);
    assert_eq!(
        pre3,
        json!({}),
        "mid-turn rejection must not interrupt: {pre3}"
    );
    scene.write("a", "src/lib.rs", "pub fn x() {\n    97;\n}\n");
    agy_run_cmd(
        &scene,
        "wave4-replay",
        &a,
        "c3",
        "cargo fmt -p demo && cargo clippy && cargo test -p demo",
    );
    scene.settle();

    pre_inv(4);
    let commit_cmd = "git add src/lib.rs && git commit -m 'feat: 真实提交说明（#97/#103）'";
    agy_hook(
        &scene,
        "PreToolUse",
        &json!({
            "hookEventName": "PreToolUse",
            "conversationId": "wave4-replay",
            "rootConversationId": "wave4-replay",
            "cwd": a,
            "toolCall": {"id": "c4", "name": "run_command", "args": {"CommandLine": commit_cmd}},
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
            "toolCall": {"id": "c4", "name": "run_command", "args": {"CommandLine": commit_cmd}},
            "result": "Command exited with code 0.\nCommand output:\nok\n",
            "error": "",
        }),
    );
    scene.settle();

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

    // 1. Pre-existing local branch commit: TurnEnd (non-commit landing) reuses its subject.
    scene.write("a", "src/lib.rs", "pub fn x() { 971; }\n");
    scene.git(&a, &["add", "src/lib.rs"]);
    scene.git(&a, &["commit", "-qm", "refactor: 分支上的真实说明"]);
    scene.aigit(&a, &["publish"]);
    scene.session_start("a", "s1");
    assert!(scene.queue().is_empty());

    assert!(scene.stop("a", "s1", Some(0), false).is_null());
    scene.settle();
    assert_eq!(main_subject(&scene), "refactor: 分支上的真实说明");

    // 2. Subsequent uncommitted edit must NOT reuse already-landed subject (kernel `last_landed.head`).
    scene.edit("a", "s1", "g.txt", "after reuse\n");
    assert!(scene.stop("a", "s1", Some(0), false).is_null());
    scene.settle();
    assert_eq!(main_subject(&scene), "a：g.txt");
    // Wait until `a` catches up with its own landed `g.txt` so the working tree is clean.
    wait_for("a workdir clean after landing g.txt", || {
        scene.git(&a, &["status", "--porcelain"]).is_empty()
    });

    // 3. Clean commit while a background command is open does not land yet;
    //    the turn end that reports no background work lands it with its title.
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
    scene.settle();
    assert_eq!(
        scene.on_main("src/lib.rs").as_deref(),
        Some("pub fn x() { 971; }\n"),
        "an open background task keeps the commit from landing"
    );
    assert_eq!(scene.aigit(&a, &["hold", "--list"])["held"], true);

    assert!(scene.stop("a", "s1", Some(0), false).is_null());
    scene.settle();
    assert_eq!(
        scene.on_main("src/lib.rs").as_deref(),
        Some("pub fn x() { 972; }\n")
    );
    assert_eq!(main_subject(&scene), "chore: 后台期间的提交");
    assert_eq!(scene.aigit(&a, &["hold", "--list"])["held"], false);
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
