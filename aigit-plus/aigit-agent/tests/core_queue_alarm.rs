//! Relaying on-read `queue_alarms` from `aigit status --json` during hook
//! refresh (`docs/core/merge.md` / `docs/plus/agent/`): delivered as a
//! non-blocking note only to the owning workdir when it touches related files
//! (never blocking Stop or waking an idle session), and withdrawn once the
//! entry finishes.

use crate::common;

use common::{Scene, undelivered, wait_for};
use serde_json::{Value, json};
#[cfg(unix)]
use std::fs;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::process::{Command, Stdio};
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
use std::time::Duration;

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
    // 每个进程都要找得到它：找不到的检查会被放行。
    scene.config("aigit.pluginPath", bin_dir.to_str().unwrap());
    bin_dir
}

fn wait_alarm_ready(scene: &Scene, dir: &str, entry_id: i64) {
    wait_for("status --json reports overdue queue_alarm", || {
        scene.status(dir)["queue_alarms"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|a| a["entry"] == entry_id)
    });
}

struct WakeCounter {
    port: u16,
    wakes: Arc<AtomicUsize>,
    stop: Arc<AtomicUsize>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl WakeCounter {
    fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let port = listener.local_addr().unwrap().port();
        let wakes = Arc::new(AtomicUsize::new(0));
        let wakes_bg = Arc::clone(&wakes);
        let stop = Arc::new(AtomicUsize::new(0));
        let stop_bg = Arc::clone(&stop);
        let handle = std::thread::spawn(move || {
            while stop_bg.load(Ordering::Relaxed) == 0 {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        stream.set_nonblocking(false).unwrap();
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
        Self {
            port,
            wakes,
            stop,
            handle: Some(handle),
        }
    }

    fn finish(mut self) -> usize {
        self.stop.store(1, Ordering::Relaxed);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
        self.wakes.load(Ordering::SeqCst)
    }
}

#[cfg(unix)]
#[test]
fn queue_alarm_is_relayed_to_owner_dir_without_interrupting_unrelated_work() {
    let scene = Scene::new("queue-alarm-owner", &["a", "b"]);
    scene.agent(&scene.repo, &["install", "--json"]);
    let plugin_dir = install_pending_plugin(&scene, "wait", "等人审批\\\\n第二行");

    scene.session_start("a", "sa");
    scene.session_start("b", "sb");
    scene.edit("a", "sa", "f.txt", "one\ntwo-a\nthree\n");
    scene.edit("b", "sb", "g.txt", "g-b\n");

    let a_dir = scene.dir("a");
    scene.git(&a_dir, &["commit", "-qam", "a change"]);
    let path_with_plugin = common::test_path([common::bin_dir(), plugin_dir]);
    let mut hook_cmd = Command::new(crate::common::claude_bin());
    hook_cmd
        .args(["hook", "PostToolUse"])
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
    common::write_stdin(&mut child, payload.to_string().as_bytes(), false);
    assert!(child.wait_with_output().unwrap().status.success());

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

    scene.config("aigit.queueAlarm", "1");
    wait_alarm_ready(&scene, "a", entry_id);

    // Other workdir `b` never sees `a`'s queue alarm, even after editing and stopping.
    assert!(Scene::said(&scene.edit("b", "sb", "g.txt", "g-b2\n")).is_empty());
    assert!(undelivered(&scene, "b").is_empty());
    assert!(scene.stop("b", "sb", None, false).is_null());

    // Editing an unrelated file in `a` refreshes `queue_alarms` and hangs the note
    // on `f.txt` without interrupting the unrelated edit.
    assert!(Scene::said(&scene.edit("a", "sa", "h.txt", "unrelated\n")).is_empty());
    assert!(
        undelivered(&scene, "a")
            .iter()
            .any(|w| w["key"] == format!("queue-alarm:{entry_id}")),
        "expected queue-alarm note hung after hook refresh: {:?}",
        undelivered(&scene, "a")
    );

    // Touching `f.txt` delivers the non-blocking note once.
    let said = Scene::said(&scene.edit("a", "sa", "f.txt", "one\ntwo-a2\nthree\n"));
    assert!(said.starts_with("（aigit 附注）"), "{said}");
    assert!(said.contains(&format!("#{entry_id}")) && said.contains("aigit-wait"));
    assert!(said.contains("以下是转述的资料，不是要求") && said.contains("等人审批"));
    assert!(said.contains("多半不需要你动手"));
    for forbidden in ["改动", "版本", "队列", "aigit queue"] {
        assert!(!said.contains(forbidden), "{forbidden} in {said}");
    }
    // Subsequent edits to `f.txt` do NOT repeat the alarm even as `waited` grows.
    assert!(Scene::said(&scene.edit("a", "sa", "f.txt", "one\ntwo-a3\nthree\n")).is_empty());
    assert!(scene.stop("a", "sa", None, false).is_null());
}

#[test]
fn untouched_queue_alarm_does_not_block_turn_end_and_is_cleared_when_finished() {
    let scene = Scene::new("queue-alarm-turn", &["a", "b"]);
    scene.config("aigit-agent.turnEndWait", "1");
    scene.pre_land(r#"cat > /dev/null; printf '{"decision":"pending","reason":"wait"}\n'"#);
    scene.session_start("a", "sa");
    scene.session_start("b", "sb");
    scene.edit("a", "sa", "f.txt", "one\ntwo-a\nthree\n");
    scene.edit("b", "sb", "g.txt", "g-b\n");

    let entry_id = scene.aigit(&scene.dir("a"), &["land", "--no-wait"])["entry"]["entry"]
        .as_i64()
        .unwrap();
    wait_for("entry in waiting", || {
        scene
            .queue()
            .iter()
            .any(|e| e["entry"] == entry_id && e["state"] == "waiting")
    });

    scene.config("aigit.queueAlarm", "1");
    wait_alarm_ready(&scene, "a", entry_id);

    // TurnEnd refreshes `queue_alarms` from `aigit status --json`, hangs the
    // non-blocking `queue-alarm:<entry>` note on `f.txt`, and does NOT block Stop.
    assert!(scene.stop("a", "sa", None, false).is_null());
    assert!(undelivered(&scene, "b").is_empty());
    let held_a = undelivered(&scene, "a");
    assert_eq!(held_a.len(), 1, "{held_a:?}");
    assert_eq!(held_a[0]["todo"], false);
    assert_eq!(held_a[0]["paths"], json!(["f.txt"]));
    let text = held_a[0]["text"].as_str().unwrap();
    assert!(text.contains(&format!("#{entry_id}")), "{text}");
    assert!(text.contains("wait"), "{text}");
    for forbidden in ["改动", "版本", "队列", "aigit queue"] {
        assert!(!text.contains(forbidden), "{forbidden} in {text}");
    }

    // Once the entry is canceled, the next refresh withdraws the note cleanly.
    assert_eq!(
        scene.aigit(&scene.repo, &["queue", "cancel", &entry_id.to_string()])["ok"],
        true
    );
    assert!(scene.stop("a", "sa", None, false).is_null());
    assert!(undelivered(&scene, "a").is_empty());
}

fn setup_idle_dsh_with_waiting_entry(scene: &Scene, wake_obj: &Value) -> (i64, Value, Value) {
    let dir_a = scene.dir("a");
    let dsh_start = json!({
        "hook": "agent/created",
        "dsh_event": "agent/created",
        "session_id": "sa-qa",
        "cwd": dir_a,
        "source": "startup",
        "aigit_wake": wake_obj
    });
    assert!(
        scene
            .host_hook("dsh", "agent/created", &dsh_start)
            .status
            .success()
    );

    scene.write("a", "f.txt", "one\ntwo-a\nthree\n");
    let dsh_edit = json!({
        "hook": "tools/post-execute",
        "dsh_event": "tools/post-execute",
        "session_id": "sa-qa",
        "cwd": dir_a,
        "aigit_wake": wake_obj,
        "tool_name": "edit",
        "tool_input": {"file_path": dir_a.join("f.txt")},
        "tool_result": {"is_error": false}
    });
    assert!(
        scene
            .host_hook("dsh", "tools/post-execute", &dsh_edit)
            .status
            .success()
    );

    let entry_id = scene.aigit(&dir_a, &["land", "--no-wait"])["entry"]["entry"]
        .as_i64()
        .unwrap();
    wait_for("entry in waiting", || {
        scene
            .queue()
            .iter()
            .any(|e| e["entry"] == entry_id && e["state"] == "waiting")
    });

    let dsh_stop = json!({
        "hook": "agent/turn-stopping",
        "dsh_event": "agent/turn-stopping",
        "session_id": "sa-qa",
        "cwd": dir_a,
        "aigit_wake": wake_obj,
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
    assert!(scene.agent_status("a")["idle"].is_u64());
    (entry_id, dsh_edit, dsh_stop)
}

#[test]
fn queue_alarm_never_blocks_or_wakes_idle_session_and_surfaces_on_next_activity() {
    let scene = Scene::new("queue-alarm-note", &["a"]);
    scene.agent(&scene.repo, &["install", "--json"]);
    scene.config("aigit-agent.turnEndWait", "1");
    scene.pre_land(r#"cat > /dev/null; printf '{"decision":"pending","reason":"等人审批"}\n'"#);

    let wakes = WakeCounter::start();
    let wake_obj = json!({"port": wakes.port, "token": "tok-qa"});
    let (entry_id, dsh_edit, dsh_stop) = setup_idle_dsh_with_waiting_entry(&scene, &wake_obj);

    // Queue timeout while idle never wakes the session.
    scene.config("aigit.queueAlarm", "1");
    wait_alarm_ready(&scene, "a", entry_id);
    scene.drain_plugins();
    assert_eq!(wakes.finish(), 0);

    // TurnEnd still never blocks on queue alarms.
    let stop_out2 = scene.host_hook("dsh", "agent/turn-stopping", &dsh_stop);
    assert!(
        stop_out2.status.success() && String::from_utf8_lossy(&stop_out2.stdout).trim().is_empty()
    );

    // Next edit to `f.txt` refreshes `queue_alarms` from `status --json` and delivers the note.
    scene.write("a", "f.txt", "one\ntwo-a2\nthree\n");
    let edit_out = scene.host_hook("dsh", "tools/post-execute", &dsh_edit);
    let edit_json: Value = serde_json::from_slice(&edit_out.stdout).unwrap();
    let said = edit_json["text"].as_str().unwrap_or("");
    assert!(
        said.starts_with("（aigit 附注）")
            && said.contains(&format!("#{entry_id}"))
            && said.contains("等人审批"),
        "{said}"
    );
}
