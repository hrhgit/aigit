//! Concurrency regressions for `turn_wait::wait_for_landing`: post-wait
//! `aigit status` and fallback rejection git-diff run outside the directory
//! state lock, allowing concurrent same-directory commands while discarding
//! stale snapshots that race with session switches, edits, `on-event`, or `tell`.

#![cfg(unix)]

use crate::common;

use common::{Scene, base, bin_dir, tell, wait_for, write_exec, write_stdin};
use serde_json::{Value, json};
use std::fs;
use std::io::{Read, Write};
use std::net::{Shutdown, TcpListener};
use std::path::Path;
use std::process::{Child, Command, Output, Stdio};
use std::time::Duration;

const STATUS_BARRIER: &str = r#"#!/usr/bin/env python3
import os, pathlib, socket, subprocess, sys

real = os.environ.pop("REAL_AIGIT")
root = pathlib.Path(os.environ["BARRIER_DIR"])
port = int(os.environ["BARRIER_PORT"])
args = sys.argv[1:]
wait_seen = root / "wait-seen"
paused = root / "status-paused"
calls = root / "status-calls"

if args[:2] == ["queue", "wait"]:
    res = subprocess.run([real, *args], stdout=subprocess.PIPE, stderr=subprocess.PIPE)
    wait_seen.touch()
    sys.stdout.buffer.write(res.stdout)
    sys.stderr.buffer.write(res.stderr)
    sys.exit(res.returncode)

if args[:1] == ["status"] and wait_seen.exists():
    with calls.open("a") as f:
        f.write("status\n")
    res = subprocess.run([real, *args], stdout=subprocess.PIPE, stderr=subprocess.PIPE)
    if not paused.exists():
        paused.touch()
        with socket.create_connection(("127.0.0.1", port), timeout=10) as s:
            s.sendall(b"ready\n")
            s.shutdown(socket.SHUT_WR)
            while s.recv(64):
                pass
    sys.stdout.buffer.write(res.stdout)
    sys.stderr.buffer.write(res.stderr)
    sys.exit(res.returncode)

os.execv(real, [real] + args)
"#;

fn start_stop_with_status_barrier(scene: &Scene, session: &str, port: u16) -> Child {
    let wrapper = scene.root.join("status-barrier");
    write_exec(&wrapper, STATUS_BARRIER);
    let mut event = base(&scene.dir("a"), session, "Stop");
    event["stop_hook_active"] = json!(false);
    event["background_tasks"] = json!([]);
    let mut cmd = Command::new(common::claude_bin());
    scene.env(&mut cmd);
    cmd.args(["hook", "Stop"])
        .current_dir(scene.dir("a"))
        .env("AIGIT_EXE", wrapper)
        .env("REAL_AIGIT", bin_dir().join("aigit"))
        .env("BARRIER_DIR", &scene.root)
        .env("BARRIER_PORT", port.to_string())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = cmd.spawn().unwrap();
    write_stdin(&mut child, event.to_string().as_bytes(), false);
    child
}

fn status_calls(root: &Path) -> usize {
    fs::read_to_string(root.join("status-calls"))
        .unwrap_or_default()
        .lines()
        .count()
}

fn enqueue_pending_wait(scene: &Scene) {
    let enq = scene.aigit_quiet(&scene.dir("a"), &["land", "--no-wait"]);
    assert_eq!(enq["ok"], true, "{enq}");
}

fn wait_for_barrier(listener: &TcpListener) -> std::net::TcpStream {
    listener
        .set_nonblocking(false)
        .expect("blocking tcp accept");
    let (mut stream, _) = listener.accept().expect("accept status barrier connection");
    let _ = stream.set_read_timeout(Some(Duration::from_secs(10)));
    let mut ready = Vec::new();
    stream.read_to_end(&mut ready).expect("read ready signal");
    assert_eq!(ready, b"ready\n");
    stream
}

fn release_barrier(mut stream: std::net::TcpStream) {
    let _ = stream.write_all(b"go\n");
    let _ = stream.shutdown(Shutdown::Write);
    drop(stream);
}

fn run_plugins(scene: &Scene) {
    wait_for("aigit plugin run finishes", || {
        let out = scene.aigit(&scene.repo, &["plugin", "run"]);
        out["running"] == false
    });
}

fn assert_ok_stop(out: &Output) -> Value {
    assert!(out.status.success(), "{out:?}");
    serde_json::from_slice(&out.stdout).unwrap_or_default()
}

/// While `wait_for_landing` runs post-wait `aigit status` (and git diff fallback
/// without `detail.paths`), the directory state lock is released so a concurrent
/// `tell` succeeds immediately; `wait_for_landing` retries on guard mismatch and
/// preserves both the concurrent `tell` todo and the settled rejection.
#[test]
fn post_wait_status_releases_lock_for_concurrent_tell_and_retains_note() {
    let scene = Scene::new("wait-lock-tell", &["a"]);
    scene.pre_land("echo 'plain rejection without paths' >&2; exit 1");
    scene.session_start("a", "s1");
    scene.edit("a", "s1", "src/lib.rs", "pub fn broken() {}\n");
    enqueue_pending_wait(&scene);

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let child = start_stop_with_status_barrier(&scene, "s1", port);
    let stream = wait_for_barrier(&listener);

    // Concurrent `tell` on the same directory must not block on the directory lock.
    let told = tell(
        &scene,
        "a",
        &[
            "--key",
            "during-status",
            "--todo",
            "--to",
            "s1",
            "--text",
            "arrived during post-wait status",
        ],
    );
    assert_eq!(told["ok"], true, "{told}");

    release_barrier(stream);
    let out = child.wait_with_output().unwrap();
    let reply = assert_ok_stop(&out);
    let said = Scene::said(&reply);
    assert!(said.contains("plain rejection without paths"), "{reply}");
    assert!(said.contains("arrived during post-wait status"), "{reply}");
    assert_eq!(status_calls(&scene.root), 1);

    let state = scene.state("a");
    let land_failed = state["inbox"]["notes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|n| {
            n["key"]
                .as_str()
                .is_some_and(|k| k.starts_with("land-failed:"))
        })
        .expect("land-failed note persisted");
    assert_eq!(land_failed["paths"], json!(["src/lib.rs"]));
}

/// A stale pre-race `aigit status` snapshot captured before a concurrent new
/// session starts and publishes `v2` must be discarded and must never overwrite
/// the new session, new version, or hang the old `v1` rejection.
#[test]
fn stale_post_wait_status_does_not_overwrite_new_session_and_new_version() {
    let scene = Scene::new("wait-lock-new-session-v2", &["a"]);
    scene.pre_land("echo 'old v1 denied' >&2; exit 1");
    scene.session_start("a", "s1");
    scene.edit("a", "s1", "src/lib.rs", "pub fn v1_bad() {}\n");
    let v1 = scene.version("a");
    enqueue_pending_wait(&scene);

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let child = start_stop_with_status_barrier(&scene, "s1", port);
    let stream = wait_for_barrier(&listener);

    // While s1 holds the pre-race v1 rejection snapshot outside the lock,
    // s2 starts and edits src/lib.rs to publish v2.
    scene.session_end("a", "s1");
    scene.session_start("a", "s2");
    scene.edit("a", "s2", "src/lib.rs", "pub fn v2_clean() {}\n");
    let v2 = scene.version("a");
    assert_ne!(v2, v1);

    release_barrier(stream);
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success(), "{out:?}");
    assert!(out.stdout.is_empty() && out.stderr.is_empty(), "{out:?}");
    assert_eq!(status_calls(&scene.root), 1);

    let st = scene.state("a");
    assert_eq!(st["session"]["id"], "s2", "{st}");
    assert_eq!(st["repo"]["version"], v2, "{st}");
    assert_eq!(scene.agent_status("a")["held"], json!([]));
}

/// S-12 race during post-wait `aigit status`: when `s2` starts (on the same
/// change and version) while `s1` is inside its unlocked post-wait status fetch,
/// `s1` discards the pre-race snapshot, retries after `s2`, preserves
/// `land-env:<entry>` with prefetched files for `s2`, prints no old-turn stderr
/// warning, and leaves `s2`'s session state intact.
#[test]
fn stale_post_wait_status_preserves_land_env_when_new_session_starts_during_status() {
    let scene = Scene::new("wait-lock-s12-status", &["a"]);
    scene.pre_land(r#"echo '{"decision":"deny","infra":true,"reason":"broken hook"}'"#);
    scene.session_start("a", "s1");
    scene.edit("a", "s1", "src/lib.rs", "pub fn needs_land() {}\n");
    enqueue_pending_wait(&scene);

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let child = start_stop_with_status_barrier(&scene, "s1", port);
    let stream = wait_for_barrier(&listener);

    scene.session_end("a", "s1");
    scene.session_start("a", "s2");

    release_barrier(stream);
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success(), "{out:?}");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(!stderr.contains("落地因环境故障被拒"), "{stderr}");
    assert_eq!(status_calls(&scene.root), 1);

    let state = scene.state("a");
    assert_eq!(state["session"]["id"], "s2", "{state}");
    let status = scene.agent_status("a");
    let land_env = status["held"]
        .as_array()
        .unwrap()
        .iter()
        .find(|w| {
            w["key"]
                .as_str()
                .is_some_and(|k| k.starts_with("land-env:"))
        })
        .expect("land-env note must be preserved for s2");
    assert_eq!(land_env["paths"], json!(["src/lib.rs"]));
}

/// A stale pre-race `aigit status` snapshot captured before a concurrent
/// `on-event` advances `main` and records a main conflict must be discarded and
/// retried so `repo.main` and `repo.main_conflict` never regress.
#[test]
fn stale_post_wait_status_does_not_overwrite_concurrent_on_event_main_and_conflict() {
    let scene = Scene::new("wait-lock-on-event", &["a", "b"]);
    scene.agent(&scene.repo, &["install", "--json"]);
    scene.config("aigit-agent.wake", "false");
    let allow_b = scene.root.join("allow-b");
    scene.pre_land(&format!(
        "if [ -e '{}' ]; then exit 0; fi\necho 'deny a' >&2; exit 1",
        allow_b.display()
    ));

    scene.session_start("a", "sa");
    scene.edit("a", "sa", "f.txt", "a line one\ntwo\nthree\n");
    enqueue_pending_wait(&scene);

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let child = start_stop_with_status_barrier(&scene, "sa", port);
    let stream = wait_for_barrier(&listener);

    // While `a`'s Stop holds the pre-race snapshot (old main, no main conflict),
    // `b` lands a conflicting edit on `f.txt` and `on-event` updates `a`'s state.
    fs::write(&allow_b, "").unwrap();
    scene.write("b", "f.txt", "b line one\ntwo\nthree\n");
    let land_b = scene.aigit(&scene.dir("b"), &["land"]);
    assert_eq!(land_b["ok"], true, "{land_b}");
    let main_after_b = scene.git(&scene.repo, &["rev-parse", "refs/aigit/main"]);
    run_plugins(&scene);
    assert_eq!(scene.state("a")["repo"]["main"], main_after_b);
    assert_eq!(
        scene.state("a")["repo"]["main_conflict"]["paths"],
        json!(["f.txt"])
    );

    release_barrier(stream);
    let out = child.wait_with_output().unwrap();
    let _ = assert_ok_stop(&out);
    assert_eq!(status_calls(&scene.root), 1);

    let state_a = scene.state("a");
    assert_eq!(state_a["repo"]["main"], main_after_b, "{state_a}");
    assert_eq!(
        state_a["repo"]["main_conflict"]["paths"],
        json!(["f.txt"]),
        "stale post-wait snapshot must not erase on-event main conflict: {state_a}"
    );
}
