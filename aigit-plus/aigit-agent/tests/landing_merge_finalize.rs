//! Merge finalization as a landing boundary (agentfix16 #3):
//! when a tool call moves `HEAD` to a new merge commit carrying unlanded local
//! commits of this directory, it is a landing boundary and lands immediately
//! using the unlanded commit title(s), never the merge commit's own title.

mod common;

use common::wake::agy_hook;
use common::{Scene, main_subject};
use serde_json::json;

fn run_shell_tool(
    scene: &Scene,
    dir: &str,
    conv: &str,
    id: &str,
    cmd: &str,
    action: impl FnOnce(),
) {
    let cwd = scene.dir(dir);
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
    action();
    agy_hook(
        scene,
        "PostToolUse",
        &json!({
            "hookEventName": "PostToolUse",
            "conversationId": conv,
            "rootConversationId": conv,
            "cwd": cwd,
            "toolCall": {"id": id, "name": "run_command", "args": {"CommandLine": cmd}},
            "result": "Command exited with code 0.\n\nCommand output:\nok\n",
            "error": "",
        }),
    );
}

#[test]
fn merge_finalize_via_aigit_merge_and_sync_lands_unlanded_commit_immediately() {
    let scene = Scene::new("merge-finalize-aigit", &["a", "b"]);
    let a = scene.dir("a");
    let conv = "conv-kmisc";

    agy_hook(
        &scene,
        "SessionStart",
        &json!({"hookEventName": "SessionStart", "conversationId": conv, "rootConversationId": conv, "cwd": a}),
    );
    // `a` edits f.txt before `b` lands a conflicting edit on main.
    let p = scene.write("a", "f.txt", "one\nfrom a W09\nthree\n");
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

    // `b` lands a conflicting change to f.txt on main.
    scene.edit("b", "sb", "f.txt", "one\nfrom b main\nthree\n");
    assert!(scene.stop("b", "sb", Some(0), false).is_null());
    scene.settle();
    assert_eq!(
        scene.on_main("f.txt").as_deref(),
        Some("one\nfrom b main\nthree\n")
    );

    // 1. `a` commits W09 in a tool call; landing is blocked by main conflict.
    run_shell_tool(
        &scene,
        "a",
        conv,
        "c-commit",
        "git add f.txt && git commit -m 'kmisc(W09): fix conflict boundary'",
        || {
            scene.git(&a, &["add", "f.txt"]);
            scene.git(&a, &["commit", "-qm", "kmisc(W09): fix conflict boundary"]);
        },
    );
    scene.settle();
    assert_eq!(
        scene.on_main("f.txt").as_deref(),
        Some("one\nfrom b main\nthree\n"),
        "W09 must still be blocked by conflict before merge"
    );

    // 2. In one shell tool call: `aigit merge`, resolve conflict, `aigit sync`.
    run_shell_tool(
        &scene,
        "a",
        conv,
        "c-merge",
        "aigit merge && resolve && aigit sync",
        || {
            let merge_out = scene.aigit(&a, &["merge"]);
            assert_eq!(merge_out["ok"], true, "{merge_out}");
            scene.write("a", "f.txt", "one\nmerged a W09 and b\nthree\n");
            let sync_out = scene.aigit(&a, &["sync"]);
            assert_eq!(sync_out["ok"], true, "{sync_out}");
            assert!(
                scene.git(&a, &["status", "--porcelain"]).is_empty(),
                "a should sit cleanly on the merge commit"
            );
            let parents = scene.git(&a, &["log", "-1", "--format=%P", "HEAD"]);
            assert_eq!(
                parents.split_whitespace().count(),
                2,
                "HEAD must be a 2-parent merge commit: {parents}"
            );
        },
    );

    // 3. Merge finalization must have triggered landing immediately with W09's title.
    scene.settle();
    assert_eq!(
        scene.on_main("f.txt").as_deref(),
        Some("one\nmerged a W09 and b\nthree\n"),
        "merge finalization carrying unlanded W09 must land immediately"
    );
    assert_eq!(
        main_subject(&scene),
        "kmisc(W09): fix conflict boundary",
        "landing title must come from unlanded commit(s), not merge commit"
    );
}

#[test]
fn git_merge_finalize_lands_with_unlanded_commit_title_not_merge_title() {
    let scene = Scene::new("merge-finalize-git", &["a", "b"]);
    let a = scene.dir("a");
    let conv = "conv-git-merge";

    agy_hook(
        &scene,
        "SessionStart",
        &json!({"hookEventName": "SessionStart", "conversationId": conv, "rootConversationId": conv, "cwd": a}),
    );
    let p = scene.write("a", "f.txt", "one\nfrom a W09\nthree\n");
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

    scene.edit("b", "sb", "f.txt", "one\nfrom b main\nthree\n");
    assert!(scene.stop("b", "sb", Some(0), false).is_null());
    scene.settle();

    run_shell_tool(
        &scene,
        "a",
        conv,
        "c-commit",
        "git add f.txt && git commit -m 'kmisc(W09): git merge path'",
        || {
            scene.git(&a, &["add", "f.txt"]);
            scene.git(&a, &["commit", "-qm", "kmisc(W09): git merge path"]);
        },
    );
    scene.settle();
    assert_eq!(
        scene.on_main("f.txt").as_deref(),
        Some("one\nfrom b main\nthree\n")
    );

    // Resolve via plain `git merge refs/aigit/main` + `git commit -m "Merge branch ..."`.
    run_shell_tool(
        &scene,
        "a",
        conv,
        "c-git-merge",
        "git merge refs/aigit/main && resolve && git commit --no-edit",
        || {
            let status = std::process::Command::new("git")
                .current_dir(&a)
                .args(["merge", "refs/aigit/main"])
                .status()
                .unwrap();
            assert!(!status.success(), "expected git merge conflict");
            scene.write("a", "f.txt", "one\nmerged via git\nthree\n");
            scene.git(&a, &["add", "f.txt"]);
            scene.git(&a, &["commit", "-qm", "Merge branch 'main' into aigit/a"]);
        },
    );

    scene.settle();
    assert_eq!(
        scene.on_main("f.txt").as_deref(),
        Some("one\nmerged via git\nthree\n")
    );
    assert_eq!(
        main_subject(&scene),
        "kmisc(W09): git merge path",
        "must not use 'Merge branch ...' subject when landing merge finalization"
    );
}

#[test]
fn merge_finalize_with_multiple_unlanded_commits_lands_with_their_titles() {
    let scene = Scene::new("merge-finalize-multi", &["a", "b"]);
    let a = scene.dir("a");
    let conv = "conv-multi";

    agy_hook(
        &scene,
        "SessionStart",
        &json!({"hookEventName": "SessionStart", "conversationId": conv, "rootConversationId": conv, "cwd": a}),
    );
    let p = scene.write("a", "f.txt", "one\nfrom a W08\nthree\n");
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

    scene.edit("b", "sb", "f.txt", "one\nfrom b main\nthree\n");
    assert!(scene.stop("b", "sb", Some(0), false).is_null());
    scene.settle();

    // Two unlanded local commits while blocked by conflict.
    run_shell_tool(
        &scene,
        "a",
        conv,
        "c-w08",
        "git commit -am 'kmisc(W08): first part'",
        || {
            scene.git(&a, &["add", "f.txt"]);
            scene.git(&a, &["commit", "-qm", "kmisc(W08): first part"]);
        },
    );
    run_shell_tool(
        &scene,
        "a",
        conv,
        "c-w09",
        "git commit -am 'kmisc(W09): second part'",
        || {
            scene.write("a", "g.txt", "extra from W09\n");
            scene.git(&a, &["add", "g.txt"]);
            scene.git(&a, &["commit", "-qm", "kmisc(W09): second part"]);
        },
    );
    scene.settle();
    assert_eq!(
        scene.on_main("f.txt").as_deref(),
        Some("one\nfrom b main\nthree\n")
    );

    // Resolve and sync in one shell call.
    run_shell_tool(
        &scene,
        "a",
        conv,
        "c-merge",
        "aigit merge && resolve && aigit sync",
        || {
            let merge_out = scene.aigit(&a, &["merge"]);
            assert_eq!(merge_out["ok"], true, "{merge_out}");
            scene.write("a", "f.txt", "one\nmerged W08+W09 and b\nthree\n");
            let sync_out = scene.aigit(&a, &["sync"]);
            assert_eq!(sync_out["ok"], true, "{sync_out}");
        },
    );

    scene.settle();
    assert_eq!(
        scene.on_main("f.txt").as_deref(),
        Some("one\nmerged W08+W09 and b\nthree\n")
    );
    assert_eq!(scene.on_main("g.txt").as_deref(), Some("extra from W09\n"));
    let body = scene.git(
        &scene.repo,
        &["log", "-1", "--format=%B", "refs/aigit/main"],
    );
    assert_eq!(main_subject(&scene), "kmisc(W09): second part");
    assert!(
        body.contains("kmisc(W08): first part") && body.contains("kmisc(W09): second part"),
        "multi-commit landing message should mention both unlanded commits: {body}"
    );
}

#[test]
fn merge_finalize_without_unlanded_own_commits_does_not_trigger_commit_landing() {
    let scene = Scene::new("merge-finalize-no-own", &["a", "b"]);
    let a = scene.dir("a");
    let conv = "conv-no-own";

    agy_hook(
        &scene,
        "SessionStart",
        &json!({"hookEventName": "SessionStart", "conversationId": conv, "rootConversationId": conv, "cwd": a}),
    );
    // `a` first lands one commit so its branch carries a landed commit history,
    // then makes ONLY an uncommitted edit conflicting with `b`.
    let p = scene.write("a", "g.txt", "landed g\n");
    agy_hook(
        &scene,
        "PostToolUse",
        &json!({
            "hookEventName": "PostToolUse",
            "conversationId": conv,
            "rootConversationId": conv,
            "cwd": a,
            "toolCall": {"id": "e0", "name": "edit_file", "args": {"Path": p}},
            "result": "ok",
            "error": "",
        }),
    );
    run_shell_tool(
        &scene,
        "a",
        conv,
        "c-first",
        "git commit -am 'already landed commit'",
        || {
            scene.git(&a, &["add", "g.txt"]);
            scene.git(&a, &["commit", "-qm", "already landed commit"]);
        },
    );
    scene.settle();
    assert_eq!(scene.on_main("g.txt").as_deref(), Some("landed g\n"));

    // Uncommitted edit to f.txt in `a`, conflicting with `b`'s landed edit.
    let pf = scene.write("a", "f.txt", "one\nuncommitted a\nthree\n");
    agy_hook(
        &scene,
        "PostToolUse",
        &json!({
            "hookEventName": "PostToolUse",
            "conversationId": conv,
            "rootConversationId": conv,
            "cwd": a,
            "toolCall": {"id": "e1", "name": "edit_file", "args": {"Path": pf}},
            "result": "ok",
            "error": "",
        }),
    );
    scene.edit("b", "sb", "f.txt", "one\nfrom b\nthree\n");
    assert!(scene.stop("b", "sb", Some(0), false).is_null());
    scene.settle();

    let queue_before = scene.queue().len();
    run_shell_tool(
        &scene,
        "a",
        conv,
        "c-merge-only",
        "aigit merge && resolve && aigit sync",
        || {
            let merge_out = scene.aigit(&a, &["merge"]);
            assert_eq!(merge_out["ok"], true, "{merge_out}");
            scene.write("a", "f.txt", "one\nmerged uncommitted\nthree\n");
            let sync_out = scene.aigit(&a, &["sync"]);
            assert_eq!(sync_out["ok"], true, "{sync_out}");
        },
    );
    assert_eq!(
        scene.queue().len(),
        queue_before,
        "merge finalization with no unlanded own commits must not land as commit boundary"
    );
    assert_eq!(
        scene.on_main("f.txt").as_deref(),
        Some("one\nfrom b\nthree\n")
    );
}
