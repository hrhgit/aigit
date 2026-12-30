//! Standalone-workdir subagent turn-end landing/alarms and shared-workdir
//! subagent failure, background-task, and `due`-clearing handover rules.

use crate::common;

use aigit_agent::contract::Host;
use aigit_host_dsh::Dsh;
use common::{Scene, Sub, alarm_kinds, base, post_tool, tell, undelivered};
use serde_json::{Value, json};
use std::fs;

/// Claude `isolation:worktree` subagent acquires/releases background holds and
/// lands at `SubagentStop`.
#[test]
fn claude_isolation_worktree_subagent_lands_and_releases_hold() {
    let scene = Scene::new("sub-claude-wt", &["a"]);
    scene.session_start("a", "s-main");

    let nested_rel = ".claude/worktrees/agent-1";
    let wt_sub = scene.repo.join(nested_rel);
    fs::create_dir_all(wt_sub.parent().unwrap()).unwrap();
    assert_eq!(
        scene.aigit(&scene.repo, &["connect", nested_rel])["ok"],
        true
    );

    let mut bg = post_tool(
        &wt_sub,
        "s-main",
        "Bash",
        json!({"command": "sleep 0.1", "run_in_background": true}),
    );
    bg["agent_id"] = json!("agent-1");
    bg["agent_type"] = json!("general-purpose");
    bg["tool_response"] = json!({"backgroundTaskId": "bg-1"});
    scene.hook(&bg);

    let sub_file = wt_sub.join("sub.rs");
    fs::write(&sub_file, "pub fn from_claude_sub() {}\n").unwrap();
    let mut edit = post_tool(&wt_sub, "s-main", "Write", json!({"file_path": sub_file}));
    edit["agent_id"] = json!("agent-1");
    edit["agent_type"] = json!("general-purpose");
    scene.hook(&edit);

    let mut sub_stop = base(&wt_sub, "s-main", "SubagentStop");
    sub_stop["agent_id"] = json!("agent-1");
    sub_stop["agent_type"] = json!("general-purpose");
    sub_stop["stop_hook_active"] = json!(false);
    sub_stop["background_tasks"] = json!([]);
    assert!(scene.hook(&sub_stop).is_null());
    assert_eq!(
        scene.on_main("sub.rs").as_deref(),
        Some("pub fn from_claude_sub() {}\n")
    );
    let wt_canon = fs::canonicalize(&wt_sub).unwrap();
    let all_status = scene.agent(&wt_sub, &["status", "--json"]);
    let sub_entry = all_status["dirs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|d| {
            d["dir"]
                .as_str()
                .and_then(|p| fs::canonicalize(p).ok())
                .as_deref()
                == Some(wt_canon.as_path())
        })
        .expect("wt-sub entry in status");
    assert_eq!(sub_entry["alarms"], json!([]), "{sub_entry}");
}

/// agy `swarm` and dsh standalone-workdir subagents land cleanly at turn end.
#[test]
fn agy_swarm_and_dsh_standalone_subagents_land_at_turn_end() {
    let scene = Scene::new("sub-agy-dsh", &["b", "d"]);

    let dir_b = scene.dir("b");
    scene.write("b", "swarm.rs", "pub fn from_swarm() {}\n");
    let agy_post = json!({
        "hookEventName": "PostToolUse",
        "conversationId": "conv-worker-1",
        "rootConversationId": "conv-coordinator",
        "cwd": dir_b,
        "workspacePaths": [dir_b],
        "toolCall": {"id": "t1", "name": "write_file", "args": {"Path": dir_b.join("swarm.rs")}}
    });
    assert!(
        scene
            .host_hook("agy", "PostToolUse", &agy_post)
            .status
            .success()
    );
    let agy_stop = json!({
        "hookEventName": "Stop",
        "conversationId": "conv-worker-1",
        "rootConversationId": "conv-coordinator",
        "cwd": dir_b,
        "workspacePaths": [dir_b],
        "terminationReason": "NO_TOOL_CALL",
        "fullyIdle": true,
        "error": "",
        "continuationActive": false
    });
    assert!(scene.host_hook("agy", "Stop", &agy_stop).status.success());
    scene.settle();
    assert_eq!(
        scene.on_main("swarm.rs").as_deref(),
        Some("pub fn from_swarm() {}\n")
    );

    let dir_d = scene.dir("d");
    scene.write("d", "dsh_sub.rs", "pub fn from_dsh_sub() {}\n");
    let dsh_after = json!({
        "hook": "tools/post-execute",
        "dsh_event": "tools/post-execute",
        "session_id": "dsh-sub-1",
        "cwd": dir_d,
        "subagent": {"id": "dsh-sub-1", "kind": "worker", "parent_is_root": true},
        "tool_name": "write",
        "tool_input": {"file_path": dir_d.join("dsh_sub.rs")},
        "tool_result": {"is_error": false}
    });
    assert!(
        scene
            .host_hook("dsh", "tools/post-execute", &dsh_after)
            .status
            .success()
    );
    let dsh_stop = json!({
        "hook": "agent/turn-stopping",
        "dsh_event": "agent/turn-stopping",
        "session_id": "dsh-sub-1",
        "cwd": dir_d,
        "subagent": {"id": "dsh-sub-1", "kind": "worker", "parent_is_root": true},
        "stop_reason": "completed",
        "active_jobs": 0,
        "active_subagents": 0,
        "continued": false
    });
    assert!(
        scene
            .host_hook("dsh", "agent/turn-stopping", &dsh_stop)
            .status
            .success()
    );
    assert_eq!(
        scene.on_main("dsh_sub.rs").as_deref(),
        Some("pub fn from_dsh_sub() {}\n")
    );
}

/// Standalone subagent whose landing is rejected and exits on `continued: true`
/// leaves the rejection visible without synthesizing a session alarm.
#[test]
fn standalone_workdir_subagent_unlanded_exit_keeps_rejection_without_session_alarm() {
    let scene = Scene::new("sub-standalone-rej", &["c"]);
    scene.pre_land("echo 'bad code' >&2; exit 1");
    let dir_c = scene.dir("c");
    let c_file = scene.write("c", "bad.rs", "bad\n");
    let mut c_edit = post_tool(&dir_c, "s-main", "Write", json!({"file_path": c_file}));
    c_edit["agent_id"] = json!("agent-c");
    scene.hook(&c_edit);

    let mut c_stop1 = base(&dir_c, "s-main", "SubagentStop");
    c_stop1["agent_id"] = json!("agent-c");
    c_stop1["stop_hook_active"] = json!(false);
    c_stop1["background_tasks"] = json!([]);
    let block = scene.hook(&c_stop1);
    assert_eq!(block["decision"], "block", "{block}");

    let mut c_stop2 = base(&dir_c, "s-main", "SubagentStop");
    c_stop2["agent_id"] = json!("agent-c");
    c_stop2["stop_hook_active"] = json!(true);
    c_stop2["background_tasks"] = json!([]);
    assert!(scene.hook(&c_stop2).is_null());

    assert_eq!(scene.agent_status("c")["rejected"]["reason"], "bad code");
    assert!(
        !alarm_kinds(&scene, "c")
            .iter()
            .any(|k| k == "session_ended")
    );
}

/// Failed subagent Stop does not return `Continue` and keeps its explicitly
/// addressed todo pinned to the subagent without handing it up to main.
#[test]
fn failed_subagent_keeps_addressed_todo_without_handing_up_to_superior() {
    let scene = Scene::new("sub-failed-handover", &["a"]);
    let dir_a = scene.dir("a");
    let agy_start = json!({
        "hookEventName": "SessionStart",
        "conversationId": "conv-root",
        "rootConversationId": "conv-root",
        "cwd": dir_a,
        "workspacePaths": [dir_a]
    });
    assert!(
        scene
            .host_hook("agy", "SessionStart", &agy_start)
            .status
            .success()
    );

    scene.write("a", "f.txt", "sub failed edit\n");
    let sub_post = json!({
        "hookEventName": "PostToolUse",
        "conversationId": "conv-sub-err",
        "rootConversationId": "conv-root",
        "cwd": dir_a,
        "workspacePaths": [dir_a],
        "toolCall": {"id": "t1", "name": "edit_file", "args": {"Path": dir_a.join("f.txt")}}
    });
    assert!(
        scene
            .host_hook("agy", "PostToolUse", &sub_post)
            .status
            .success()
    );
    tell(
        &scene,
        "a",
        &[
            "--key",
            "t-err",
            "--to",
            "conv-sub-err",
            "--todo",
            "--path",
            "f.txt",
            "--text",
            "aigit-x：需要修 f",
        ],
    );

    let sub_fail_stop = json!({
        "hookEventName": "Stop",
        "conversationId": "conv-sub-err",
        "rootConversationId": "conv-root",
        "cwd": dir_a,
        "workspacePaths": [dir_a],
        "terminationReason": "ERROR",
        "fullyIdle": true,
        "error": "quota exceeded",
        "continuationActive": false
    });
    let out = scene.host_hook("agy", "Stop", &sub_fail_stop);
    assert!(out.status.success(), "{out:?}");
    let body: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert!(body.get("decision").is_none(), "{body}");
    let held_a = undelivered(&scene, "a");
    assert_eq!(held_a.len(), 1, "{held_a:?}");
    assert_eq!(
        held_a[0]["to"]["ids"],
        json!(["conv-sub-err"]),
        "{held_a:?}"
    );

    let main_pre = json!({
        "hookEventName": "PreInvocation",
        "conversationId": "conv-root",
        "rootConversationId": "conv-root",
        "cwd": dir_a,
        "workspacePaths": [dir_a],
        "invocationNum": 1
    });
    let pre_out = scene.host_hook("agy", "PreInvocation", &main_pre);
    assert!(pre_out.status.success(), "{pre_out:?}");
    assert!(
        !String::from_utf8_lossy(&pre_out.stdout).contains("需要修 f"),
        "superior's PreInvocation must not receive subagent's addressed todo"
    );

    let main_stop = json!({
        "hookEventName": "Stop",
        "conversationId": "conv-root",
        "rootConversationId": "conv-root",
        "cwd": dir_a,
        "workspacePaths": [dir_a],
        "terminationReason": "NO_TOOL_CALL",
        "fullyIdle": true,
        "error": "",
        "continuationActive": false
    });
    let stop_out = scene.host_hook("agy", "Stop", &main_stop);
    assert!(stop_out.status.success(), "{stop_out:?}");
    assert!(
        !String::from_utf8_lossy(&stop_out.stdout).contains("需要修 f"),
        "superior's TurnEnd must not receive subagent's addressed todo"
    );
    assert_eq!(
        undelivered(&scene, "a")[0]["to"]["ids"],
        json!(["conv-sub-err"])
    );
}

/// Subagent with active background work stays open across dsh (`active_jobs: 1`)
/// and Claude (`background_tasks` non-empty). Its model has stopped, so like a
/// main session it takes its own todo at that stop, once.
#[test]
fn subagent_with_active_background_work_stays_open_across_dsh_and_claude() {
    let dsh_bg = Dsh
        .parse(
            Some("agent/turn-stopping"),
            &json!({
                "hook": "agent/turn-stopping",
                "dsh_event": "agent/turn-stopping",
                "session_id": "sub-1",
                "subagent": {"id": "sub-1", "parent_is_root": true},
                "stop_reason": "completed",
                "active_jobs": 1,
                "active_subagents": 0,
                "continued": false
            }),
        )
        .unwrap()
        .unwrap();
    assert!(!dsh_bg.is_subagent_end(), "{dsh_bg:?}");

    let scene = Scene::new("sub-active-bg", &["b"]);
    scene.session_start("b", "sb");
    let sub_b = Sub {
        id: "sb-1",
        parent: None,
    };
    scene.sub_edit("b", "sb", sub_b, "g.txt", "sub b edit\n");
    scene.sub_edit("b", "sb", sub_b, "f.txt", "unrelated edit\n");
    tell(
        &scene,
        "b",
        &[
            "--key",
            "t-bg",
            "--todo",
            "--path",
            "g.txt",
            "--to",
            sub_b.id,
            "--text",
            "aigit-x：bg 待办",
        ],
    );
    let mut bg_sub_stop = base(&scene.dir("b"), "sb", "SubagentStop");
    bg_sub_stop["stop_hook_active"] = json!(false);
    bg_sub_stop["background_tasks"] = json!([{"id": "task-1"}]);
    let bg_sub_stop = scene.sent_by(bg_sub_stop, sub_b);
    let handed = scene.hook(&bg_sub_stop);
    assert_eq!(handed["decision"], "block", "{handed}");
    assert!(handed["reason"].as_str().unwrap().contains("bg 待办"));
    assert_eq!(undelivered(&scene, "b"), Vec::<Value>::new());
    assert!(scene.hook(&bg_sub_stop).is_null(), "handed over once");
    let entry = &scene.state("b")["session"]["agents"][sub_b.id];
    assert!(entry.is_object(), "{entry}");
    assert!(entry["ended"].is_null(), "stays open: {entry}");
}
