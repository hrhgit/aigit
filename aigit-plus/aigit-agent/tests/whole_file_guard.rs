//! Pre-tool guard for whole-file overwrites before reading main's caught-up
//! version (agentfix16 #4), verified across all four hosts: Claude Code, Codex,
//! agy, and dsh.

mod common;

use common::wake::agy_hook;
use common::{Scene, base, kernel_holds, wait_caught_up};
use serde_json::{Value, json};

fn hook_json(scene: &Scene, host: &str, hook: &str, payload: &Value) -> Value {
    let out = scene.host_hook(host, hook, payload);
    assert!(out.status.success(), "{host}/{hook}: {out:?}");
    let text = String::from_utf8_lossy(&out.stdout);
    if text.trim().is_empty() {
        Value::Null
    } else {
        serde_json::from_str(text.trim()).unwrap_or_else(|e| panic!("invalid JSON ({e}): {text}"))
    }
}

fn assert_block_reason(reason: &str, file: &str, line_hint: &str) {
    assert!(reason.contains(file), "missing file {file}: {reason}");
    assert!(
        reason.contains(line_hint),
        "missing line number {line_hint}: {reason}"
    );
    assert!(
        reason.contains("上次读"),
        "missing prior-read explanation: {reason}"
    );
    assert!(
        reason.contains("读"),
        "missing instruction to read first: {reason}"
    );
    for forbidden in ["改动", "版本", "队列"] {
        assert!(
            !reason.contains(forbidden),
            "forbidden word {forbidden}: {reason}"
        );
    }
}

#[test]
fn claude_write_blocks_unread_caught_up_then_allows_after_read_and_new_file() {
    let scene = Scene::new("wf-guard-claude", &["a", "b"]);
    let a = scene.dir("a");
    scene.session_start("a", "sa");
    scene.read_file("a", "sa", "f.txt");

    // Main edits line 2 of f.txt and catches up into `a`.
    scene.edit("b", "sb", "f.txt", "one\nfrom b claude\nthree\n");
    assert!(scene.stop("b", "sb", Some(0), false).is_null());
    wait_caught_up(&scene, "a", "f.txt", "one\nfrom b claude\nthree\n");

    let mut pre_write = base(&a, "sa", "PreToolUse");
    pre_write["tool_name"] = json!("Write");
    pre_write["tool_use_id"] = json!("w1");
    pre_write["tool_input"] = json!({
        "file_path": a.join("f.txt"),
        "content": "stale overwrite\n",
    });

    // Unread caught-up whole-file overwrite -> denied with line numbers, no hold.
    let denied = hook_json(&scene, "claude", "PreToolUse", &pre_write);
    assert_eq!(
        denied["hookSpecificOutput"]["hookEventName"], "PreToolUse",
        "{denied}"
    );
    assert_eq!(
        denied["hookSpecificOutput"]["permissionDecision"], "deny",
        "{denied}"
    );
    let reason = denied["hookSpecificOutput"]["permissionDecisionReason"]
        .as_str()
        .expect("permissionDecisionReason string");
    assert_block_reason(reason, "f.txt", "第 2 行");
    assert!(!kernel_holds(&scene, "a"));

    // Retrying without reading is still denied.
    let denied2 = hook_json(&scene, "claude", "PreToolUse", &pre_write);
    assert_eq!(
        denied2["hookSpecificOutput"]["permissionDecision"], "deny",
        "{denied2}"
    );

    // Creating a new file is allowed.
    let mut pre_new = base(&a, "sa", "PreToolUse");
    pre_new["tool_name"] = json!("Write");
    pre_new["tool_use_id"] = json!("w-new");
    pre_new["tool_input"] = json!({
        "file_path": a.join("brand_new.txt"),
        "content": "new file\n",
    });
    assert_eq!(
        hook_json(&scene, "claude", "PreToolUse", &pre_new),
        Value::Null
    );

    // After reading f.txt whole, Write is allowed.
    scene.read_file("a", "sa", "f.txt");
    assert_eq!(
        hook_json(&scene, "claude", "PreToolUse", &pre_write),
        Value::Null
    );
}

#[test]
fn codex_apply_patch_add_and_write_block_unread_caught_up_and_allow_after_read() {
    let scene = Scene::new("wf-guard-codex", &["a", "b"]);
    let a = scene.dir("a");
    let sess = "codex-s1";

    hook_json(
        &scene,
        "codex",
        "SessionStart",
        &json!({"hook_event_name": "SessionStart", "session_id": sess, "cwd": a}),
    );
    hook_json(
        &scene,
        "codex",
        "PostToolUse",
        &json!({
            "hook_event_name": "PostToolUse",
            "session_id": sess,
            "cwd": a,
            "tool_name": "read_file",
            "tool_use_id": "r1",
            "tool_input": {"file_path": a.join("f.txt")},
            "tool_response": {"success": true},
        }),
    );

    scene.edit("b", "sb", "f.txt", "one\nfrom b codex\nthree\n");
    assert!(scene.stop("b", "sb", Some(0), false).is_null());
    wait_caught_up(&scene, "a", "f.txt", "one\nfrom b codex\nthree\n");

    // 1. Codex `apply_patch` `*** Add File:` overwriting existing unread f.txt -> denied & no hold.
    let add_existing = json!({
        "hook_event_name": "PreToolUse",
        "session_id": sess,
        "cwd": a,
        "tool_name": "apply_patch",
        "tool_use_id": "p1",
        "tool_input": {
            "patch": "*** Begin Patch\n*** Add File: f.txt\n+stale\n*** End Patch\n"
        },
    });
    let denied_patch = hook_json(&scene, "codex", "PreToolUse", &add_existing);
    assert_eq!(
        denied_patch["hookSpecificOutput"]["permissionDecision"], "deny",
        "{denied_patch}"
    );
    assert_block_reason(
        denied_patch["hookSpecificOutput"]["permissionDecisionReason"]
            .as_str()
            .unwrap_or(""),
        "f.txt",
        "第 2 行",
    );
    assert!(
        !kernel_holds(&scene, "a"),
        "denied apply_patch must not leave a foreground hold"
    );

    // 2. Codex Claude-compat `Write` on f.txt -> denied too.
    let write_existing = json!({
        "hook_event_name": "PreToolUse",
        "session_id": sess,
        "cwd": a,
        "tool_name": "Write",
        "tool_use_id": "w1",
        "tool_input": {"file_path": a.join("f.txt"), "content": "stale\n"},
    });
    let denied_write = hook_json(&scene, "codex", "PreToolUse", &write_existing);
    assert_eq!(
        denied_write["hookSpecificOutput"]["permissionDecision"], "deny",
        "{denied_write}"
    );
    assert_block_reason(
        denied_write["hookSpecificOutput"]["permissionDecisionReason"]
            .as_str()
            .unwrap_or(""),
        "f.txt",
        "第 2 行",
    );

    // 3. `apply_patch` `*** Add File:` on a brand-new file -> allowed.
    let add_new = json!({
        "hook_event_name": "PreToolUse",
        "session_id": sess,
        "cwd": a,
        "tool_name": "apply_patch",
        "tool_use_id": "p-new",
        "tool_input": {
            "patch": "*** Begin Patch\n*** Add File: new_codex.txt\n+fresh\n*** End Patch\n"
        },
    });
    assert_eq!(
        hook_json(&scene, "codex", "PreToolUse", &add_new),
        Value::Null
    );
    // Finish p-new so foreground hold releases cleanly.
    hook_json(
        &scene,
        "codex",
        "PostToolUse",
        &json!({
            "hook_event_name": "PostToolUse",
            "session_id": sess,
            "cwd": a,
            "tool_name": "apply_patch",
            "tool_use_id": "p-new",
            "tool_input": add_new["tool_input"],
            "tool_response": {"success": true},
        }),
    );

    // 4. `apply_patch` `*** Update File:` on f.txt -> NOT a whole-file overwrite -> allowed.
    let update_existing = json!({
        "hook_event_name": "PreToolUse",
        "session_id": sess,
        "cwd": a,
        "tool_name": "apply_patch",
        "tool_use_id": "p-upd",
        "tool_input": {
            "patch": "*** Begin Patch\n*** Update File: f.txt\n@@\n one\n-from b codex\n+updated\n*** End Patch\n"
        },
    });
    assert_eq!(
        hook_json(&scene, "codex", "PreToolUse", &update_existing),
        Value::Null
    );
    hook_json(
        &scene,
        "codex",
        "PostToolUse",
        &json!({
            "hook_event_name": "PostToolUse",
            "session_id": sess,
            "cwd": a,
            "tool_name": "apply_patch",
            "tool_use_id": "p-upd",
            "tool_input": update_existing["tool_input"],
            "tool_response": {"success": false},
        }),
    );

    // 5. After reading f.txt, both `apply_patch` Add File and `Write` are allowed.
    hook_json(
        &scene,
        "codex",
        "PostToolUse",
        &json!({
            "hook_event_name": "PostToolUse",
            "session_id": sess,
            "cwd": a,
            "tool_name": "read_file",
            "tool_use_id": "r2",
            "tool_input": {"file_path": a.join("f.txt")},
            "tool_response": {"success": true},
        }),
    );
    assert_eq!(
        hook_json(&scene, "codex", "PreToolUse", &add_existing),
        Value::Null
    );
    assert_eq!(
        hook_json(&scene, "codex", "PreToolUse", &write_existing),
        Value::Null
    );
}

#[test]
fn agy_write_file_and_write_to_file_block_unread_caught_up_and_allow_after_read() {
    let scene = Scene::new("wf-guard-agy", &["a", "b"]);
    let a = scene.dir("a");
    let conv = "conv-agy-wf";

    agy_hook(
        &scene,
        "SessionStart",
        &json!({"hookEventName": "SessionStart", "conversationId": conv, "rootConversationId": conv, "cwd": a}),
    );
    agy_hook(
        &scene,
        "PostToolUse",
        &json!({
            "hookEventName": "PostToolUse",
            "conversationId": conv,
            "rootConversationId": conv,
            "cwd": a,
            "toolCall": {"id": "r1", "name": "read_file", "args": {"Path": a.join("f.txt")}},
            "result": "Showing lines 1-3 of 3\n1: one\n2: two\n3: three\n",
            "error": "",
        }),
    );

    scene.edit("b", "sb", "f.txt", "one\nfrom b agy\nthree\n");
    assert!(scene.stop("b", "sb", Some(0), false).is_null());
    wait_caught_up(&scene, "a", "f.txt", "one\nfrom b agy\nthree\n");

    // PreInvocation updates repo.head via head_fast() without calling snapshot_now;
    // the PreToolUse guard must still compute caught-up and block unread overwrite.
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

    let pre_write_to_file = json!({
        "hookEventName": "PreToolUse",
        "conversationId": conv,
        "rootConversationId": conv,
        "cwd": a,
        "toolCall": {
            "id": "wt1",
            "name": "write_to_file",
            "args": {"TargetFile": a.join("f.txt"), "Overwrite": true, "CodeContent": "stale\n"},
        },
    });
    let denied1 = agy_hook(&scene, "PreToolUse", &pre_write_to_file);
    assert_eq!(denied1["decision"], "deny", "{denied1}");
    assert_block_reason(denied1["reason"].as_str().unwrap_or(""), "f.txt", "第 2 行");

    let pre_write_file = json!({
        "hookEventName": "PreToolUse",
        "conversationId": conv,
        "rootConversationId": conv,
        "cwd": a,
        "toolCall": {
            "id": "wf1",
            "name": "write_file",
            "args": {"Path": a.join("f.txt"), "Overwrite": true, "Content": "stale\n"},
        },
    });
    let denied2 = agy_hook(&scene, "PreToolUse", &pre_write_file);
    assert_eq!(denied2["decision"], "deny", "{denied2}");
    assert_block_reason(denied2["reason"].as_str().unwrap_or(""), "f.txt", "第 2 行");

    // `write_file` with `Append: true` is NOT a whole-file overwrite -> allowed.
    let pre_append = json!({
        "hookEventName": "PreToolUse",
        "conversationId": conv,
        "rootConversationId": conv,
        "cwd": a,
        "toolCall": {
            "id": "wa1",
            "name": "write_file",
            "args": {"Path": a.join("f.txt"), "Append": true, "Content": "four\n"},
        },
    });
    assert_eq!(
        agy_hook(&scene, "PreToolUse", &pre_append)["decision"],
        "allow"
    );

    // Creating a new file is allowed.
    let pre_new = json!({
        "hookEventName": "PreToolUse",
        "conversationId": conv,
        "rootConversationId": conv,
        "cwd": a,
        "toolCall": {
            "id": "wn1",
            "name": "write_to_file",
            "args": {"TargetFile": a.join("new_agy.txt"), "CodeContent": "fresh\n"},
        },
    });
    assert_eq!(
        agy_hook(&scene, "PreToolUse", &pre_new)["decision"],
        "allow"
    );

    // Reading f.txt whole clears caught-up -> subsequent write_to_file & write_file allowed.
    agy_hook(
        &scene,
        "PostToolUse",
        &json!({
            "hookEventName": "PostToolUse",
            "conversationId": conv,
            "rootConversationId": conv,
            "cwd": a,
            "toolCall": {"id": "r2", "name": "read_file", "args": {"Path": a.join("f.txt")}},
            "result": "Showing lines 1-3 of 3\n1: one\n2: from b agy\n3: three\n",
            "error": "",
        }),
    );
    assert_eq!(
        agy_hook(&scene, "PreToolUse", &pre_write_to_file)["decision"],
        "allow"
    );
    assert_eq!(
        agy_hook(&scene, "PreToolUse", &pre_write_file)["decision"],
        "allow"
    );
}

#[test]
fn dsh_write_and_apply_patch_add_block_unread_caught_up_and_allow_after_read() {
    let scene = Scene::new("wf-guard-dsh", &["a", "b"]);
    let a = scene.dir("a");
    let sess = "dsh-s1";

    hook_json(
        &scene,
        "dsh",
        "session-start",
        &json!({"hook": "session-start", "session_id": sess, "cwd": a}),
    );
    hook_json(
        &scene,
        "dsh",
        "after-tool",
        &json!({
            "hook": "after-tool",
            "session_id": sess,
            "cwd": a,
            "tool_name": "read",
            "call_id": "r1",
            "tool_input": {"file_path": a.join("f.txt")},
            "tool_result": {"is_error": false},
        }),
    );

    scene.edit("b", "sb", "f.txt", "one\nfrom b dsh\nthree\n");
    assert!(scene.stop("b", "sb", Some(0), false).is_null());
    wait_caught_up(&scene, "a", "f.txt", "one\nfrom b dsh\nthree\n");

    let pre_write = json!({
        "hook": "before-tool",
        "session_id": sess,
        "cwd": a,
        "tool_name": "write",
        "call_id": "w1",
        "tool_input": {"file_path": a.join("f.txt"), "content": "stale\n"},
    });
    let denied = hook_json(&scene, "dsh", "before-tool", &pre_write);
    assert_eq!(denied["action"], "deny", "{denied}");
    assert_block_reason(denied["reason"].as_str().unwrap_or(""), "f.txt", "第 2 行");

    let pre_patch_add = json!({
        "hook": "before-tool",
        "session_id": sess,
        "cwd": a,
        "tool_name": "apply_patch",
        "call_id": "p1",
        "tool_input": {
            "patch": "*** Begin Patch\n*** Add File: f.txt\n+stale\n*** End Patch\n"
        },
    });
    let denied_patch = hook_json(&scene, "dsh", "before-tool", &pre_patch_add);
    assert_eq!(denied_patch["action"], "deny", "{denied_patch}");
    assert_block_reason(
        denied_patch["reason"].as_str().unwrap_or(""),
        "f.txt",
        "第 2 行",
    );
    assert!(!kernel_holds(&scene, "a"));

    // Writing a new file is allowed.
    let pre_new = json!({
        "hook": "before-tool",
        "session_id": sess,
        "cwd": a,
        "tool_name": "write",
        "call_id": "w-new",
        "tool_input": {"file_path": a.join("new_dsh.txt"), "content": "fresh\n"},
    });
    assert_eq!(
        hook_json(&scene, "dsh", "before-tool", &pre_new),
        Value::Null
    );

    // After reading f.txt, write is allowed.
    hook_json(
        &scene,
        "dsh",
        "after-tool",
        &json!({
            "hook": "after-tool",
            "session_id": sess,
            "cwd": a,
            "tool_name": "read",
            "call_id": "r2",
            "tool_input": {"file_path": a.join("f.txt")},
            "tool_result": {"is_error": false},
        }),
    );
    assert_eq!(
        hook_json(&scene, "dsh", "before-tool", &pre_write),
        Value::Null
    );
}
