//! Which work directory a hook call is about (docs/plus/agent/README.md,
//! "接进宿主"): the one holding the files the call names, else the session's.

mod common;

use common::{Scene, post_tool};
use serde_json::json;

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
    assert_eq!(
        scene.state("a")["session"]["last_files"][""],
        json!(["f.txt"])
    );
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
