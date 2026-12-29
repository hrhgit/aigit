//! Pause the actual SessionEnd status response after the CLI has read the center.

#![cfg(unix)]

use crate::common;

use aigit_plugin_kit::{fsutil::try_lock_exclusive_checked, platform::file_stamp};
use common::{
    Scene, WAIT_LIMIT, base, bin_dir, hold_keys, hook_command, tell, wait_for_ok, write_exec,
    write_stdin,
};
use serde_json::{Value, json};
use std::io::Write;
use std::net::TcpListener;
use std::process::Stdio;

const STATUS_BARRIER: &str = r#"#!/usr/bin/env python3
import os, socket, subprocess, sys

real = os.environ.pop('REAL_AIGIT')
args = sys.argv[1:]
if args[:1] != ['status']:
    os.execv(real, [real, *args])
out = subprocess.run([real, *args], stdout=subprocess.PIPE, check=True)
with socket.create_connection(('127.0.0.1', int(os.environ['BARRIER_PORT'])), timeout=120) as s:
    action = s.recv(1)
if action == b'F':
    print('{"ok":false,"error":"io","message":"status unavailable"}')
    sys.exit(1)
assert action == b'G'
sys.stdout.buffer.write(out.stdout)
"#;

fn during_status<T>(scene: &Scene, fail: bool, while_paused: impl FnOnce() -> T) -> T {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let wrapper = scene.root.join("status-barrier");
    write_exec(&wrapper, STATUS_BARRIER);
    let mut event = base(&scene.dir("a"), "s1", "SessionEnd");
    event["reason"] = json!("exit");
    let mut cmd = hook_command("claude", "SessionEnd");
    scene.env(&mut cmd);
    let mut child = cmd
        .current_dir(scene.dir("a"))
        .env("AIGIT_EXE", wrapper)
        .env("REAL_AIGIT", bin_dir().join("aigit"))
        .env(
            "BARRIER_PORT",
            listener.local_addr().unwrap().port().to_string(),
        )
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    write_stdin(&mut child, event.to_string().as_bytes(), false);
    let (mut stream, _) = wait_for_ok("SessionEnd status response ready", || {
        assert!(
            child.try_wait().unwrap().is_none(),
            "SessionEnd exited early"
        );
        listener.accept()
    });
    drop(listener);
    let path = scene.state_file("a");
    let available = try_lock_exclusive_checked(&path.with_extension("lock"))
        .unwrap()
        .is_some();
    let result = available.then(while_paused);
    stream.write_all(if fail { b"F" } else { b"G" }).unwrap();
    let out = aigit_plugin_kit::testing::wait_child_output("SessionEnd", child, WAIT_LIMIT);
    let result = result.expect("SessionEnd held the directory lock across status");
    assert!(out.status.success() && out.stdout.is_empty(), "{out:?}");
    let stderr = String::from_utf8_lossy(&out.stderr);
    if fail {
        assert!(
            stderr.contains("会话结束时读取撤回记录失败：status unavailable"),
            "{stderr}"
        );
    } else {
        assert!(stderr.is_empty(), "{stderr}");
    }
    result
}

fn read_and_hold(scene: &Scene) -> Value {
    scene.read_file("a", "s1", "f.txt");
    scene.pre_bash("a", "s1", "tool", "echo old");
    assert_eq!(hold_keys(scene, "a").len(), 1);
    assert!(scene.state_file("a").with_extension("seen.json").exists());
    scene.state("a")["session"].clone()
}

fn assert_closed(scene: &Scene, before: &Value) {
    let state = scene.state("a");
    let ended = &state["session"];
    assert!(ended["ended"].is_u64(), "{state}");
    assert_eq!(ended["id"], "s1");
    for key in ["session_gen", "hook_seq"] {
        assert_eq!(ended[key], before[key].as_u64().unwrap() + 1, "{state}");
    }
    assert!(ended["binding"].is_null() && ended["holds"].is_null());
    assert!(hold_keys(scene, "a").is_empty());
    assert!(!scene.state_file("a").with_extension("seen.json").exists());
}

#[test]
fn session_end_persists_close_before_status_and_settles_revert_as_note() {
    let scene = Scene::new("end-lock-revert", &["a"]);
    scene.session_start("a", "s1");
    let dir = scene.dir("a");
    scene.write("a", "f.txt", "land this\n");
    let landed = scene.aigit_quiet(&dir, &["land", "-m", "L1"]);
    let commit = landed["entry"]["candidate"].as_str().unwrap();
    scene.aigit_quiet(&dir, &["sync"]);
    let before = read_and_hold(&scene);
    let revert = scene.aigit_quiet(&scene.repo, &["revert", commit, "-m", "undo-end"]);
    assert_eq!(revert["ok"], true, "{revert}");
    during_status(&scene, false, || {
        assert_closed(&scene, &before);
        assert_eq!(scene.state("a")["inbox"]["reverted_total"], 0);
    });
    assert_closed(&scene, &before);
    let state = scene.state("a");
    let notes = state["inbox"]["notes"].as_array().unwrap();
    let note = notes
        .iter()
        .find(|n| n["key"].as_str().unwrap().starts_with("reverted:"))
        .unwrap();
    assert_eq!(note["todo"], false, "{note}");
    assert_eq!(note["paths"], json!(["f.txt"]));
}

#[test]
fn status_failure_keeps_the_closed_session_and_reports_the_error() {
    let scene = Scene::new("end-lock-error", &["a"]);
    scene.session_start("a", "s1");
    let before = read_and_hold(&scene);
    during_status(&scene, true, || assert_closed(&scene, &before));
    assert_closed(&scene, &before);
}

fn race_with_end(next: Option<&str>) {
    let scene = Scene::new("end-lock-race", &["a"]);
    scene.session_start("a", "s1");
    let before = read_and_hold(&scene);
    let old_keys = hold_keys(&scene, "a");
    let path = scene.state_file("a");
    let (state, stamp, holds) =
        during_status(&scene, false, || {
            assert_closed(&scene, &before);
            let closed = scene.state("a")["session"].clone();
            if let Some(id) = next {
                scene.session_start("a", id);
                scene.edit("a", id, "g.txt", "new version\n");
                scene.pre_bash("a", id, "tool", "echo new");
            }
            let told = tell(
                &scene,
                "a",
                &[
                    "--todo", "--key", "late", "--to", "s1", "--text", "new task",
                ],
            );
            assert_eq!(told["waiting"], true, "{told}");
            let state = scene.state("a");
            assert!(
                state["inbox"]["notes"].as_array().unwrap().iter().any(|n| {
                    n["key"] == "late" && n["todo"] == true && n["text"] == "new task"
                })
            );
            let keys = hold_keys(&scene, "a");
            if let Some(id) = next {
                assert_eq!(state["session"]["id"], id);
                assert!(state["session"]["ended"].is_null());
                assert!(state["repo"]["version"].is_string());
                if id == "s1" {
                    assert_eq!(keys, old_keys);
                } else {
                    assert_eq!(keys.len(), 1);
                    assert_ne!(keys, old_keys);
                }
            } else {
                assert_eq!(state["session"], closed);
            }
            (state, file_stamp(&path).unwrap(), keys)
        });
    assert_eq!(scene.state("a"), state);
    assert_eq!(
        file_stamp(&path),
        Some(stamp),
        "late save after concurrent write"
    );
    assert_eq!(hold_keys(&scene, "a"), holds);
    if next.is_some() {
        assert!(path.with_extension("seen.json").exists());
    }
}

#[test]
fn late_status_leaves_new_session_version_todo_and_reused_hold_intact() {
    race_with_end(Some("s2"));
}

#[test]
fn late_status_leaves_same_name_restart_intact() {
    race_with_end(Some("s1"));
}

#[test]
fn concurrent_tell_during_session_end_preserves_both_tell_and_revert_note() {
    let scene = Scene::new("end-lock-tell", &["a"]);
    scene.session_start("a", "s1");
    let dir = scene.dir("a");
    scene.write("a", "f.txt", "land this\n");
    let landed = scene.aigit_quiet(&dir, &["land", "-m", "L1"]);
    let commit = landed["entry"]["candidate"].as_str().unwrap();
    scene.aigit_quiet(&dir, &["sync"]);
    let before = read_and_hold(&scene);
    let revert = scene.aigit_quiet(&scene.repo, &["revert", commit, "-m", "undo-tell"]);
    assert_eq!(revert["ok"], true, "{revert}");

    during_status(&scene, false, || {
        assert_closed(&scene, &before);
        let told = tell(
            &scene,
            "a",
            &[
                "--todo", "--key", "late", "--to", "s1", "--text", "new task",
            ],
        );
        assert_eq!(told["waiting"], true, "{told}");
    });
    assert_closed(&scene, &before);
    let state = scene.state("a");
    let notes = state["inbox"]["notes"].as_array().unwrap();
    assert!(
        notes
            .iter()
            .any(|n| n["key"] == "late" && n["todo"] == true && n["text"] == "new task"),
        "concurrent tell must be preserved: {notes:?}"
    );
    assert!(
        notes
            .iter()
            .any(|n| n["key"].as_str().unwrap().starts_with("reverted:") && n["todo"] == false),
        "X35 revert-as-note must still settle despite concurrent tell: {notes:?}"
    );
}
