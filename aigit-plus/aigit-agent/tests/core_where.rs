//! Which work directory a hook call is about (docs/plus/agent/subagents.md,
//! `where_dir::resolve`): the one holding the files the call names, else the session's.

use crate::common;

use common::{Scene, hook_git_trace, post_tool, tell, undelivered};
use serde_json::json;
use std::fs;
use std::path::Path;

#[test]
fn a_file_written_in_another_work_directory_is_recorded_there() {
    let scene = Scene::new("where-file", &["a", "b"]);
    scene.session_start("a", "sa");
    // A subagent of a's session writes b's file by its absolute path.
    let path = scene.write("b", "g.txt", "from a's session\n");
    scene.hook(&post_tool(
        &scene.dir("a"),
        "sa",
        "Edit",
        json!({"file_path": path}),
    ));
    let b = scene.status("b");
    assert!(b["status"]["version"].is_object(), "{b}");
    assert!(
        scene.state("b")["session"]["id"].is_null(),
        "visitor write must not hijack target directory's session"
    );
    assert!(scene.status("a")["status"]["version"].is_null());
    // A relative path is the session's directory's.
    scene.write("a", "f.txt", "a\n");
    scene.hook(&post_tool(
        &scene.dir("a"),
        "sa",
        "Edit",
        json!({"file_path": "f.txt"}),
    ));
    let target = common::tell(
        &scene,
        "a",
        &[
            "--key",
            "writer",
            "--to-writers",
            "--path",
            "f.txt",
            "--text",
            "writer",
        ],
    );
    assert_eq!(target["to"], json!(["sa"]));
}

#[test]
fn a_call_with_no_path_or_a_path_elsewhere_is_the_sessions_directory() {
    let scene = Scene::new("where-cwd", &["a", "b"]);
    scene.session_start("a", "sa");
    scene.write("a", "f.txt", "by a command\n");
    scene.bash("a", "sa", "echo x > f.txt");
    assert!(scene.status("a")["status"]["version"].is_object());
    // A file in no directory of a repository using aigit.
    let outside = scene.root.join("outside.txt");
    std::fs::write(&outside, "x\n").unwrap();
    scene.write("a", "g.txt", "and g\n");
    let before = scene.state("a")["repo"]["version_seq"].clone();
    let payload = post_tool(
        &scene.dir("a"),
        "sa",
        "Write",
        json!({"file_path": outside}),
    );
    scene.hook(&payload);
    assert_eq!(
        scene.state("a")["repo"]["version_seq"],
        before,
        "nothing of a's written"
    );
    assert!(scene.status("b")["status"]["version"].is_null());
}

/// Followups #55 (agent side): writing outside `event.cwd` into the main
/// checkout (`aigit.main` worktree) attaches a warning in that tool call's
/// result (and on next `PreInvocation` for hosts like agy) without polluting
/// the main checkout's agent state.
#[test]
fn writing_into_main_checkout_from_worktree_warns_in_tool_result() {
    let scene = Scene::new("where-main-checkout", &["a", "b"]);
    scene.session_start("a", "sa");

    // 1. Claude PostToolUse editing a file in the main checkout (`scene.repo`).
    let main_file = scene.repo.join("f.txt");
    std::fs::write(&main_file, "touched main directly\n").unwrap();
    let reply = scene.hook(&post_tool(
        &scene.dir("a"),
        "sa",
        "Edit",
        json!({"file_path": main_file}),
    ));
    let said = Scene::said(&reply);
    assert!(
        said.contains("主检出") && said.contains("`f.txt`"),
        "expected main checkout write warning: {reply}"
    );
    assert!(
        scene.agent_status("a")["dir"].is_string(),
        "session stays in a"
    );
    let all_dirs = scene.agent(&scene.repo, &["status", "--json"]);
    let repo_root = scene.git(&scene.repo, &["rev-parse", "--show-toplevel"]);
    assert!(
        !all_dirs["dirs"]
            .as_array()
            .unwrap()
            .iter()
            .any(|d| d["dir"] == repo_root.as_str()),
        "must not create phantom state file for main checkout: {all_dirs}"
    );

    // 2. Writing into another worktree (`b`, not `aigit.main`) gives NO main-checkout warning.
    let b_file = scene.write("b", "g.txt", "ok cross worktree\n");
    let reply_b = scene.hook(&post_tool(
        &scene.dir("a"),
        "sa",
        "Edit",
        json!({"file_path": b_file}),
    ));
    assert!(!Scene::said(&reply_b).contains("主检出"), "{reply_b}");

    // 3. On agy (cannot reply on PostToolUse), warning arrives on next PreInvocation.
    let dir_a = scene.dir("a");
    assert!(
        scene
            .host_hook(
                "agy",
                "SessionStart",
                &json!({"cwd":dir_a,"conversationId":"conv-a","hookEventName":"SessionStart"})
            )
            .status
            .success()
    );
    let post = json!({
        "hookEventName": "PostToolUse",
        "conversationId": "conv-a",
        "cwd": dir_a,
        "workspacePaths": [dir_a],
        "toolCall": {"id": "t1", "name": "edit_file", "args": {"Path": main_file}}
    });
    assert!(
        scene
            .host_hook("agy", "PostToolUse", &post)
            .status
            .success()
    );
    let pre = json!({
        "hookEventName": "PreInvocation",
        "conversationId": "conv-a",
        "cwd": dir_a,
        "workspacePaths": [dir_a],
        "invocationNum": 1
    });
    let out = scene.host_hook("agy", "PreInvocation", &pre);
    assert!(out.status.success(), "{out:?}");
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(
        text.contains("主检出") && text.contains("`f.txt`"),
        "agy must deliver main checkout warning on PreInvocation: {text}"
    );
}

#[test]
fn cross_dir_read_does_not_hijack_target_session_or_looklog() {
    let scene = Scene::new("cross-dir-read", &["a", "b"]);
    scene.session_start("a", "sa");
    scene.session_start("b", "sb");
    scene.read_file("b", "sb", "f.txt");
    tell(
        &scene,
        "b",
        &[
            "--key",
            "keep-note",
            "--path",
            "f.txt",
            "--to",
            "sb",
            "--text",
            "aigit-x：留给 b 的附注",
        ],
    );
    tell(
        &scene,
        "b",
        &[
            "--key",
            "note-g",
            "--path",
            "g.txt",
            "--shared",
            "--text",
            "aigit-x：g.txt 附注",
        ],
    );
    assert!(scene.stop("b", "sb", Some(0), false).is_null());

    let read_b = post_tool(
        &scene.dir("a"),
        "sa",
        "Read",
        json!({"file_path": scene.dir("b").join("g.txt")}),
    );
    assert!(Scene::said(&scene.hook(&read_b)).is_empty());
    let grep_b = post_tool(
        &scene.dir("a"),
        "sa",
        "Grep",
        json!({"pattern": "fn", "path": scene.dir("b").join("src")}),
    );
    assert!(Scene::said(&scene.hook(&grep_b)).is_empty());

    let after = scene.agent_status("b");
    assert_eq!(after["session"], "sb", "{after}");
    assert!(after["idle"].is_u64(), "{after}");
    assert_eq!(after["read"], json!(["f.txt"]), "{after}");
    assert_eq!(undelivered(&scene, "b").len(), 2, "{after}");
}

#[test]
fn cross_dir_write_records_without_hijacking_target_session_or_looklog() {
    let scene = Scene::new("cross-dir-write", &["a", "b"]);
    scene.session_start("a", "sa");
    scene.session_start("b", "sb");
    scene.read_file("b", "sb", "f.txt");
    tell(
        &scene,
        "b",
        &[
            "--key",
            "keep-note",
            "--path",
            "f.txt",
            "--to",
            "sb",
            "--text",
            "aigit-x：留给 b 的附注",
        ],
    );
    tell(
        &scene,
        "b",
        &[
            "--key",
            "note-g",
            "--path",
            "g.txt",
            "--shared",
            "--text",
            "aigit-x：g.txt 附注",
        ],
    );
    assert!(scene.stop("b", "sb", Some(0), false).is_null());

    let path_g = scene.write("b", "g.txt", "visitor edit from a\n");
    let edit_b = post_tool(&scene.dir("a"), "sa", "Edit", json!({"file_path": path_g}));
    let said = Scene::said(&scene.hook(&edit_b));
    assert!(said.contains("g.txt 附注"), "{said}");
    assert!(!said.contains("留给 b 的附注"), "{said}");

    let b_status = scene.status("b");
    assert!(b_status["status"]["version"].is_object(), "{b_status}");
    assert_eq!(
        b_status["status"]["version"]["who"]["agent"], "claude/sa",
        "{b_status}"
    );

    let after = scene.agent_status("b");
    assert_eq!(after["session"], "sb", "{after}");
    assert!(after["idle"].is_u64(), "{after}");
    assert_eq!(after["read"], json!(["f.txt"]), "{after}");
    assert_eq!(undelivered(&scene, "b").len(), 2, "{after}");
}

#[test]
fn nested_worktree_warns_on_main_write_and_sibling_write_does_not_false_warn() {
    let scene = Scene::new("nested-wt-main", &["b"]);
    let nested_rel = ".claude/worktrees/agent-1";
    let nested_dir = scene.repo.join(nested_rel);
    fs::create_dir_all(nested_dir.parent().unwrap()).unwrap();
    assert_eq!(
        scene.aigit(&scene.repo, &["connect", nested_rel])["ok"],
        true
    );

    let main_file = scene.repo.join("f.txt");
    fs::write(&main_file, "nested wrote main\n").unwrap();
    let said1 = Scene::said(&scene.hook(&post_tool(
        &nested_dir,
        "s-nested",
        "Edit",
        json!({"file_path": main_file}),
    )));
    assert!(
        said1.contains("主检出") && said1.contains("`f.txt`"),
        "{said1}"
    );
    let repo_root = scene.git(&scene.repo, &["rev-parse", "--show-toplevel"]);
    let all_dirs = scene.agent(&scene.repo, &["status", "--json"]);
    assert!(
        !all_dirs["dirs"]
            .as_array()
            .unwrap()
            .iter()
            .any(|d| d["dir"] == repo_root.as_str())
    );

    let nested_g = nested_dir.join("g.txt");
    fs::write(&nested_g, "from sibling b\n").unwrap();
    let said2 = Scene::said(&scene.hook(&post_tool(
        &scene.dir("b"),
        "sb",
        "Edit",
        json!({"file_path": nested_g}),
    )));
    assert!(!said2.contains("主检出"), "{said2}");
    assert!(scene.aigit(&nested_dir, &["status"])["status"]["version"].is_object());

    fs::write(&main_file, "outside wrote main\n").unwrap();
    let said3 = Scene::said(&scene.hook(&post_tool(
        &scene.root,
        "s-out",
        "Edit",
        json!({"file_path": main_file}),
    )));
    assert!(
        said3.contains("主检出") && said3.contains("`f.txt`"),
        "{said3}"
    );
}

#[test]
fn agy_main_checkout_warning_cleared_on_stop_without_zombie_note() {
    let scene = Scene::new("agy-deferred-main", &["a"]);
    let dir_a = scene.dir("a");
    let main_file = scene.repo.join("f.txt");
    fs::write(&main_file, "agy wrote main\n").unwrap();

    let post = json!({
        "hookEventName": "PostToolUse",
        "conversationId": "conv-main-warn",
        "rootConversationId": "conv-main-warn",
        "cwd": dir_a,
        "workspacePaths": [dir_a],
        "toolCall": {"id": "t1", "name": "edit_file", "args": {"Path": main_file}}
    });
    assert!(
        scene
            .host_hook("agy", "PostToolUse", &post)
            .status
            .success()
    );

    let stop = json!({
        "hookEventName": "Stop",
        "conversationId": "conv-main-warn",
        "rootConversationId": "conv-main-warn",
        "cwd": dir_a,
        "workspacePaths": [dir_a],
        "terminationReason": "NO_TOOL_CALL",
        "fullyIdle": true,
        "error": "",
        "continuationActive": false
    });
    assert!(scene.host_hook("agy", "Stop", &stop).status.success());
    assert!(undelivered(&scene, "a").is_empty());

    let pre = json!({
        "hookEventName": "PreInvocation",
        "conversationId": "conv-main-warn",
        "rootConversationId": "conv-main-warn",
        "cwd": dir_a,
        "workspacePaths": [dir_a],
        "invocationNum": 1
    });
    let out = scene.host_hook("agy", "PreInvocation", &pre);
    assert!(!String::from_utf8_lossy(&out.stdout).contains("主检出"));
}

#[test]
fn cross_dir_read_and_subdir_edit_skip_main_checkout_and_main_write_caches() {
    let scene = Scene::new("main-cache", &["a"]);
    scene.session_start("a", "sa");

    let read_main = post_tool(
        &scene.dir("a"),
        "sa",
        "Read",
        json!({"file_path": scene.repo.join("f.txt")}),
    );
    let (gits_read, _) = hook_git_trace(&scene, "trace-read", "PostToolUse", &read_main);
    assert!(!gits_read.iter().any(|g| g == "worktree"), "{gits_read:?}");

    let sub_cwd = scene.dir("a").join("src");
    let edit_sibling = post_tool(
        &sub_cwd,
        "sa",
        "Edit",
        json!({"file_path": scene.write("a", "f.txt", "from subdir\n")}),
    );
    let (gits_sub, _) = hook_git_trace(&scene, "trace-sub", "PostToolUse", &edit_sibling);
    assert!(!gits_sub.iter().any(|g| g == "worktree"), "{gits_sub:?}");

    let main_file = scene.repo.join("f.txt");
    fs::write(&main_file, "main edit once\n").unwrap();
    let edit_main = post_tool(
        &scene.dir("a"),
        "sa",
        "Edit",
        json!({"file_path": Path::new(&main_file)}),
    );
    let (gits_main, _) = hook_git_trace(&scene, "trace-main", "PostToolUse", &edit_main);
    let wt_count = gits_main
        .iter()
        .filter(|g| g.as_str() == "worktree")
        .count();
    assert!(wt_count <= 1, "got {wt_count}: {gits_main:?}");
}
