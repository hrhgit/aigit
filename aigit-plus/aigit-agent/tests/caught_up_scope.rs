//! Per-agent `caught-up` isolation, ancestor verification, secondary catch-up
//! `due` preservation, and partial/unconfirmed read exclusion.

use crate::common;

use aigit_agent::contract::Host;
use aigit_host_agy::Agy;
use aigit_host_claude::Claude;
use aigit_host_codex::Codex;
use aigit_host_dsh::Dsh;
use common::{Scene, Sub, post_tool, wait_caught_up};
use serde_json::json;
use std::path::PathBuf;

/// `caught_up` must verify `merge-base --is-ancestor` for `eff_start` even when
/// `eff_start == start`; otherwise a stale `state.repo.recorded` from an earlier
/// main causes `merge-tree` false conflicts and silently drops notes.
#[test]
fn caught_up_verifies_is_ancestor_even_when_eff_start_equals_start() {
    let scene = Scene::new("caught-up-ancestor", &["a", "b"]);
    scene.session_start("b", "sb");
    scene.edit("b", "sb", "f.txt", "b edited f\n");

    scene.edit("a", "sa", "g.txt", "a1\n");
    assert!(scene.stop("a", "sa", Some(0), false).is_null());
    wait_caught_up(&scene, "b", "g.txt", "a1\n");
    assert!(Scene::said(&scene.prompt("b", "sb")).is_empty());
    let origin = Scene::said(&scene.read_file("b", "sb", "g.txt"));
    assert!(
        origin.contains("主干同步了提交") && !origin.contains("重新读"),
        "{origin}"
    );

    scene.edit("a", "sa", "g.txt", "a2\n");
    assert!(scene.stop("a", "sa", Some(0), false).is_null());
    wait_caught_up(&scene, "b", "g.txt", "a2\n");
    let reply = scene.edit("b", "sb", "g.txt", "b stale overwrite\n");
    let said = Scene::said(&reply);
    assert!(
        said.contains("`g.txt`") && said.contains("刚被主干的新内容改过"),
        "caught-up must not be dropped when recorded predates eff_start: {reply}"
    );
}

/// `caught-up` and `seen` are tracked per `(agent, path)`: a subagent reading
/// or stopping does not clear main's `caught-up`, and main reading does not
/// clear the subagent's `caught-up`.
#[test]
fn caught_up_is_isolated_per_agent_between_main_and_subagent() {
    let scene = Scene::new("caught-up-per-agent", &["a", "b"]);
    let s1 = Sub {
        id: "s1",
        parent: None,
    };
    scene.session_start("b", "sb");
    scene.read_file("b", "sb", "f.txt");
    scene.sub_read("b", "sb", s1, "g.txt");
    scene.sub_edit("b", "sb", s1, "src/lib.rs", "pub fn s1() {}\n");

    scene.edit("a", "sa", "f.txt", "main f1\n");
    scene.edit("a", "sa", "g.txt", "main g1\n");
    assert!(scene.stop("a", "sa", Some(0), false).is_null());
    wait_caught_up(&scene, "b", "f.txt", "main f1\n");
    wait_caught_up(&scene, "b", "g.txt", "main g1\n");
    assert!(Scene::said(&scene.prompt("b", "sb")).is_empty());

    // Main reading `g.txt` must not clear S1's `caught-up`; S1 reading `f.txt` must not clear Main's.
    for origin in [
        scene.read_file("b", "sb", "g.txt"),
        scene.sub_read("b", "sb", s1, "f.txt"),
    ] {
        let said = Scene::said(&origin);
        assert!(
            said.contains("主干同步了提交") && !said.contains("重新读"),
            "{said}"
        );
    }

    let s1_reply = scene.sub_edit("b", "sb", s1, "g.txt", "s1 overwrite g\n");
    let s1_said = Scene::said(&s1_reply);
    assert!(
        s1_said.contains("`g.txt`") && s1_said.contains("刚被主干的新内容改过"),
        "main reading g.txt must not clear S1's caught-up: {s1_reply}"
    );

    assert!(scene.sub_stop("b", "sb", s1, false).is_null());
    let main_reply = scene.edit("b", "sb", "f.txt", "main overwrite f\n");
    let main_said = Scene::said(&main_reply);
    assert!(
        main_said.contains("`f.txt`") && main_said.contains("刚被主干的新内容改过"),
        "S1 reading f.txt or stopping must not wipe main's caught-up: {main_reply}"
    );
}

/// On agy (where `PostToolUse` queues `due` for `PreInvocation`), a secondary
/// catch-up before `PreInvocation` preserves queued `due` warnings.
#[test]
fn agy_secondary_catch_up_preserves_queued_due_warning() {
    let scene = Scene::new("caught-up-agy-due", &["a", "b"]);
    let dir_b = scene.dir("b");
    let agy_post = |id: &str, name: &str, args: serde_json::Value| {
        let payload = json!({
            "hookEventName": "PostToolUse",
            "conversationId": "conv-b",
            "rootConversationId": "conv-b",
            "cwd": dir_b,
            "workspacePaths": [dir_b],
            "toolCall": {"id": id, "name": name, "args": args}
        });
        assert!(
            scene
                .host_hook("agy", "PostToolUse", &payload)
                .status
                .success()
        );
    };
    agy_post("r1", "read_file", json!({"Path": dir_b.join("g.txt")}));
    agy_post("r2", "read_file", json!({"Path": dir_b.join("f.txt")}));

    scene.edit("a", "sa", "g.txt", "main g1\n");
    assert!(scene.stop("a", "sa", Some(0), false).is_null());
    wait_caught_up(&scene, "b", "g.txt", "main g1\n");

    scene.write("b", "g.txt", "b edited g\n");
    agy_post("e1", "edit_file", json!({"Path": dir_b.join("g.txt")}));
    scene.write("b", "x.txt", "unrelated\n");
    agy_post("e2", "edit_file", json!({"Path": dir_b.join("x.txt")}));

    scene.edit("a", "sa", "f.txt", "main f2\n");
    assert!(scene.stop("a", "sa", Some(0), false).is_null());
    wait_caught_up(&scene, "b", "f.txt", "main f2\n");
    scene.write("b", "x.txt", "unrelated 2\n");
    agy_post("e3", "edit_file", json!({"Path": dir_b.join("x.txt")}));

    let pre = json!({
        "hookEventName": "PreInvocation",
        "conversationId": "conv-b",
        "rootConversationId": "conv-b",
        "cwd": dir_b,
        "workspacePaths": [dir_b],
        "invocationNum": 1
    });
    let out = scene.host_hook("agy", "PreInvocation", &pre);
    assert!(out.status.success(), "{out:?}");
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stdout.contains("`g.txt`") && stdout.contains("刚被主干的新内容改过"),
        "secondary catch-up must preserve queued `due` on g.txt: {stdout}"
    );
}

fn assert_partial_is_look_only(
    host: &dyn Host,
    hook: &str,
    payload: serde_json::Value,
    expected_path: &str,
    label: &str,
) {
    let tool = host
        .parse(Some(hook), &payload)
        .unwrap()
        .unwrap()
        .tool
        .unwrap();
    assert!(tool.reads.is_empty(), "{label} must not be in reads");
    assert_eq!(tool.looks, vec![PathBuf::from(expected_path)], "{label}");
}

/// Partial-range reads across all 4 hosts are excluded from `Tool::reads`
/// while remaining in `Tool::looks`.
#[test]
fn partial_reads_across_four_hosts_record_looks_not_whole_reads() {
    assert_partial_is_look_only(
        &Claude,
        "PostToolUse",
        json!({
            "hook_event_name": "PostToolUse",
            "tool_name": "Read",
            "tool_input": {"file_path": "f.txt", "offset": 10, "limit": 20},
            "tool_response": {"type": "text"}
        }),
        "f.txt",
        "Claude offset/limit Read",
    );
    assert_partial_is_look_only(
        &Claude,
        "PostToolUse",
        json!({
            "hook_event_name": "PostToolUse",
            "tool_name": "Read",
            "tool_input": {"file_path": "doc.pdf", "pages": "1-3"},
            "tool_response": {"type": "text"}
        }),
        "doc.pdf",
        "Claude pages Read",
    );
    assert_partial_is_look_only(
        &Agy,
        "PostToolUse",
        json!({
            "hookEventName": "PostToolUse",
            "toolCall": {
                "id": "t1",
                "name": "read_file",
                "args": {"Path": "f.txt", "StartLine": 1, "EndLine": 20}
            }
        }),
        "f.txt",
        "agy StartLine/EndLine",
    );
    assert_partial_is_look_only(
        &Agy,
        "PostToolUse",
        json!({
            "hookEventName": "PostToolUse",
            "toolCall": {
                "id": "t2",
                "name": "read_file",
                "args": {"Path": "f.txt", "ByteOffset": 4096}
            }
        }),
        "f.txt",
        "agy ByteOffset",
    );
    assert_partial_is_look_only(
        &Codex,
        "PostToolUse",
        json!({
            "hook_event_name": "PostToolUse",
            "tool_name": "read_file",
            "tool_input": {"file_path": "f.txt", "offset": 1, "limit": 50},
            "tool_response": {"success": true}
        }),
        "f.txt",
        "Codex offset/limit",
    );
    assert_partial_is_look_only(
        &Dsh,
        "after-tool",
        json!({
            "hook": "after-tool",
            "tool_name": "read",
            "tool_input": {"file_path": "f.txt", "offset": 5, "limit": 10},
            "tool_result": {"is_error": false}
        }),
        "f.txt",
        "dsh read offset/limit",
    );
    assert_partial_is_look_only(
        &Dsh,
        "after-tool",
        json!({
            "hook": "after-tool",
            "tool_name": "str_replace_editor",
            "tool_input": {"command": "view", "path": "f.txt", "view_range": [1, 10]},
            "tool_result": {"is_error": false}
        }),
        "f.txt",
        "dsh view_range",
    );
}

/// End-to-end: partial Read and Codex plain-string error read (`tool.ok == None`)
/// do not silently clear `caught-up`.
#[test]
fn partial_read_and_codex_plain_error_read_do_not_clear_caught_up() {
    let scene = Scene::new("caught-up-partial-e2e", &["a", "b", "c"]);
    // Each reader must keep its own session and its original view of g.txt.
    let readers = [("claude", "b", "Read"), ("codex", "c", "read_file")];
    for (host, dir, tool) in readers {
        let cwd = scene.dir(dir);
        scene.host_reply(host, &common::base(&cwd, "sb", "SessionStart"));
        let read = post_tool(&cwd, "sb", tool, json!({"file_path": cwd.join("g.txt")}));
        scene.host_reply(host, &read);
    }
    scene.edit("a", "sa", "g.txt", "line1\nline2-changed\n");
    assert!(scene.stop("a", "sa", Some(0), false).is_null());
    for (_, dir, _) in readers {
        wait_caught_up(&scene, dir, "g.txt", "line1\nline2-changed\n");
    }

    let partial = post_tool(
        &scene.dir("b"),
        "sb",
        "Read",
        json!({"file_path": scene.dir("b").join("g.txt"), "offset": 1, "limit": 1}),
    );
    assert!(Scene::said(&scene.hook(&partial)).is_empty());

    let mut codex_err = post_tool(
        &scene.dir("c"),
        "sb",
        "read_file",
        json!({"file_path": scene.dir("c").join("g.txt")}),
    );
    codex_err["tool_response"] = json!("Error: permission denied");
    assert!(Scene::said(&scene.host_reply("codex", &codex_err)).is_empty());

    for (host, dir, _) in readers {
        let path = scene.write(dir, "g.txt", "overwrite without full read\n");
        let edit = post_tool(&scene.dir(dir), "sb", "Edit", json!({"file_path": path}));
        let reply = scene.host_reply(host, &edit);
        let said = Scene::said(&reply);
        assert!(
            said.contains("`g.txt`") && said.contains("刚被主干的新内容改过"),
            "{host}: an incomplete read must not clear caught-up: {reply}"
        );
    }
}
