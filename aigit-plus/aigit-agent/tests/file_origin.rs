//! Sources follow the work, and only appear on a relevant tool call.
use crate::common;

use common::{Scene, wait_caught_up};
use serde_json::json;
use std::fs;

const AUTHOR: &str = "12345678-1234-1234-1234-123456789abc";
const RULE: &str = "#[test]\nfn reading_delivers_the_whole_group() {}\n";

fn named_session(scene: &Scene) {
    let store = scene.home.join(".claude/projects/sample");
    fs::create_dir_all(&store).unwrap();
    let first = json!({"type":"user", "cwd":scene.dir("a"), "message":"hidden-prompt"});
    let name = json!({"type":"custom-title", "customTitle":"调整附注的触发条件"});
    fs::write(
        store.join(format!("{AUTHOR}.jsonl")),
        format!("{first}\n{name}\n"),
    )
    .unwrap();
    scene.session_start("a", AUTHOR);
}

#[test]
fn new_file_on_first_read_has_session_name_and_commit() {
    let scene = Scene::new("origin-title", &["a", "b"]);
    scene.session_start("b", "reader");
    named_session(&scene);
    scene.edit("a", AUTHOR, "src/protocol_tests.rs", RULE);
    scene.stop("a", AUTHOR, Some(0), false);
    wait_caught_up(&scene, "b", "src/protocol_tests.rs", RULE);
    assert!(Scene::said(&scene.read("b", "reader")).is_empty());
    let note = Scene::said(&scene.read_file("b", "reader", "src/protocol_tests.rs"));
    let head = scene.git(&scene.dir("b"), &["rev-parse", "HEAD"]);
    assert!(note.contains(&head[..8]) && note.contains("新增"), "{note}");
    assert!(note.contains("调整附注的触发条件"), "{note}");
    assert!(!note.contains("hidden-prompt"), "{note}");
    assert!(note.contains("reading_delivers_the_whole_group"), "{note}");
    assert!(Scene::said(&scene.read_file("b", "reader", "src/protocol_tests.rs")).is_empty());
}

#[test]
fn other_session_in_same_directory_before_landing() {
    let scene = Scene::new("origin-local", &["a"]);
    named_session(&scene);
    scene.edit("a", AUTHOR, "src/protocol_tests.rs", RULE);
    scene.session_start("a", "reader");
    let note = Scene::said(&scene.bash("a", "reader", "git status --short"));
    assert!(
        note.contains("本目录其他会话") && note.contains("新增"),
        "{note}"
    );
    assert!(note.contains("reading_delivers_the_whole_group"), "{note}");
    assert!(note.contains("调整附注的触发条件"), "{note}");
    assert!(Scene::said(&scene.read_file("a", "reader", "src/protocol_tests.rs")).is_empty());
}

#[test]
fn shell_names_an_unseen_modified_file() {
    let scene = Scene::new("origin-shell", &["a", "b"]);
    scene.session_start("b", "reader");
    scene.write("a", "g.txt", "new rule\n");
    scene.aigit(&scene.dir("a"), &["land", "-m", "show notes when reading"]);
    wait_caught_up(&scene, "b", "g.txt", "new rule\n");
    assert!(Scene::said(&scene.bash("b", "reader", "ls src")).is_empty());
    let note = Scene::said(&scene.bash("b", "reader", "sed -n '1,80p' g.txt"));
    assert!(
        note.contains("show notes when reading") && note.contains("修改"),
        "{note}"
    );
    assert!(Scene::said(&scene.bash("b", "reader", "git status")).is_empty());
}

#[test]
fn codex_before_patch_reports_the_source_without_denying() {
    let scene = Scene::new("origin-before", &["a", "b"]);
    let cwd = scene.dir("b");
    scene.host_reply("codex", &common::base(&cwd, "reader", "SessionStart"));
    scene.write("a", "guide.md", "# 按文件交接\n");
    scene.aigit(&scene.dir("a"), &["land", "-m", "add guide"]);
    wait_caught_up(&scene, "b", "guide.md", "# 按文件交接\n");
    let mut patch = common::base(&cwd, "reader", "PreToolUse");
    patch["tool_name"] = json!("apply_patch");
    patch["tool_use_id"] = json!("patch");
    patch["tool_input"] = json!({"input":"*** Begin Patch\n*** Update File: guide.md\n@@\n-# 按文件交接\n+# Guide\n*** End Patch"});
    let result = scene.host_reply("codex", &patch);
    let note = Scene::said(&result);
    assert!(
        note.contains("add guide") && note.contains("按文件交接"),
        "{result}"
    );
    assert!(result["hookSpecificOutput"]["permissionDecision"].is_null());
    patch["hook_event_name"] = json!("PostToolUse");
    patch["tool_response"] = json!({"success":true});
    assert!(Scene::said(&scene.host_reply("codex", &patch)).is_empty());
}

#[test]
fn different_commits_do_not_share_a_title_and_the_latest_update_wins() {
    let scene = Scene::new("origin-batch", &["a", "b"]);
    scene.session_start("b", "reader");
    for (file, content, title) in [
        ("src/one.rs", "// first\n", "initial version"),
        ("src/two.rs", "// second\n", "second source"),
        ("src/one.rs", "// latest\n", "updated first source"),
    ] {
        scene.write("a", file, content);
        scene.aigit(&scene.dir("a"), &["land", "-m", title]);
        wait_caught_up(&scene, "b", file, content);
    }
    let second = Scene::said(&scene.read_file("b", "reader", "src/two.rs"));
    assert!(
        second.contains("second source") && !second.contains("first source"),
        "{second}"
    );
    let first = Scene::said(&scene.read_file("b", "reader", "src/one.rs"));
    assert!(
        first.contains("updated first source") && !first.contains("initial version"),
        "{first}"
    );
}

#[test]
fn single_file_writes_preview_once_per_reader_without_a_hold() {
    let scene = Scene::new("origin-edit", &["a", "b"]);
    scene.session_start("b", "reader");
    for tool in ["Edit", "Write"] {
        let file = format!("{tool}.md");
        scene.write("a", &file, "# Shared rule\n");
        scene.aigit(&scene.dir("a"), &["land", "-m", "add shared rule"]);
        wait_caught_up(&scene, "b", &file, "# Shared rule\n");
        let mut pre = common::base(&scene.dir("b"), "reader", "PreToolUse");
        pre["tool_name"] = json!(tool);
        pre["tool_input"] = json!({"file_path":scene.dir("b").join(&file)});
        let reply = scene.hook(&pre);
        let text = Scene::said(&reply);
        assert!(
            text.contains("add shared rule") && text.contains("Shared rule"),
            "{reply}"
        );
        assert!(reply["hookSpecificOutput"]["permissionDecision"].is_null());
        assert!(!common::kernel_holds(&scene, "b"));
        assert!(Scene::said(&scene.hook(&pre)).is_empty());
        let child = common::Sub {
            id: "child",
            parent: None,
        };
        let note = Scene::said(&scene.sub_read("b", "reader", child, &file));
        assert!(note.contains("add shared rule"), "{note}");
        assert!(Scene::said(&scene.sub_read("b", "reader", child, &file)).is_empty());
        pre["hook_event_name"] = json!("PostToolUse");
        pre["tool_response"] = json!({"success":true});
        assert!(Scene::said(&scene.hook(&pre)).is_empty());
    }
}

#[test]
fn read_without_a_reply_channel_delivers_once_before_the_model() {
    let scene = Scene::new("origin-agy", &["a", "b"]);
    let dir = scene.dir("b");
    let mut event = json!({"cwd":dir,"workspacePaths":[dir],"conversationId":"reader",
        "rootConversationId":"reader", "hookEventName":"SessionStart"});
    assert!(
        scene
            .host_hook("agy", "SessionStart", &event)
            .status
            .success()
    );
    scene.write("a", "guide.md", "# Reading guide\n");
    scene.aigit(&scene.dir("a"), &["land", "-m", "add handbook"]);
    wait_caught_up(&scene, "b", "guide.md", "# Reading guide\n");
    let mut post = event.clone();
    post["hookEventName"] = json!("PostToolUse");
    post["toolCall"] = json!({"id":"r1","name":"read_file","args":{"Path":dir.join("guide.md")}});
    let out = scene.host_hook("agy", "PostToolUse", &post);
    assert!(out.status.success(), "{out:?}");
    assert!(!String::from_utf8_lossy(&out.stdout).contains("add handbook"));
    assert!(common::undelivered(&scene, "b").is_empty());
    event["hookEventName"] = json!("PreInvocation");
    event["invocationNum"] = json!(1);
    let out = scene.host_hook("agy", "PreInvocation", &event);
    let message = String::from_utf8_lossy(&out.stdout);
    assert!(
        message.contains("add handbook") && message.contains("Reading guide"),
        "{out:?}"
    );
    let again = scene.host_hook("agy", "PreInvocation", &event);
    assert!(!String::from_utf8_lossy(&again.stdout).contains("add handbook"));
}
