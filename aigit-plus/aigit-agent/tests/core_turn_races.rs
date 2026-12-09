//! Turn-end, hook-failure, wake-lease, and state-concurrency regression tests:
//! - S-10: failed write tool (unchanged disk) does not trigger Signal 4 or pollute state
//! - S-11: `main_turn_end` freshness check after `pause` / `wait_confirmed`
//! - M-11: in-flight `host.wake()` lease prevents concurrent hook from duplicating delivery
//! - M-12: `state::lock` refuses non-`NotFound` IO errors instead of overwriting live state

mod common;

use common::wake::{agy_session_start, agy_stop, write_agy_log};
use common::{Scene, base, wait_for};
use serde_json::json;
use std::fs;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::mpsc;
use std::time::Duration;

/// S-10: a failed write tool (`PostToolUseFailure`, disk unchanged) must NOT
/// pollute `writers`/`seen`/`last_files` or trigger landing.
#[test]
fn s10_failed_write_tool_does_not_pollute_state() {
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
