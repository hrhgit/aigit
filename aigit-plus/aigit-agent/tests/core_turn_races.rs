//! Turn-end, background-lease, hook-failure, and state-concurrency regression tests:
//! - S-09: Signal 4 & Signal 5 paused while background work is active
//! - S-10: failed write tool (unchanged disk) does not trigger Signal 4 or pollute state
//! - S-11: `main_turn_end` freshness check after `pause` / `wait_confirmed`
//! - M-03: background cleared on session switch; `hold` timeout clears disk state
//! - M-04: `host_bg == None` hands over todos + provisional `BeforeTool` lease clears on denial
//! - M-11: in-flight `host.wake()` lease prevents concurrent hook from duplicating delivery
//! - M-12: `state::lock` refuses non-`NotFound` IO errors instead of overwriting live state

mod common;

use common::wake::{agy_session_start, agy_stop, write_agy_log};
use common::{Scene, base, post_tool, wait_for};
use serde_json::{Value, json};
use std::fs;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::mpsc;
use std::time::Duration;

/// S-09: while a background command is running (`hold` active), neither Signal 4
/// (`new_place`) nor Signal 5 (`idle`) may land work-in-progress mid-turn.
#[test]
fn s09_signals_4_and_5_do_not_land_while_background_work_runs() {
    let scene = Scene::new("s09-bg-signals", &["a"]);
    scene.config("aigit-agent.idleSteps", "2");
    scene.session_start("a", "sa");
    scene.edit("a", "sa", "src/lib.rs", "pub fn wip() {}\n");

    let mut bg = post_tool(
        &scene.dir("a"),
        "sa",
        "Bash",
        json!({"command": "cargo test", "run_in_background": true}),
    );
    bg["tool_response"] = json!({"backgroundTaskId": "bg1"});
    scene.hook(&bg);

    // 3 read steps (> idleSteps=2): Signal 5 must NOT fire while background runs.
    scene.read("a", "sa");
    scene.read("a", "sa");
    scene.read("a", "sa");
    assert!(
        scene.queue().is_empty(),
        "S-09: Signal 5 must not land while background runs: {:?}",
        scene.queue()
    );

    // Editing docs (new place): Signal 4 must NOT fire while background runs.
    scene.edit("a", "sa", "docs/notes.md", "# wip\n");
    assert!(
        scene.queue().is_empty(),
        "S-09: Signal 4 must not land while background runs: {:?}",
        scene.queue()
    );

    // Settled Stop after background finishes lands normally.
    assert!(scene.stop("a", "sa", Some(0), false).is_null());
    assert_eq!(scene.on_main("src/lib.rs").unwrap(), "pub fn wip() {}\n");
}

/// S-10: a failed write tool (`PostToolUseFailure`, disk unchanged) must NOT
/// trigger Signal 4 or pollute `batch`/`writers`/`seen`.
#[test]
fn s10_failed_write_tool_does_not_trigger_signal_4_or_pollute_state() {
    let scene = Scene::new("s10-failed-write", &["a"]);
    scene.session_start("a", "s1");
    scene.edit("a", "s1", "src/lib.rs", "pub fn x() { 10; }\n");

    let mut failed = base(&scene.dir("a"), "s1", "PostToolUseFailure");
    failed["tool_name"] = json!("Edit");
    failed["tool_input"] = json!({"file_path": scene.dir("a").join("docs/missing.md")});
    failed["error"] = json!("old_string not found");
    scene.hook(&failed);

    assert!(
        scene.queue().is_empty(),
        "S-10: failed Edit to docs/ must not trigger Signal 4: {:?}",
        scene.queue()
    );
    let raw = scene.state("a").to_string();
    assert!(
        !raw.contains("docs/missing.md"),
        "S-10: failed write path must not pollute state: {raw}"
    );
}

/// S-11: while `main_turn_end` pauses waiting for landing, if a new session starts
/// or `SessionEnd` runs, the stale `Stop` must NOT overwrite the new session's
/// background/idle/todo state.
#[test]
fn s11_stale_stop_after_pause_does_not_overwrite_new_session() {
    let scene = Scene::new("s11-stale-stop", &["a"]);
    let started_flag = scene.root.join("hook-started");
    let release_flag = scene.root.join("hook-release");
    scene.pre_land(&format!(
        "touch '{}'\nwhile [ ! -e '{}' ]; do sleep 0.05; done\nexit 0",
        started_flag.display(),
        release_flag.display()
    ));
    scene.session_start("a", "s1");
    scene.edit("a", "s1", "src/lib.rs", "pub fn x() { 11; }\n");

    let scene_ref = &scene;
    std::thread::scope(|s| {
        let stop_thread = s.spawn(move || scene_ref.stop("a", "s1", Some(0), false));
        wait_for("pre-land hook started", || started_flag.exists());

        scene_ref.session_start("a", "s2");
        let told = scene_ref.agent(
            &scene_ref.dir("a"),
            &["tell", "--key", "s2-todo", "--todo", "--text", "for s2"],
        );
        assert_eq!(told["ok"], true, "{told}");
        let mut pre_bg = base(&scene_ref.dir("a"), "s2", "PreToolUse");
        pre_bg["tool_name"] = json!("Bash");
        pre_bg["tool_input"] = json!({"command": "sleep 60", "run_in_background": true});
        scene_ref.hook(&pre_bg);

        fs::write(&release_flag, "").unwrap();
        let ans = stop_thread.join().unwrap();
        assert!(
            ans.is_null(),
            "S-11: stale Stop must not return Continue for s2's todo: {ans}"
        );
    });

    let st = scene.agent_status("a");
    assert_eq!(st["session"], "s2", "{st}");
    assert!(
        st["idle"].is_null(),
        "S-11: stale s1 Stop must not mark active s2 as idle: {st}"
    );
    let held = st["held"].as_array().unwrap();
    assert!(
        held.iter().any(|h| h["key"] == "s2-todo"),
        "S-11: stale s1 Stop must not swallow s2's todo: {st}"
    );
    scene.session_end("a", "s2");
}

/// M-03: switching sessions without `SessionEnd` clears `background` and releases `hold`;
/// `hold` timeout clears `background` on disk so stale leases never linger.
#[test]
fn m03_background_cleared_on_session_switch_and_hold_timeout() {
    let scene = Scene::new("m03-bg-lifecycle", &["a"]);
    scene.config("aigit-agent.backgroundHold", "2");
    let dir = scene.dir("a");

    let start1 = json!({"hookEventName": "SessionStart", "conversationId": "c1", "rootConversationId": "c1", "cwd": dir});
    assert!(
        scene
            .host_hook("agy", "SessionStart", &start1)
            .status
            .success()
    );
    let mut bg = post_tool(
        &dir,
        "c1",
        "Bash",
        json!({"command": "sleep 100", "run_in_background": true}),
    );
    bg["tool_response"] = json!({"backgroundTaskId": "bg1"});
    scene.hook(&bg);
    let is_held = || {
        let out = scene.aigit(&dir, &["hold", "--list"]);
        out["holds"]
            .as_array()
            .is_some_and(|hs| hs.iter().any(|h| h["key"] == "aigit-agent-bg"))
    };
    assert!(is_held(), "hold must be active in c1");

    let start2 = json!({"hookEventName": "SessionStart", "conversationId": "c2", "rootConversationId": "c2", "cwd": dir});
    assert!(
        scene
            .host_hook("agy", "SessionStart", &start2)
            .status
            .success()
    );
    wait_for("M-03: hold released on session switch", || !is_held());

    // Start bg in c2 and let backgroundHold=2 expire -> kernel hold releases
    // and next hook clears expired `kernel_until` while keeping local bg state
    // active until settled TurnEnd (S-07).
    let mut bg2 = post_tool(
        &dir,
        "c2",
        "Bash",
        json!({"command": "sleep 100", "run_in_background": true}),
    );
    bg2["tool_response"] = json!({"backgroundTaskId": "bg2"});
    scene.hook(&bg2);
    assert!(is_held());
    wait_for("M-03: hold expires after 2s", || !is_held());
    // Wait past the 1-second release grace window (`L-07`) so `expire_stale`
    // clears `kernel_until` on disk while retaining the local bg hold (`S-07`).
    wait_for("M-03/S-07: expired kernel_until cleared on disk", || {
        scene.read("a", "c2");
        let st = scene.state("a");
        let kernel_until = st["session"]["holds"]
            .as_array()
            .and_then(|hs| hs.first())
            .and_then(|h| h.get("kernel_until"));
        kernel_until.is_none_or(Value::is_null)
    });
    assert!(scene.stop("a", "c2", Some(0), false).is_null());
    assert!(
        scene.state("a")["session"]["holds"]
            .as_array()
            .is_none_or(Vec::is_empty),
        "settled stop clears local background hold: {}",
        scene.state("a")
    );
}

/// M-04: on a host where `Stop` has `host_bg == None` (Codex), a pending todo
/// is NOT swallowed when a prior background tool ran (we release hold and hand
/// over todos), and a denied `PreToolUse(run_in_background)` clears on the next tool.
#[test]
fn m04_unknown_host_bg_hands_over_todos_and_denied_pretool_clears_provisional() {
    let scene = Scene::new("m04-codex-bg", &["a"]);
    let dir = scene.dir("a");

    let mut bg = post_tool(
        &dir,
        "sc",
        "Bash",
        json!({"command": "sleep 100", "run_in_background": true}),
    );
    bg["tool_response"] = json!({"backgroundTaskId": "bg1"});
    scene.hook(&bg);
    let told = scene.agent(&dir, &["tell", "--key", "k", "--todo", "--text", "fix me"]);
    assert_eq!(told["ok"], true, "{told}");

    let codex_stop = json!({
        "hook_event_name": "Stop",
        "session_id": "sc",
        "cwd": dir,
        "stop_hook_active": false
    });
    let out = scene.host_hook("codex", "Stop", &codex_stop);
    assert!(out.status.success(), "{out:?}");
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stdout.contains("fix me"),
        "M-04: Codex Stop with host_bg=None must hand over todo: stdout={stdout} stderr={}",
        String::from_utf8_lossy(&out.stderr)
    );

    // Denied PreToolUse(run_in_background: true): parallel Read keeps provisional
    // hold alive (S-03), then PostToolBatch (or UserPromptSubmit) releases it.
    let mut pre_bg = base(&dir, "sc", "PreToolUse");
    pre_bg["tool_name"] = json!("Bash");
    pre_bg["tool_use_id"] = json!("denied-1");
    pre_bg["tool_input"] = json!({"command": "sleep 100", "run_in_background": true});
    scene.hook(&pre_bg);
    scene.read("a", "sc");
    let bg_held = || {
        let out = scene.aigit(&dir, &["hold", "--list"]);
        out["holds"]
            .as_array()
            .is_some_and(|hs| hs.iter().any(|h| h["key"] == "aigit-agent-bg"))
    };
    assert!(
        bg_held(),
        "S-03: parallel Read must not drop in-flight provisional bg hold"
    );
    let batch = base(&dir, "sc", "PostToolBatch");
    scene.hook(&batch);
    assert!(
        !bg_held(),
        "M-04: provisional hold must be released on PostToolBatch after denied PreToolUse"
    );
}

/// M-11: while `host.wake()` is in flight outside the directory lock, the picked
/// todo carries a short `waking_until` lease so a concurrent hook editing the
/// file does NOT deliver a duplicate copy; if `host.wake()` fails, the lease is
/// cleared so the next turn/hook delivers it normally.
#[test]
fn m11_inflight_wake_lease_dedups_concurrent_hook_and_clears_on_failure() {
    let scene = Scene::new("m11-inflight-lease", &["a"]);
    let tok = scene.agent(&scene.repo, &["wake-token", "--json"]);
    assert_eq!(tok["ok"], true, "{tok}");

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let (arrived_tx, arrived_rx) = mpsc::channel::<()>();
    let (release_tx, release_rx) = mpsc::channel::<()>();
    let server = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut buf = [0u8; 4096];
        let _ = stream.read(&mut buf);
        let _ = arrived_tx.send(());
        let _ = release_rx.recv_timeout(Duration::from_secs(5));
        // Return 500 so wake fails and must release `waking_until`.
        let _ = stream
            .write_all(b"HTTP/1.1 500 Internal Server Error\r\nContent-Length: 4\r\n\r\nfail");
    });

    write_agy_log(&scene, "cli-20261208_120000.log", "sess-m11", port);
    let dir = scene.dir("a");
    agy_session_start(&scene, "a", "sess-m11");
    assert_eq!(agy_stop(&scene, "a", "sess-m11", true, false), json!({}));

    let scene_ref = &scene;
    let dir_ref = &dir;
    std::thread::scope(|s| {
        let w = s.spawn(move || {
            scene_ref.agent(
                dir_ref,
                &[
                    "tell",
                    "--key",
                    "k-m11",
                    "--todo",
                    "--path",
                    "f.txt",
                    "--text",
                    "inflight-msg",
                ],
            )
        });
        arrived_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("wake HTTP call must start");

        // While wake HTTP is paused in flight, editing f.txt must NOT also say the todo.
        let reply = scene_ref.edit("a", "sess-m11", "f.txt", "edit during wake\n");
        assert!(
            Scene::said(&reply).is_empty(),
            "M-11: concurrent hook must not duplicate in-flight waking todo: {reply}"
        );

        let _ = release_tx.send(());
        let told = w.join().unwrap();
        assert_eq!(told["ok"], true, "{told}");
    });
    server.join().unwrap();

    // Wake failed (HTTP 500) -> lease cleared -> subsequent Stop hands over the todo!
    let answer = scene.stop("a", "sess-m11", Some(0), false);
    assert!(
        Scene::said(&answer).contains("inflight-msg"),
        "M-11: after failed wake clears lease, Stop must deliver the todo: {answer}"
    );
}

/// M-12: when the state file exists but cannot be read (non-`NotFound` IO error,
/// simulated by replacing it with a directory -> EISDIR), `state::lock` must
/// return `Err` instead of treating it as fresh blank state and overwriting.
#[test]
fn m12_state_lock_refuses_non_notfound_io_error() {
    let scene = Scene::new("m12-io-err", &["a"]);
    let root = scene.git(&scene.dir("a"), &["rev-parse", "--show-toplevel"]);
    let path = scene.state_file("a");
    fs::create_dir_all(&path).unwrap();
    let res = aigit_agent::core::state::lock(&scene.data(), &root);
    assert!(
        res.is_err(),
        "M-12: EISDIR reading state file must return Err, not fresh blank state"
    );
    assert!(path.is_dir(), "M-12: directory must not be overwritten");
}
