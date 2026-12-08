//! Standalone-worktree subagents, subagent failure/background/due handover,
//! and continued-turn wake loop prevention (S-06, M-02, M-07).

mod common;

use aigit_agent::contract::Host;
use aigit_agent::hosts::dsh::Dsh;
use common::{Scene, base, post_tool};
use serde_json::{Value, json};
use std::fs;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
use std::time::Duration;

/// S-06: standalone-worktree subagents (Claude `isolation:worktree`, agy `swarm`,
/// dsh standalone `cwd`) run full turn-end publish, land, wait, hold release,
/// and raise `session_ended` if exiting with unlanded work.
#[test]
fn s06_standalone_worktree_subagents_land_release_hold_and_alarm_on_unlanded_exit() {
    let scene = Scene::new("s06-standalone", &["a", "b", "c", "d"]);
    scene.session_start("a", "s-main");

    // (a) Claude `isolation:worktree` nested under `<repo>/.claude/worktrees/agent-1`.
    let nested_rel = ".claude/worktrees/agent-1";
    let wt_sub = scene.repo.join(nested_rel);
    fs::create_dir_all(wt_sub.parent().unwrap()).unwrap();
    let conn = scene.aigit(&scene.repo, &["connect", nested_rel]);
    assert_eq!(conn["ok"], true, "{conn}");

    // Subagent acquires a background hold, writes `sub.rs`, then stops cleanly.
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
    let reply = scene.hook(&sub_stop);
    assert!(
        reply.is_null(),
        "clean standalone SubagentStop should pass: {reply}"
    );
    assert_eq!(
        scene.on_main("sub.rs").as_deref(),
        Some("pub fn from_claude_sub() {}\n"),
        "S-06(a): Claude isolation:worktree subagent must land on SubagentStop"
    );
    // Background lease must be cleared so hold does not leak for 7200s.
    let all_status = scene.agent(&wt_sub, &["status", "--json"]);
    let wt_canon = fs::canonicalize(&wt_sub).unwrap();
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
    assert_eq!(
        sub_entry["alarms"],
        json!([]),
        "S-06(a): landed standalone subagent must have no alarms: {sub_entry}"
    );

    // (b) agy `swarm` worker (`conversationId != rootConversationId`) in worktree `b`.
    let dir_b = scene.dir("b");
    scene.write("b", "swarm.rs", "pub fn from_swarm() {}\n");
    let agy_post = json!({
        "hookEventName": "PostToolUse",
        "conversationId": "conv-worker-1",
        "rootConversationId": "conv-coordinator",
        "cwd": dir_b,
        "workspacePaths": [dir_b],
        "toolCall": {
            "id": "t1",
            "name": "write_file",
            "args": {"Path": dir_b.join("swarm.rs")}
        }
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
    assert_eq!(
        scene.on_main("swarm.rs").as_deref(),
        Some("pub fn from_swarm() {}\n"),
        "S-06(b): agy swarm worker in standalone worktree must land on Stop(fullyIdle:true)"
    );

    // (d) dsh standalone `cwd` subagent in worktree `d`.
    let dir_d = scene.dir("d");
    scene.write("d", "dsh_sub.rs", "pub fn from_dsh_sub() {}\n");
    let dsh_after = json!({
        "hook": "after-tool",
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
            .host_hook("dsh", "after-tool", &dsh_after)
            .status
            .success()
    );
    let dsh_stop = json!({
        "hook": "turn-end",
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
            .host_hook("dsh", "turn-end", &dsh_stop)
            .status
            .success()
    );
    assert_eq!(
        scene.on_main("dsh_sub.rs").as_deref(),
        Some("pub fn from_dsh_sub() {}\n"),
        "S-06(d): dsh standalone subagent must land on turn-stopping"
    );

    // (c) Standalone subagent whose landing is rejected and exits on `continued: true`
    //     must raise `session_ended` alarm so unlanded work is not silently lost.
    scene.pre_land(r#"cat > /dev/null; printf '{"decision":"reject","reason":"bad code"}\n'"#);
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
    assert_eq!(
        block["decision"], "block",
        "S-06(c): rejected standalone subagent landing must request continuation: {block}"
    );

    let mut c_stop2 = base(&dir_c, "s-main", "SubagentStop");
    c_stop2["agent_id"] = json!("agent-c");
    c_stop2["stop_hook_active"] = json!(true);
    c_stop2["background_tasks"] = json!([]);
    assert!(scene.hook(&c_stop2).is_null());

    let c_status = scene.agent_status("c");
    let alarm_kinds: Vec<&str> = c_status["alarms"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|a| a["kind"].as_str())
        .collect();
    assert!(
        alarm_kinds.contains(&"session_ended"),
        "S-06(c): exited standalone subagent with unlanded work must raise session_ended alarm: {c_status}"
    );
}

/// M-07: `subagent_end` skips `Continue` on `failed`, ignores `background == Some(true)`,
/// `dsh.rs` does not mark `SubagentMoment::End` when `active_jobs > 0`, and
/// `end_agent` clears `due`/`due_tree` so transferring todos never interrupts superior mid-turn.
#[test]
fn m07_subagent_end_respects_failed_background_dsh_and_clears_due_on_handover() {
    // (c) dsh `agent/turn-stopping` with `active_jobs: 1` must NOT set `SubagentMoment::End`.
    let dsh_bg = Dsh
        .parse(
            Some("turn-end"),
            &json!({
                "hook": "turn-end",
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
    assert!(
        !dsh_bg.is_subagent_end(),
        "M-07(c): dsh subagent with active_jobs=1 must not be marked SubagentMoment::End: {dsh_bg:?}"
    );

    // (a) Failed subagent Stop (agy `error: "quota exceeded"`) must NOT return Continue,
    //     and must hand its todo up to main.
    let scene = Scene::new("m07-subagent", &["a", "b"]);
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
    let told = scene.agent(
        &dir_a,
        &[
            "tell",
            "--key",
            "t-err",
            "--todo",
            "--path",
            "f.txt",
            "--text",
            "aigit-x：需要修 f",
        ],
    );
    assert_eq!(told["ok"], true, "{told}");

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
    assert!(
        body.get("decision").is_none(),
        "M-07(a): failed subagent Stop must not return decision:continue: {body}"
    );
    let held_a = scene.agent_status("a")["held"].clone();
    assert_eq!(held_a.as_array().unwrap().len(), 1, "{held_a}");
    assert_eq!(
        held_a[0]["owner"], "",
        "M-07(a): failed subagent must hand todo up to main: {held_a}"
    );

    // (b) Claude SubagentStop with active `background_tasks` must return Nothing
    //     and NOT end the subagent yet.
    scene.session_start("b", "sb");
    let sub_b = common::Sub {
        id: "sb-1",
        parent: None,
    };
    scene.sub_edit("b", "sb", sub_b, "g.txt", "sub b edit\n");
    scene.sub_edit("b", "sb", sub_b, "f.txt", "move last_files away\n");
    let told_b = scene.agent(
        &scene.dir("b"),
        &[
            "tell",
            "--key",
            "t-bg",
            "--todo",
            "--path",
            "g.txt",
            "--text",
            "aigit-x：bg 待办",
        ],
    );
    assert_eq!(told_b["ok"], true, "{told_b}");
    let mut bg_sub_stop = base(&scene.dir("b"), "sb", "SubagentStop");
    bg_sub_stop["stop_hook_active"] = json!(false);
    bg_sub_stop["background_tasks"] = json!([{"id": "task-1"}]);
    let bg_sub_stop = scene.sent_by(bg_sub_stop, sub_b);
    let bg_reply = scene.hook(&bg_sub_stop);
    assert!(
        bg_reply.is_null(),
        "M-07(b): subagent with active background_tasks must return Nothing: {bg_reply}"
    );
    assert_eq!(
        scene.agent_status("b")["held"][0]["owner"],
        "sb-1",
        "M-07(b): subagent with active background_tasks must NOT be ended"
    );

    // (d) `end_agent` clears `due`/`due_tree` on transferred todo so main's next
    //     unrelated `PreInvocation` is NOT interrupted mid-turn!
    //     (In dir `a` above, `sub_post` edited `f.txt` -> `tell` marked `f.txt` as `due`,
    //     then `sub_fail_stop` ran `end_agent` handing `t-err` to main.)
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
    let pre_text = String::from_utf8_lossy(&pre_out.stdout);
    assert!(
        !pre_text.contains("需要修 f"),
        "M-07(d): end_agent must clear due so superior's unrelated PreInvocation is not interrupted: {pre_text}"
    );
    // Main's TurnEnd still receives the handed-up todo!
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
    let stop_text = String::from_utf8_lossy(&stop_out.stdout);
    assert!(
        stop_text.contains("需要修 f"),
        "M-07(d): superior's TurnEnd must still receive handed-up todo: {stop_text}"
    );
}

/// M-02: on `continued == true` turn end, must NOT create `main-conflict-again`
/// and must NOT mark `idle` if unsaid todos were skipped, so a sibling worktree's
/// `main_advanced` cannot wake the session into an infinite loop.
#[test]
fn m02_continued_turn_end_does_not_queue_conflict_again_or_wake_on_sibling_land() {
    let scene = Scene::new("m02-no-loop", &["a", "b"]);
    scene.agent(&scene.repo, &["install", "--json"]);

    // Local TCP wake listener mimicking dsh wake bridge.
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let port = listener.local_addr().unwrap().port();
    let wakes = Arc::new(AtomicUsize::new(0));
    let wakes_bg = Arc::clone(&wakes);
    let stop_flag = Arc::new(AtomicUsize::new(0));
    let stop_bg = Arc::clone(&stop_flag);
    let handle = std::thread::spawn(move || {
        while stop_bg.load(Ordering::Relaxed) == 0 {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    let _ = stream.set_read_timeout(Some(Duration::from_millis(500)));
                    let mut buf = [0u8; 4096];
                    let _ = stream.read(&mut buf);
                    wakes_bg.fetch_add(1, Ordering::SeqCst);
                    let _ = stream.write_all(b"{\"ok\":true}\n");
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(20));
                }
                Err(_) => break,
            }
        }
    });

    let dir_a = scene.dir("a");
    let wake_obj = json!({"port": port, "token": "tok-m02"});
    let dsh_start = json!({
        "hook": "session-start",
        "dsh_event": "agent/created",
        "session_id": "sa-dsh",
        "cwd": dir_a,
        "source": "startup",
        "aigit_wake": wake_obj
    });
    assert!(
        scene
            .host_hook("dsh", "session-start", &dsh_start)
            .status
            .success()
    );

    // Create a conflict on `f.txt`: `a` edits `f.txt`, `b` lands conflicting `f.txt`.
    scene.write("a", "f.txt", "one\ntwo-a\nthree\n");
    let dsh_edit = json!({
        "hook": "after-tool",
        "dsh_event": "tools/post-execute",
        "session_id": "sa-dsh",
        "cwd": dir_a,
        "aigit_wake": wake_obj,
        "tool_name": "edit",
        "tool_input": {"file_path": dir_a.join("f.txt")},
        "tool_result": {"is_error": false}
    });
    assert!(
        scene
            .host_hook("dsh", "after-tool", &dsh_edit)
            .status
            .success()
    );

    scene.edit("b", "sb", "f.txt", "one\ntwo-b\nthree\n");
    assert!(scene.stop("b", "sb", Some(0), false).is_null());
    scene.settle();
    scene.aigit(&scene.repo, &["plugin", "run"]);

    // Stop #1 (`continued: false`): blocks with main-conflict.
    let stop1 = json!({
        "hook": "turn-end",
        "dsh_event": "agent/turn-stopping",
        "session_id": "sa-dsh",
        "cwd": dir_a,
        "aigit_wake": wake_obj,
        "stop_reason": "completed",
        "active_jobs": 0,
        "active_subagents": 0,
        "continued": false
    });
    let out1 = scene.host_hook("dsh", "turn-end", &stop1);
    assert!(out1.status.success(), "{out1:?}");
    assert!(
        String::from_utf8_lossy(&out1.stdout).contains("continue"),
        "Stop #1 must request continuation: {}",
        String::from_utf8_lossy(&out1.stdout)
    );

    // Stop #2 (`continued: true`): conflict still unresolved -> must NOT add `main-conflict-again`.
    let stop2 = json!({
        "hook": "turn-end",
        "dsh_event": "agent/turn-stopping",
        "session_id": "sa-dsh",
        "cwd": dir_a,
        "aigit_wake": wake_obj,
        "stop_reason": "completed",
        "active_jobs": 0,
        "active_subagents": 0,
        "continued": true
    });
    let out2 = scene.host_hook("dsh", "turn-end", &stop2);
    assert!(out2.status.success(), "{out2:?}");
    assert!(
        String::from_utf8_lossy(&out2.stdout).trim().is_empty(),
        "Stop #2 (continued) must let stop: {}",
        String::from_utf8_lossy(&out2.stdout)
    );
    let st_a = scene.agent_status("a");
    assert!(
        !st_a["held"]
            .as_array()
            .unwrap()
            .iter()
            .any(|h| h["key"] == "main-conflict-again"),
        "M-02: continued Stop must not create main-conflict-again: {st_a}"
    );

    // Sibling `b` lands unrelated `g.txt` and triggers `on-event` (`main_advanced`):
    // `a` must NOT be woken!
    scene.edit("b", "sb", "g.txt", "unrelated b\n");
    assert!(scene.stop("b", "sb", Some(0), false).is_null());
    scene.settle();
    scene.aigit(&scene.repo, &["plugin", "run"]);

    stop_flag.store(1, Ordering::Relaxed);
    let _ = handle.join();
    assert_eq!(
        wakes.load(Ordering::SeqCst),
        0,
        "M-02: sibling main_advanced must not wake session after continued Stop"
    );

    // Also verify: if an unsaid todo existed on `continued: true` Stop, `idle` must NOT be set.
    let told = scene.agent(
        &dir_a,
        &[
            "tell",
            "--key",
            "skipped-todo",
            "--todo",
            "--text",
            "aigit-x：跳过的待办",
        ],
    );
    assert_eq!(told["ok"], true, "{told}");
    assert!(scene.host_hook("dsh", "turn-end", &stop2).status.success());
    let st_after = scene.agent_status("a");
    assert!(
        st_after["idle"].is_null(),
        "M-02: continued Stop that skipped unsaid todos must not mark idle: {st_after}"
    );
}
