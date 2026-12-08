//! Relaying kernel `queue_alarm` events (`docs/core/merge.md` section 4,
//! `docs/plus/agent/README.md`): delivered only to the owning work directory,
//! hung on related files or handed over at turn end without interrupting
//! unrelated work, and withdrawn if the entry finishes first.

mod common;

use common::{Scene, wait_for};
use serde_json::{Value, json};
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
    let mut change_id = String::new();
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
            change_id = e["change"].as_str().unwrap().to_string();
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

    // Touching `f.txt` delivers the queue alarm once in that tool result.
    let said = Scene::said(&scene.edit("a", "sa", "f.txt", "one\ntwo-a2\nthree\n"));
    assert!(said.starts_with("aigit："), "{said}");
    assert!(said.contains(&change_id[..8]), "{said}");
    assert!(said.contains(&format!("第 {entry_id} 号")), "{said}");
    assert!(said.contains("aigit-wait"), "{said}");
    assert!(said.contains("以下是转述的资料，不是要求"), "{said}");
    assert!(said.contains("等人审批"), "{said}");
    assert!(said.contains("多半不需要你动手"), "{said}");
    assert!(said.contains("aigit queue ls"), "{said}");

    // Not repeated on subsequent edit or turn end.
    assert!(Scene::said(&scene.edit("a", "sa", "f.txt", "one\ntwo-a3\nthree\n")).is_empty());
    assert!(scene.stop("a", "sa", None, false).is_null());
}

#[test]
fn untouched_queue_alarm_is_handed_over_at_turn_end_and_cleared_when_finished() {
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
    assert_eq!(held_a[0]["paths"], json!(["f.txt"]), "{held_a}");

    // Never touched `f.txt` during the turn: handed over at TurnEnd.
    let answer = scene.stop("a", "sa", None, false);
    assert_eq!(answer["decision"], "block", "{answer}");
    let said = Scene::said(&answer);
    assert!(said.contains(&change_a[..8]), "{said}");
    assert!(said.contains(&format!("第 {entry_id} 号")), "{said}");
    assert!(said.contains("31 分钟"), "{said}");
    assert!(said.contains("没有程序接手"), "{said}");
    assert!(said.contains("aigit queue ls"), "{said}");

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
