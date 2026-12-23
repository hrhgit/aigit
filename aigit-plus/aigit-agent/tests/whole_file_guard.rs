//! Pre-tool guard for whole-file overwrites before reading main's caught-up
//! version (agentfix16 #4), verified across all four hosts: Claude Code, Codex,
//! agy, and dsh.

use crate::common;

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

fn assert_pre_tool_denied(reply: &Value, file: &str, line_hint: &str) {
    assert_eq!(
        reply["hookSpecificOutput"]["hookEventName"], "PreToolUse",
        "{reply}"
    );
    assert_eq!(
        reply["hookSpecificOutput"]["permissionDecision"], "deny",
        "{reply}"
    );
    let reason = reply["hookSpecificOutput"]["permissionDecisionReason"]
        .as_str()
        .unwrap_or("");
    assert_block_reason(reason, file, line_hint);
}

#[test]
fn claude_write_blocks_unread_caught_up_then_allows_after_read_and_new_file() {
    let scene = Scene::new("wf-guard-claude", &["a", "b"]);
    let a = scene.dir("a");
    scene.session_start("a", "sa");
    scene.read_file("a", "sa", "f.txt");

    scene.edit("b", "sb", "f.txt", "one\nfrom b claude\nthree\n");
    assert!(scene.stop("b", "sb", Some(0), false).is_null());
    wait_caught_up(&scene, "a", "f.txt", "one\nfrom b claude\nthree\n");

    let mut pre_write = base(&a, "sa", "PreToolUse");
    pre_write["tool_name"] = json!("Write");
    pre_write["tool_use_id"] = json!("w1");
    pre_write["tool_input"] = json!({"file_path": a.join("f.txt"), "content": "stale\n"});

    let denied = hook_json(&scene, "claude", "PreToolUse", &pre_write);
    assert_pre_tool_denied(&denied, "f.txt", "第 2 行");
    assert!(!kernel_holds(&scene, "a"));

    // Retrying without reading is still denied.
    assert_pre_tool_denied(
        &hook_json(&scene, "claude", "PreToolUse", &pre_write),
        "f.txt",
        "第 2 行",
    );

    // Creating a new file is allowed.
    let mut pre_new = base(&a, "sa", "PreToolUse");
    pre_new["tool_name"] = json!("Write");
    pre_new["tool_use_id"] = json!("w-new");
    pre_new["tool_input"] = json!({"file_path": a.join("brand_new.txt"), "content": "new\n"});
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
fn reading_one_file_settles_a_group_note_but_keeps_the_other_file_protected() {
    let scene = Scene::new("group-note-guard", &["a", "b"]);
    scene.session_start("a", "sa");
    for file in ["f.txt", "g.txt"] {
        scene.read_file("a", "sa", file);
        scene.edit("b", "sb", file, "new contents\n");
    }
    assert!(scene.stop("b", "sb", Some(0), false).is_null());
    for file in ["f.txt", "g.txt"] {
        wait_caught_up(&scene, "a", file, "new contents\n");
    }
    common::tell(
        &scene,
        "a",
        &[
            "--key",
            "group",
            "--path",
            "f.txt",
            "--path",
            "g.txt",
            "--to",
            "s1",
            "--text",
            "both changed",
        ],
    );
    let text = Scene::said(&scene.read_file("a", "sa", "f.txt"));
    for part in ["both changed", "f.txt", "g.txt"] {
        assert!(text.contains(part), "{text}");
    }
    assert!(
        !common::undelivered(&scene, "a")
            .iter()
            .any(|note| note["key"] == "group")
    );

    // Receiving the group message did not show us the new contents of g.txt.
    let mut pre = base(&scene.dir("a"), "sa", "PreToolUse");
    pre["tool_name"] = json!("Write");
    pre["tool_use_id"] = json!("write-g");
    pre["tool_input"] = json!({"file_path": scene.dir("a").join("g.txt"), "content": "old g\n"});
    assert_pre_tool_denied(&scene.hook(&pre), "g.txt", "第 1 行");
    assert!(!Scene::said(&scene.read_file("a", "sa", "g.txt")).contains("both changed"));
    assert!(scene.hook(&pre).is_null());
}

fn codex_pre(scene: &Scene, s: &str, id: &str, name: &str, input: Value) -> Value {
    hook_json(
        scene,
        "codex",
        "PreToolUse",
        &json!({
            "hook_event_name": "PreToolUse",
            "session_id": s,
            "cwd": scene.dir("a"),
            "tool_name": name,
            "tool_use_id": id,
            "tool_input": input,
        }),
    )
}

fn codex_post(scene: &Scene, s: &str, id: &str, name: &str, input: Value, ok: bool) {
    hook_json(
        scene,
        "codex",
        "PostToolUse",
        &json!({
            "hook_event_name": "PostToolUse",
            "session_id": s,
            "cwd": scene.dir("a"),
            "tool_name": name,
            "tool_use_id": id,
            "tool_input": input,
            "tool_response": {"success": ok},
        }),
    );
}

#[test]
fn codex_apply_patch_add_and_write_block_unread_caught_up_and_allow_after_read() {
    let scene = Scene::new("wf-guard-codex", &["a", "b"]);
    let a = scene.dir("a");
    let s = "codex-s1";

    hook_json(
        &scene,
        "codex",
        "SessionStart",
        &json!({"hook_event_name": "SessionStart", "session_id": s, "cwd": a}),
    );
    codex_post(
        &scene,
        s,
        "r1",
        "read_file",
        json!({"file_path": a.join("f.txt")}),
        true,
    );
    scene.edit("b", "sb", "f.txt", "one\nfrom b codex\nthree\n");
    assert!(scene.stop("b", "sb", Some(0), false).is_null());
    wait_caught_up(&scene, "a", "f.txt", "one\nfrom b codex\nthree\n");

    let add_old = json!({"patch": "*** Begin Patch\n*** Add File: f.txt\n+stale\n*** End Patch\n"});
    let denied_patch = codex_pre(&scene, s, "p1", "apply_patch", add_old.clone());
    assert_pre_tool_denied(&denied_patch, "f.txt", "第 2 行");
    assert!(
        !kernel_holds(&scene, "a"),
        "denied apply_patch must not hold"
    );

    let write_old = json!({"file_path": a.join("f.txt"), "content": "stale\n"});
    let denied_write = codex_pre(&scene, s, "w1", "Write", write_old.clone());
    assert_pre_tool_denied(&denied_write, "f.txt", "第 2 行");

    let add_new =
        json!({"patch": "*** Begin Patch\n*** Add File: new_codex.txt\n+fresh\n*** End Patch\n"});
    assert_eq!(
        codex_pre(&scene, s, "p-new", "apply_patch", add_new.clone()),
        Value::Null
    );
    codex_post(&scene, s, "p-new", "apply_patch", add_new, true);

    let upd = json!({"patch": "*** Begin Patch\n*** Update File: f.txt\n@@\n one\n-from b codex\n+updated\n*** End Patch\n"});
    assert_eq!(
        codex_pre(&scene, s, "p-upd", "apply_patch", upd.clone()),
        Value::Null
    );
    codex_post(&scene, s, "p-upd", "apply_patch", upd, false);

    codex_post(
        &scene,
        s,
        "r2",
        "read_file",
        json!({"file_path": a.join("f.txt")}),
        true,
    );
    assert_eq!(
        codex_pre(&scene, s, "p2", "apply_patch", add_old),
        Value::Null
    );
    assert_eq!(codex_pre(&scene, s, "w2", "Write", write_old), Value::Null);
}

fn agy_pre(scene: &Scene, c: &str, id: &str, name: &str, args: Value) -> Value {
    agy_hook(
        scene,
        "PreToolUse",
        &json!({
            "hookEventName": "PreToolUse",
            "conversationId": c,
            "rootConversationId": c,
            "cwd": scene.dir("a"),
            "toolCall": {"id": id, "name": name, "args": args},
        }),
    )
}

fn agy_read(scene: &Scene, c: &str, id: &str, result: &str) {
    agy_hook(
        scene,
        "PostToolUse",
        &json!({
            "hookEventName": "PostToolUse",
            "conversationId": c,
            "rootConversationId": c,
            "cwd": scene.dir("a"),
            "toolCall": {"id": id, "name": "read_file", "args": {"Path": scene.dir("a").join("f.txt")}},
            "result": result,
            "error": "",
        }),
    );
}

#[test]
fn agy_write_file_and_write_to_file_block_unread_caught_up_and_allow_after_read() {
    let scene = Scene::new("wf-guard-agy", &["a", "b"]);
    let a = scene.dir("a");
    let c = "conv-agy-wf";

    agy_hook(
        &scene,
        "SessionStart",
        &json!({"hookEventName": "SessionStart", "conversationId": c, "rootConversationId": c, "cwd": a}),
    );
    agy_read(
        &scene,
        c,
        "r1",
        "Showing lines 1-3 of 3\n1: one\n2: two\n3: three\n",
    );
    scene.edit("b", "sb", "f.txt", "one\nfrom b agy\nthree\n");
    assert!(scene.stop("b", "sb", Some(0), false).is_null());
    wait_caught_up(&scene, "a", "f.txt", "one\nfrom b agy\nthree\n");

    // PreInvocation updates repo.head via head_fast() without calling snapshot_now.
    agy_hook(
        &scene,
        "PreInvocation",
        &json!({"hookEventName": "PreInvocation", "conversationId": c, "rootConversationId": c, "cwd": a, "invocationNum": 2}),
    );

    let wt = json!({"TargetFile": a.join("f.txt"), "Overwrite": true, "CodeContent": "stale\n"});
    let d1 = agy_pre(&scene, c, "wt1", "write_to_file", wt.clone());
    assert_eq!(d1["decision"], "deny", "{d1}");
    assert_block_reason(d1["reason"].as_str().unwrap_or(""), "f.txt", "第 2 行");

    let wf = json!({"Path": a.join("f.txt"), "Overwrite": true, "Content": "stale\n"});
    let d2 = agy_pre(&scene, c, "wf1", "write_file", wf.clone());
    assert_eq!(d2["decision"], "deny", "{d2}");
    assert_block_reason(d2["reason"].as_str().unwrap_or(""), "f.txt", "第 2 行");

    let app = json!({"Path": a.join("f.txt"), "Append": true, "Content": "four\n"});
    assert_eq!(
        agy_pre(&scene, c, "wa1", "write_file", app)["decision"],
        "allow"
    );
    let new_f = json!({"TargetFile": a.join("new_agy.txt"), "CodeContent": "fresh\n"});
    assert_eq!(
        agy_pre(&scene, c, "wn1", "write_to_file", new_f)["decision"],
        "allow"
    );

    agy_read(
        &scene,
        c,
        "r2",
        "Showing lines 1-3 of 3\n1: one\n2: from b agy\n3: three\n",
    );
    assert_eq!(
        agy_pre(&scene, c, "wt2", "write_to_file", wt)["decision"],
        "allow"
    );
    assert_eq!(
        agy_pre(&scene, c, "wf2", "write_file", wf)["decision"],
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
        "agent/created",
        &json!({"hook": "agent/created", "session_id": sess, "cwd": a}),
    );
    hook_json(
        &scene,
        "dsh",
        "tools/post-execute",
        &json!({
            "hook": "tools/post-execute",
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
        "hook": "tools/pre-execute",
        "session_id": sess,
        "cwd": a,
        "tool_name": "write",
        "call_id": "w1",
        "tool_input": {"file_path": a.join("f.txt"), "content": "stale\n"},
    });
    let denied = hook_json(&scene, "dsh", "tools/pre-execute", &pre_write);
    assert_eq!(denied["action"], "deny", "{denied}");
    assert_block_reason(denied["reason"].as_str().unwrap_or(""), "f.txt", "第 2 行");

    let pre_patch_add = json!({
        "hook": "tools/pre-execute",
        "session_id": sess,
        "cwd": a,
        "tool_name": "apply_patch",
        "call_id": "p1",
        "tool_input": {"patch": "*** Begin Patch\n*** Add File: f.txt\n+stale\n*** End Patch\n"},
    });
    let denied_patch = hook_json(&scene, "dsh", "tools/pre-execute", &pre_patch_add);
    assert_eq!(denied_patch["action"], "deny", "{denied_patch}");
    assert_block_reason(
        denied_patch["reason"].as_str().unwrap_or(""),
        "f.txt",
        "第 2 行",
    );
    assert!(!kernel_holds(&scene, "a"));

    let pre_new = json!({
        "hook": "tools/pre-execute",
        "session_id": sess,
        "cwd": a,
        "tool_name": "write",
        "call_id": "w-new",
        "tool_input": {"file_path": a.join("new_dsh.txt"), "content": "fresh\n"},
    });
    assert_eq!(
        hook_json(&scene, "dsh", "tools/pre-execute", &pre_new),
        Value::Null
    );

    hook_json(
        &scene,
        "dsh",
        "tools/post-execute",
        &json!({
            "hook": "tools/post-execute",
            "session_id": sess,
            "cwd": a,
            "tool_name": "read",
            "call_id": "r2",
            "tool_input": {"file_path": a.join("f.txt")},
            "tool_result": {"is_error": false},
        }),
    );
    assert_eq!(
        hook_json(&scene, "dsh", "tools/pre-execute", &pre_write),
        Value::Null
    );
}
