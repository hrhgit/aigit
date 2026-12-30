//! Exercise the complete base -> adapter -> queue process tree.

use super::{
    FakeCodex, Scene, codex_session_start, codex_stop, hold_writer_lock, tell_with_fake_codex,
    transcript_under,
};
use crate::common::{base, write_exec};
use aigit_plugin_kit::platform;
use aigit_test_kit::wait_until;
use serde_json::json;
use std::{fs, time::Duration};

#[test]
fn stalled_queue_kills_descendants_and_leaves_one_todo_for_next_hook() {
    let scene = Scene::new("codex-wake-timeout", &["a"]);
    let fake = FakeCodex::in_scene(&scene);
    let home = scene.root.join("queue-home");
    let session = "thr-timeout";
    let _lock = hold_writer_lock(&home, session);
    codex_session_start(&scene, "a", session, &transcript_under(&home, session));
    assert!(codex_stop(&scene, "a", session, None).is_null());

    // Record both PIDs before blocking, so a timeout that only kills the
    // adapter (or just the queue command) is observable.
    write_exec(
        fake.bin_dir.join("codex"),
        r#"#!/bin/sh
[ "$1" = queue ] || exit 3
sleep 30 &
echo "$$ $!" >> "$CODEX_HOME/queue.pids"
wait
"#,
    );
    let args = [
        "--key",
        "pending",
        "--todo",
        "--to-responsible",
        "--text",
        "queue-timeout",
    ];
    let (code, told) = tell_with_fake_codex(&scene, &fake, "a", &args);
    assert_eq!(code, 0, "{told}");
    let pid_file = home.join("queue.pids");
    let calls = fs::read_to_string(&pid_file).unwrap();
    let pids: Vec<u32> = calls
        .split_whitespace()
        .map(|p| p.parse().unwrap())
        .collect();
    assert_eq!(pids.len(), 2, "{calls}");
    wait_until(
        "queue and descendant exited",
        Duration::from_secs(2),
        || pids.iter().all(|pid| !platform::is_process_alive(*pid)),
    );
    let st = scene.agent_status("a");
    assert_eq!(st["woken"]["ok"], false, "{st}");
    assert!(
        st["woken"]["why"].as_str().unwrap().contains("超时"),
        "{st}"
    );
    assert!(
        st["idle"].is_u64(),
        "unconfirmed wake keeps idle so newer todos can still wake: {st}"
    );
    assert_eq!(st["held"].as_array().unwrap().len(), 1, "{st}");
    assert_eq!(st["held"][0]["wake_unconfirmed"], true, "{st}");
    let (code, told) = tell_with_fake_codex(&scene, &fake, "a", &args);
    assert_eq!(code, 0, "{told}");
    assert_eq!(fs::read_to_string(pid_file).unwrap(), calls, "woke twice");
    let prompt = base(&scene.dir("a"), session, "UserPromptSubmit");
    let reply = scene.host_reply("codex", &prompt);
    assert!(Scene::said(&reply).contains("queue-timeout"), "{reply}");
    assert_eq!(scene.agent_status("a")["held"], json!([]));
    assert!(scene.host_reply("codex", &prompt).is_null());
}
