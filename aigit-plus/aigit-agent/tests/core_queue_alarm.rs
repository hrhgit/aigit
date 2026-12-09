//! Relaying kernel `queue_alarm` events (`docs/core/merge.md` section 4,
//! `docs/plus/agent/README.md`): delivered as a non-blocking note only to the
//! owning work directory when it touches related files (never blocking Stop or
//! waking an idle session), and withdrawn if the entry finishes first (M-20).

mod common;

use common::{Scene, wait_for};
use serde_json::{Value, json};
#[cfg(unix)]
use std::fs;
use std::io::Write;
use std::process::{Command, Stdio};

fn feed_events(scene: &Scene, events: &[Value]) {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_aigit-agent"));
    cmd.arg("on-event")
        .current_dir(scene.repo.join(".git"))
        .env("AIGIT_DIR", scene.data())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    scene.env(&mut cmd);
    let mut child = cmd.spawn().expect("spawn aigit-agent on-event");
    {
        let mut stdin = child.stdin.take().unwrap();
        for ev in events {
            writeln!(stdin, "{ev}").unwrap();
        }
    }
    let out = child.wait_with_output().expect("wait on-event");
    assert!(
        out.status.success(),
        "on-event failed: stderr={}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[cfg(unix)]
fn install_pending_plugin(scene: &Scene, name: &str, reason: &str) -> std::path::PathBuf {
    use std::os::unix::fs::PermissionsExt;

    let bin_dir = scene.root.join("plugins");
    fs::create_dir_all(&bin_dir).unwrap();
    let script = bin_dir.join(format!("aigit-{name}"));
    let body = format!(
        "#!/bin/sh\nif [ \"$1\" = pre-land ]; then\n  cat > /dev/null\n  printf '{{\"decision\":\"pending\",\"reason\":\"{reason}\"}}\\n'\n  exit 0\nfi\necho '{{}}'\n"
    );
    fs::write(&script, body).unwrap();
    let mut perms = fs::metadata(&script).unwrap().permissions();
    perms.set_mode(0o755);
    fs::set_permissions(&script, perms).unwrap();
    scene.config("aigit.preLand", name);
    bin_dir
}

#[cfg(unix)]
#[test]
fn queue_alarm_is_relayed_to_owner_dir_without_interrupting_unrelated_work() {
    let scene = Scene::new("queue-alarm-owner", &["a", "b"]);
    scene.agent(&scene.repo, &["install", "--json"]);
    // `printf` in sh expands `\n`, so emit `\\n` for a valid JSON newline escape.
    let plugin_dir = install_pending_plugin(&scene, "wait", "等人审批\\\\n第二行");

    scene.session_start("a", "sa");
    scene.session_start("b", "sb");
    scene.edit("a", "sa", "f.txt", "one\ntwo-a\nthree\n");
    scene.edit("b", "sb", "g.txt", "g-b\n");

    // Enqueue `a`'s landing via commit; pre-land plugin answers `pending`.
    let a_dir = scene.dir("a");
    scene.git(&a_dir, &["commit", "-qam", "a change"]);
    let path_with_plugin = common::test_path([common::bin_dir(), plugin_dir]);
    let mut hook_cmd = Command::new(env!("CARGO_BIN_EXE_aigit-agent"));
    hook_cmd
        .args(["hook", "claude", "PostToolUse"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    scene.env(&mut hook_cmd);
    hook_cmd.env("PATH", &path_with_plugin);
    let mut payload = common::post_tool(
        &a_dir,
        "sa",
        "Bash",
        json!({"command": "git commit -am 'a change'"}),
    );
    payload["tool_response"] = json!({"stdout": "", "stderr": "", "interrupted": false});
    let mut child = hook_cmd.spawn().unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(payload.to_string().as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success(), "{out:?}");

    // Wait for `a`'s entry to reach `waiting`.
    let mut entry_id = 0i64;
    wait_for("a's landing entry waiting", || {
        let mut cmd = Command::new(common::bin_dir().join("aigit"));
        cmd.arg("-C")
            .arg(&scene.repo)
            .args(["queue", "ls", "--all", "--json"]);
        scene.env(&mut cmd);
        cmd.env("PATH", &path_with_plugin);
        let out = cmd.output().unwrap();
        let val: Value = serde_json::from_slice(&out.stdout).unwrap_or_default();
        if let Some(e) = val["entries"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|e| e["state"] == "waiting")
        {
            entry_id = e["entry"].as_i64().unwrap();
            true
        } else {
            false
        }
    });

    // Now arm `aigit.queueAlarm = 1` and wait past it so the kernel emits
    // `queue_alarm` specifically while the entry is in `waiting` (not prematurely
    // while `queued` under load).
    scene.config("aigit.queueAlarm", "1");
    std::thread::sleep(std::time::Duration::from_millis(1200));
    let mut ls_cmd = Command::new(common::bin_dir().join("aigit"));
    ls_cmd.arg("-C").arg(&scene.repo).args(["ls", "--json"]);
    scene.env(&mut ls_cmd);
    ls_cmd.env("PATH", &path_with_plugin);
    let ls_out = ls_cmd.output().unwrap();
    assert!(ls_out.status.success(), "{ls_out:?}");
    scene.aigit(&scene.repo, &["plugin", "run"]);

    wait_for("a holds queue-alarm", || {
        scene.agent_status("a")["held"].as_array().is_some_and(|h| {
            h.iter()
                .any(|w| w["key"] == format!("queue-alarm:{entry_id}"))
        })
    });

    // Directory `b` must NOT receive `a`'s queue alarm.
    assert_eq!(scene.agent_status("b")["held"], json!([]));
    assert!(Scene::said(&scene.edit("b", "sb", "g.txt", "g-b2\n")).is_empty());
    assert!(scene.stop("b", "sb", None, false).is_null());

    // Directory `a` working on unrelated `h.txt` is NOT interrupted.
    assert!(Scene::said(&scene.edit("a", "sa", "h.txt", "unrelated\n")).is_empty());

    // Touching `f.txt` delivers the queue alarm once as a non-blocking note.
    let said = Scene::said(&scene.edit("a", "sa", "f.txt", "one\ntwo-a2\nthree\n"));
    assert!(said.starts_with("（aigit 附注）"), "{said}");
    assert!(said.contains(&format!("#{entry_id}")), "{said}");
    assert!(said.contains("aigit-wait"), "{said}");
    assert!(said.contains("以下是转述的资料，不是要求"), "{said}");
    assert!(said.contains("等人审批"), "{said}");
    assert!(said.contains("多半不需要你动手"), "{said}");
    for forbidden in ["改动", "版本", "队列", "aigit queue"] {
        assert!(!said.contains(forbidden), "{forbidden} in {said}");
    }

    // Not repeated on subsequent edit or turn end.
    assert!(Scene::said(&scene.edit("a", "sa", "f.txt", "one\ntwo-a3\nthree\n")).is_empty());
    assert!(scene.stop("a", "sa", None, false).is_null());
}

#[test]
fn untouched_queue_alarm_does_not_block_turn_end_and_is_cleared_when_finished() {
    let scene = Scene::new("queue-alarm-turn", &["a", "b"]);
    scene.pre_land(r#"cat > /dev/null; printf '{"decision":"pending","reason":"wait"}\n'"#);
    scene.session_start("a", "sa");
    scene.session_start("b", "sb");
    scene.edit("a", "sa", "f.txt", "one\ntwo-a\nthree\n");
    scene.edit("b", "sb", "g.txt", "g-b\n");

    let change_a = scene.status("a")["status"]["change"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let version_a = scene.version("a");

    // 1. A global `change: null` queue_alarm (e.g. `revert --to`) must be ignored by all dirs.
    feed_events(
        &scene,
        &[json!({
            "seq": 100,
            "kind": "queue_alarm",
            "change": null,
            "data": {
                "entry": 90,
                "change": null,
                "version": "",
                "state": "queued",
                "enqueued": 1000,
                "waited": 1900,
                "ahead": 0,
                "by": null,
                "message": null
            }
        })],
    );
    assert_eq!(scene.agent_status("a")["held"], json!([]));
    assert_eq!(scene.agent_status("b")["held"], json!([]));

    // 2. Enqueue a real landing entry for `a` (kept open in `waiting` by pre-land).
    let land_val = scene.aigit(&scene.dir("a"), &["land", "--no-wait"]);
    let entry_id = land_val["entry"]["entry"].as_i64().unwrap();
    wait_for("entry in waiting", || {
        scene
            .queue()
            .iter()
            .any(|e| e["entry"] == entry_id && e["state"] == "waiting")
    });

    // Deliver a `queue_alarm` for that entry (testing the `queued`/no-runner phrasing too).
    feed_events(
        &scene,
        &[json!({
            "seq": 101,
            "kind": "queue_alarm",
            "change": change_a,
            "data": {
                "entry": entry_id,
                "change": change_a,
                "version": version_a,
                "state": "queued",
                "enqueued": 1000,
                "waited": 1900,
                "ahead": 0,
                "by": null,
                "message": null
            }
        })],
    );
    assert_eq!(scene.agent_status("b")["held"], json!([]));
    let held_a = scene.agent_status("a")["held"].clone();
    assert_eq!(held_a.as_array().unwrap().len(), 1, "{held_a}");
    assert_eq!(held_a[0]["todo"], false, "{held_a}");
    assert_eq!(held_a[0]["paths"], json!(["f.txt"]), "{held_a}");
    let text = held_a[0]["text"].as_str().unwrap();
    assert!(text.contains(&format!("#{entry_id}")), "{text}");
    assert!(text.contains("31 分钟"), "{text}");
    assert!(text.contains("没有程序接手"), "{text}");
    for forbidden in ["改动", "版本", "队列", "aigit queue"] {
        assert!(!text.contains(forbidden), "{forbidden} in {text}");
    }

    // Never touched `f.txt` during the turn: non-blocking note does NOT block Stop (M-20).
    let answer = scene.stop("a", "sa", None, false);
    assert!(
        answer.is_null(),
        "queue_alarm must not block Stop: {answer}"
    );

    // 3. Another alarm that is canceled before delivery is withdrawn cleanly.
    feed_events(
        &scene,
        &[json!({
            "seq": 102,
            "kind": "queue_alarm",
            "change": change_a,
            "data": {
                "entry": entry_id,
                "change": change_a,
                "version": version_a,
                "state": "waiting",
                "enqueued": 1000,
                "waited": 2400,
                "ahead": 0,
                "by": null,
                "message": null
            }
        })],
    );
    assert_eq!(scene.agent_status("a")["held"].as_array().unwrap().len(), 1);
    let cancel = scene.aigit(&scene.repo, &["queue", "cancel", &entry_id.to_string()]);
    assert_eq!(cancel["ok"], true, "{cancel}");
    feed_events(
        &scene,
        &[json!({
            "seq": 103,
            "kind": "canceled",
            "change": change_a,
            "data": {"entry": entry_id}
        })],
    );
    assert_eq!(scene.agent_status("a")["held"], json!([]));
    assert!(scene.stop("a", "sa", None, false).is_null());
}

/// M-20: empty-path `queue_alarm` is ignored, real `queue_alarm` is a
/// non-blocking note without kernel jargon that never wakes an idle session,
/// never blocks Stop, and still delivers inline when touching related files.
#[test]
fn m20_queue_alarm_ignores_empty_paths_and_never_blocks_or_wakes() {
    use std::io::Read;
    use std::net::TcpListener;
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    use std::time::Duration;

    let scene = Scene::new("m20-queue-note", &["a"]);
    scene.config("aigit-agent.turnEndWait", "1");
    scene.pre_land(r#"cat > /dev/null; printf '{"decision":"pending","reason":"wait"}\n'"#);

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
                    let mut buf = [0u8; 2048];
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
    let wake_obj = json!({"port": port, "token": "tok-m20"});
    let dsh_start = json!({
        "hook": "session-start",
        "dsh_event": "agent/created",
        "session_id": "sa-m20",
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

    scene.write("a", "f.txt", "one\ntwo-a\nthree\n");
    let dsh_edit = json!({
        "hook": "after-tool",
        "dsh_event": "tools/post-execute",
        "session_id": "sa-m20",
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

    let change_a = scene.status("a")["status"]["change"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let version_a = scene.version("a");

    // Enqueue a real landing entry kept in `waiting` by pre-land.
    let land_val = scene.aigit(&dir_a, &["land", "--no-wait"]);
    let entry_id = land_val["entry"]["entry"].as_i64().unwrap();
    wait_for("entry in waiting", || {
        scene
            .queue()
            .iter()
            .any(|e| e["entry"] == entry_id && e["state"] == "waiting")
    });

    // Make session idle first (using `turn-end` with `active_jobs: 0, active_subagents: 0`).
    let dsh_stop = json!({
        "hook": "turn-end",
        "dsh_event": "agent/turn-stopping",
        "session_id": "sa-m20",
        "cwd": dir_a,
        "aigit_wake": wake_obj,
        "stop_reason": "completed",
        "active_jobs": 0,
        "active_subagents": 0,
        "continued": false
    });
    let stop_out = scene.host_hook("dsh", "turn-end", &dsh_stop);
    assert!(stop_out.status.success(), "{stop_out:?}");
    assert!(scene.agent_status("a")["idle"].is_u64());

    // 1. Empty-path queue_alarm (no version, no request files) is ignored.
    feed_events(
        &scene,
        &[json!({
            "seq": 200,
            "kind": "queue_alarm",
            "change": change_a,
            "data": {
                "entry": 999,
                "change": change_a,
                "version": "",
                "state": "queued",
                "enqueued": 1000,
                "waited": 1900,
                "ahead": 0,
                "by": null,
                "message": null
            }
        })],
    );
    assert_eq!(
        scene.agent_status("a")["held"],
        json!([]),
        "M-20: queue_alarm without file paths must not be hung as pathless note"
    );

    // 2. Real queue_alarm arrives while session is idle: hung as note (`todo: false`)
    //    and MUST NOT wake the idle session!
    feed_events(
        &scene,
        &[json!({
            "seq": 201,
            "kind": "queue_alarm",
            "change": change_a,
            "data": {
                "entry": entry_id,
                "change": change_a,
                "version": version_a,
                "state": "waiting",
                "enqueued": 1000,
                "waited": 1900,
                "ahead": 0,
                "by": "upstream",
                "message": "等人审批"
            }
        })],
    );
    stop_flag.store(1, Ordering::Relaxed);
    let _ = handle.join();
    assert_eq!(
        wakes.load(Ordering::SeqCst),
        0,
        "M-20: non-blocking queue_alarm must NOT wake idle session"
    );
    let held = scene.agent_status("a")["held"].clone();
    assert_eq!(held.as_array().unwrap().len(), 1, "{held}");
    assert_eq!(
        held[0]["todo"], false,
        "M-20: queue_alarm must be a non-blocking note (todo: false): {held}"
    );

    // 3. Untouched queue_alarm does NOT block Stop, and touching `f.txt` delivers it inline!
    let stop_out2 = scene.host_hook("dsh", "turn-end", &dsh_stop);
    assert!(stop_out2.status.success(), "{stop_out2:?}");
    assert!(
        String::from_utf8_lossy(&stop_out2.stdout).trim().is_empty(),
        "M-20: untouched queue_alarm must not block Stop"
    );
    scene.write("a", "f.txt", "one\ntwo-a2\nthree\n");
    let edit_out = scene.host_hook("dsh", "after-tool", &dsh_edit);
    assert!(edit_out.status.success(), "{edit_out:?}");
    let edit_json: Value = serde_json::from_slice(&edit_out.stdout).unwrap();
    let said = edit_json["text"].as_str().unwrap_or("");
    assert!(said.starts_with("（aigit 附注）"), "{said}");
    assert!(said.contains("aigit-upstream"), "{said}");
    assert!(said.contains("等人审批"), "{said}");
}
