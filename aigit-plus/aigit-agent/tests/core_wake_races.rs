//! Concurrency, recovery, and cross-process regression tests for wake,
//! `tell`, `on-event`, `footprint`, and `timing`.

mod common;

use common::Scene;
use common::wake::{
    FakeAgy, agy_edit, agy_session_start, agy_stop, tell_cmd, wake_token_raw, write_agy_log,
};
#[cfg(unix)]
use serde_json::Value;
use serde_json::json;
use std::fs;
use std::io::{Read, Write};
use std::net::TcpListener;
#[cfg(unix)]
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::Duration;

/// Review #5: if a new session starts while `host.wake()` is blocked in flight
/// for an older session, the old wake completion must NOT mark the new
/// session's todo as finished or overwrite its `idle`/`woken`.
#[test]
fn session_switch_during_wake_does_not_swallow_new_session_todo() {
    let scene = Scene::new("wake-sess-switch", &["a"]);
    let (code, _) = wake_token_raw(&scene, &scene.repo, &[]);
    assert_eq!(code, 0);

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let (arrived_tx, arrived_rx) = mpsc::channel::<()>();
    let (release_tx, release_rx) = mpsc::channel::<()>();
    let server = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let _ = stream.set_read_timeout(Some(Duration::from_secs(3)));
        let mut buf = [0u8; 4096];
        let _ = stream.read(&mut buf);
        let _ = arrived_tx.send(());
        let _ = release_rx.recv_timeout(Duration::from_secs(5));
        let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n{}");
        let _ = stream.flush();
    });

    write_agy_log(&scene, "cli-20261207_120000.log", "sess-old", port);
    agy_session_start(&scene, "a", "sess-old");
    assert_eq!(agy_stop(&scene, "a", "sess-old", true, false), json!({}));

    let scene_ref = &scene;
    std::thread::scope(|s| {
        let waker = s.spawn(move || {
            tell_cmd(
                scene_ref,
                "a",
                &["--key", "shared-k", "--todo", "--text", "same text"],
            )
        });
        arrived_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("wake request for sess-old must arrive");

        // While sess-old's wake HTTP call is still in flight, a brand-new
        // session starts on this directory (carrying the same unsaid todo).
        agy_session_start(scene_ref, "a", "sess-new");
        let _ = release_tx.send(());
        let (c1, t1) = waker.join().unwrap();
        assert_eq!(c1, 0, "{t1}");
    });
    server.join().unwrap();

    let st = scene.agent_status("a");
    assert_eq!(st["session"], "sess-new", "{st}");
    assert!(
        st["woken"].is_null(),
        "old session wake outcome must not overwrite new session: {st}"
    );
    let held = st["held"].as_array().unwrap();
    assert_eq!(
        held.len(),
        1,
        "new session's todo must NOT be finished by old session's wake: {st}"
    );
    assert_eq!(held[0]["key"], "shared-k");
}

/// Review #17: a wake lock error after `tell` has durably saved its words must
/// not turn `tell` into `ok: false` / exit 1.
#[test]
fn tell_still_succeeds_when_wake_lock_fails() {
    let scene = Scene::new("tell-wake-err", &["a"]);
    let (code, token) = wake_token_raw(&scene, &scene.repo, &[]);
    assert_eq!(code, 0);
    let fake = FakeAgy::start(&token);
    write_agy_log(&scene, "cli-20261207_120000.log", "sess-werr", fake.port);
    agy_session_start(&scene, "a", "sess-werr");
    assert_eq!(agy_stop(&scene, "a", "sess-werr", true, false), json!({}));

    // Replace `<key>.wake.lock` with a directory so opening it for write fails.
    let wake_lock = scene.state_file("a").with_extension("wake.lock");
    let _ = fs::remove_file(&wake_lock);
    fs::create_dir_all(&wake_lock).unwrap();

    let (code, told) = tell_cmd(
        &scene,
        "a",
        &["--key", "k1", "--todo", "--text", "must save despite wake"],
    );
    assert_eq!(code, 0, "tell must succeed after durable save: {told}");
    assert_eq!(told["ok"], true, "{told}");
    assert_eq!(told["waiting"], true, "{told}");
    assert_eq!(
        scene.agent_status("a")["held"].as_array().map(Vec::len),
        Some(1)
    );
}

/// Arch #19-3: when a second `tell --todo` arrives while wake #1 is running and
/// encounters `WouldBlock` on `.wake.lock`, setting `wake_dirty` makes wake #1
/// re-check before dropping the wake lock so the second todo is not lost when
/// wake #1 failed (session still idle).
#[test]
fn concurrent_todo_during_failed_wake_triggers_recheck_via_wake_dirty() {
    let scene = Scene::new("wake-dirty-recheck", &["a"]);
    let (code, _) = wake_token_raw(&scene, &scene.repo, &[]);
    assert_eq!(code, 0);

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let (first_arrived_tx, first_arrived_rx) = mpsc::channel::<()>();
    let (first_release_tx, first_release_rx) = mpsc::channel::<()>();
    let (bodies_tx, bodies_rx) = mpsc::channel::<String>();

    let server = std::thread::spawn(move || {
        // Request 1: fail with 503 after concurrent tell arrives (keeps session idle).
        let (mut s1, _) = listener.accept().unwrap();
        let _ = s1.set_read_timeout(Some(Duration::from_secs(3)));
        let mut buf = [0u8; 4096];
        let n = s1.read(&mut buf).unwrap_or(0);
        let _ = bodies_tx.send(String::from_utf8_lossy(&buf[..n]).into_owned());
        let _ = first_arrived_tx.send(());
        let _ = first_release_rx.recv_timeout(Duration::from_secs(5));
        let _ = s1.write_all(b"HTTP/1.1 503 Unavailable\r\nContent-Length: 4\r\n\r\nbusy");
        let _ = s1.flush();

        // Request 2 (from wake_dirty re-check): succeed with 200 OK.
        let (mut s2, _) = listener.accept().unwrap();
        let _ = s2.set_read_timeout(Some(Duration::from_secs(3)));
        let n = s2.read(&mut buf).unwrap_or(0);
        let _ = bodies_tx.send(String::from_utf8_lossy(&buf[..n]).into_owned());
        let _ = s2.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n{}");
        let _ = s2.flush();
    });

    write_agy_log(&scene, "cli-20261207_120000.log", "sess-dirty", port);
    agy_session_start(&scene, "a", "sess-dirty");
    assert_eq!(agy_stop(&scene, "a", "sess-dirty", true, false), json!({}));

    let scene_ref = &scene;
    std::thread::scope(|s| {
        let w1 = s.spawn(move || {
            tell_cmd(
                scene_ref,
                "a",
                &["--key", "k1", "--todo", "--text", "todo-one"],
            )
        });
        first_arrived_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("first wake must arrive");

        // Second concurrent tell sees WouldBlock on `.wake.lock`, sets `wake_dirty = true`,
        // and returns immediately.
        let (c2, t2) = tell_cmd(
            scene_ref,
            "a",
            &["--key", "k2", "--todo", "--text", "todo-two"],
        );
        assert_eq!(c2, 0, "{t2}");
        assert_eq!(scene_ref.state("a")["inbox"]["wake_dirty"], true);

        let _ = first_release_tx.send(());
        let (c1, t1) = w1.join().unwrap();
        assert_eq!(c1, 0, "{t1}");
    });
    server.join().unwrap();

    let first_body = bodies_rx.recv_timeout(Duration::from_secs(2)).unwrap();
    let second_body = bodies_rx.recv_timeout(Duration::from_secs(2)).unwrap();
    assert!(first_body.contains("todo-one"), "{first_body}");
    assert!(
        second_body.contains("todo-one") && second_body.contains("todo-two"),
        "recheck pass must deliver both todos: {second_body}"
    );
    let st = scene.agent_status("a");
    assert_eq!(st["woken"]["ok"], true, "{st}");
    assert_eq!(st["held"], json!([]), "{st}");
}

/// Arch #19-1: when `state.json` is lost/corrupted after a landing is rejected,
/// `timing::results` reconciles `look.queue` against `handled_entry` and still
/// surfaces `land-failed`.
#[test]
fn recovered_state_reconciles_rejected_queue_entry() {
    let scene = Scene::new("recover-rejected", &["a"]);
    scene.pre_land("echo 'fmt check failed' >&2; exit 1");

    scene.session_start("a", "s1");
    scene.edit("a", "s1", "src/lib.rs", "pub fn x() { 1; }\n");
    // Enqueue without waiting, then wait for rejection.
    let _ = scene.aigit(&scene.dir("a"), &["land", "--no-wait"]);
    scene.settle();

    // Simulate power cut corrupting the state file so all local state is lost.
    fs::write(scene.state_file("a"), b"{truncated").unwrap();

    // Next TurnStart looks at aigit status and settles from the kernel's last_entry.
    scene.prompt("a", "s1");
    let st = scene.agent_status("a");
    assert_eq!(st["recovered"], true, "{st}");
    let held = st["held"].as_array().unwrap();
    assert!(
        held.iter().any(|h| h["key"]
            .as_str()
            .is_some_and(|k| k.starts_with("land-failed:"))
            && h["text"]
                .as_str()
                .unwrap_or("")
                .contains("fmt check failed")),
        "recovered state must surface rejected landing from kernel view: {st}"
    );
}

/// Arch #19-2: wake refresh (`deliver::refresh`) also calls `record::observe`,
/// keeping `state.version` / `state.head` synced after an external catch-up.
#[test]
fn wake_refresh_updates_observed_version_and_head() {
    let scene = Scene::new("wake-observe", &["a", "b"]);
    scene.agent(&scene.repo, &["install", "--json"]);
    let (_, token) = wake_token_raw(&scene, &scene.repo, &[]);
    let fake = FakeAgy::start(&token);
    write_agy_log(&scene, "cli-20261207_120000.log", "sess-obs", fake.port);

    agy_session_start(&scene, "b", "sess-obs");
    agy_edit(&scene, "b", "sess-obs", "f.txt", "one\ntwo-b\nthree\n");
    assert_eq!(agy_stop(&scene, "b", "sess-obs", true, false), json!({}));
    assert!(scene.agent_status("b")["idle"].is_u64());

    // Record a new version in b outside hooks so state.version lags behind.
    scene.write("b", "f.txt", "one\ntwo-b-ext\nthree\n");
    scene.aigit(&scene.dir("b"), &["publish"]);
    let expected_ver = scene.version("b");

    // `a` lands conflicting f.txt -> `on-event` marks b stirred and wakes it.
    scene.edit("a", "sa", "f.txt", "one\ntwo-a\nthree\n");
    assert!(scene.stop("a", "sa", Some(0), false).is_null());
    scene.aigit(&scene.repo, &["plugin", "run"]);
    common::wait_for("b woken by conflict", || fake.count() > 0);

    let raw_state = scene.state("b");
    assert_eq!(
        raw_state["repo"]["version"].as_str(),
        Some(expected_ver.as_str()),
        "wake refresh must call record::observe to update state.version: {raw_state}"
    );
}

/// Review #14: Claude's `CLAUDE_CONFIG_DIR` captured at hook time is persisted
/// in `wake_to`, so a later `tell` in another process (without `CLAUDE_CONFIG_DIR`
/// in its environment) still finds `$CLAUDE_CONFIG_DIR/sessions/*.json` and wakes.
#[cfg(unix)]
#[test]
fn claude_wake_persists_claude_config_dir_across_processes() {
    use std::io::{BufRead, BufReader};
    use std::os::unix::net::UnixListener;

    let scene = Scene::new("claude-cfg-dir", &["a"]);
    let custom_cfg = scene.root.join("my-claude-cfg");
    let sessions_dir = custom_cfg.join("sessions");
    fs::create_dir_all(&sessions_dir).unwrap();
    let sock_path = scene.root.join("cc.sock");
    let listener = UnixListener::bind(&sock_path).unwrap();

    let (msg_tx, msg_rx) = mpsc::channel::<Vec<Value>>();
    let server = std::thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        let _ = stream.set_read_timeout(Some(Duration::from_secs(3)));
        let lines: Vec<Value> = BufReader::new(stream)
            .lines()
            .map_while(Result::ok)
            .filter(|l| !l.is_empty())
            .map(|l| serde_json::from_str(&l).unwrap())
            .collect();
        let _ = msg_tx.send(lines);
    });

    let run_claude_hook = |payload: &Value| {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_aigit-agent"));
        cmd.args([
            "hook",
            "claude",
            payload["hook_event_name"].as_str().unwrap(),
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
        scene.env(&mut cmd);
        cmd.env("CLAUDE_CODE_MESSAGING_SOCKET", &sock_path)
            .env("CLAUDE_CODE_MESSAGING_TOKEN", "cc-secret")
            .env("CLAUDE_CONFIG_DIR", &custom_cfg);
        let mut child = cmd.spawn().unwrap();
        common::write_stdin(&mut child, payload.to_string().as_bytes(), false);
        let out = child.wait_with_output().unwrap();
        assert!(out.status.success(), "{out:?}");
    };

    let mut start = common::base(&scene.dir("a"), "sess-cc-cfg", "SessionStart");
    start["source"] = json!("startup");
    run_claude_hook(&start);

    let mut stop = common::base(&scene.dir("a"), "sess-cc-cfg", "Stop");
    stop["stop_hook_active"] = json!(false);
    stop["background_tasks"] = json!([]);
    run_claude_hook(&stop);

    fs::write(
        sessions_dir.join("4242.json"),
        json!({
            "sessionId": "sess-cc-cfg",
            "cwd": scene.dir("a"),
            "messagingSocketPath": sock_path,
            "status": "idle"
        })
        .to_string(),
    )
    .unwrap();

    // Now run `tell` WITHOUT `CLAUDE_CONFIG_DIR` in the environment.
    let mut cmd = Command::new(common::bin_dir().join("aigit"));
    cmd.arg("-C")
        .arg(scene.dir("a"))
        .args([
            "agent",
            "tell",
            "--key",
            "k",
            "--todo",
            "--text",
            "cross-proc",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    scene.env(&mut cmd);
    cmd.env_remove("CLAUDE_CONFIG_DIR");
    let out = cmd.output().unwrap();
    assert!(out.status.success(), "{out:?}");

    let received = msg_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("Claude socket must receive wake message");
    server.join().unwrap();
    assert_eq!(received.len(), 2, "{received:?}");
    assert_eq!(received[0]["type"], "auth");
    assert_eq!(received[1]["message"]["content"], "aigit 转交：cross-proc");
}

/// Arch #27-5: `on-event` resolves change directories even when the state file
/// was recorded through a symlink path while `aigit dirs` reports canonical paths.
#[cfg(unix)]
#[test]
fn on_event_matches_symlinked_workdir_path_against_aigit_dirs() {
    use std::os::unix::fs::symlink;

    let scene = Scene::new("symlink-on-event", &["a", "b"]);
    scene.agent(&scene.repo, &["install", "--json"]);
    let link_b = scene.root.join("b-link");
    symlink(scene.dir("b"), &link_b).unwrap();

    // Start session in `b` through the symlink, record a conflicting change in `b`.
    let mut start = common::base(&link_b, "sb-link", "SessionStart");
    start["source"] = json!("startup");
    scene.hook(&start);
    fs::write(link_b.join("f.txt"), "one\ntwo-b\nthree\n").unwrap();
    let edit_b = common::post_tool(
        &link_b,
        "sb-link",
        "Edit",
        json!({"file_path": link_b.join("f.txt")}),
    );
    scene.hook(&edit_b);

    // Clear `state.change` in the symlinked state file so `resolve_targets` must
    // look up the change via `aigit dirs` (which prints canonical paths).
    let state_dir = scene.data().join("agent/dirs");
    let state_path = fs::read_dir(&state_dir)
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .find(|p| {
            let name = p.file_name().and_then(|n| n.to_str()).unwrap_or("");
            name.ends_with(".json")
                && !name.ends_with(".seen.json")
                && fs::read_to_string(p)
                    .ok()
                    .is_some_and(|s| s.contains("sb-link"))
        })
        .expect("state file for b-link");
    let mut st: Value = serde_json::from_slice(&fs::read(&state_path).unwrap()).unwrap();
    st["repo"]["change"] = Value::Null;
    fs::write(&state_path, serde_json::to_vec_pretty(&st).unwrap()).unwrap();

    // `a` lands conflicting f.txt -> `conflict_found` for `b`'s change -> `on-event`.
    scene.edit("a", "sa", "f.txt", "one\ntwo-a\nthree\n");
    assert!(scene.stop("a", "sa", Some(0), false).is_null());
    scene.settle();
    common::wait_for("b conflict computed", || {
        scene.status("b")["status"]["conflicts"]
            .as_array()
            .is_some_and(|cs| cs.iter().any(|c| c["with"].is_null()))
    });
    scene.aigit(&scene.repo, &["plugin", "run"]);
    common::wait_for("symlinked state got conflict", || {
        let cur: Value = serde_json::from_slice(&fs::read(&state_path).unwrap()).unwrap();
        cur["repo"]["main_conflict"]["paths"] == json!(["f.txt"])
    });
}

/// Review #42: `footprint::fetch_versions` must NOT fall back to N serial
/// `aigit show` calls when `op: "latest"` fails with a non-`usage:` error,
/// and MUST fall back when `op: "latest"` returns `usage:`.
#[cfg(unix)]
#[test]
fn footprint_fetch_versions_falls_back_only_on_usage_error() {
    use std::os::unix::fs::PermissionsExt;

    let scene = Scene::new("footprint-fallback", &["a", "b"]);
    scene.session_start("a", "sa");
    scene.session_start("b", "sb");
    let root_a = scene.git(&scene.dir("a"), &["rev-parse", "--show-toplevel"]);
    let root_b = scene.git(&scene.dir("b"), &["rev-parse", "--show-toplevel"]);

    let run_case = |label: &str, req_error: &str| -> (Value, String) {
        let log = scene.root.join(format!("calls-{label}.log"));
        let fake = scene.root.join(format!("fake-aigit-{label}"));
        let dirs_json = json!({
            "ok": true,
            "dirs": [
                {"dir": root_a, "change": "c1"},
                {"dir": root_b, "change": "c2"},
            ]
        });
        let script = format!(
            "#!/bin/sh\n\
             echo \"$*\" >> '{}'\n\
             case \"$1\" in\n\
               dirs) printf '%s\\n' '{}' ;;\n\
               request) cat >/dev/null; printf '{{\"ok\":false,\"error\":\"{}\",\"message\":\"boom\"}}\\n' ;;\n\
               show) printf '{{\"ok\":true,\"version\":null}}\\n' ;;\n\
               *) printf '{{\"ok\":false,\"error\":\"unexpected\",\"message\":\"$*\"}}\\n' ;;\n\
             esac\n",
            log.display(),
            dirs_json,
            req_error,
        );
        fs::write(&fake, script).unwrap();
        let mut perms = fs::metadata(&fake).unwrap().permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&fake, perms).unwrap();

        let mut cmd = Command::new(env!("CARGO_BIN_EXE_aigit-agent"));
        cmd.args(["status", "--json"])
            .current_dir(scene.dir("a"))
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        scene.env(&mut cmd);
        cmd.env("AIGIT_EXE", &fake);
        let out = cmd.output().unwrap();
        assert!(out.status.success(), "{label}: {out:?}");
        let val: Value = serde_json::from_slice(&out.stdout).unwrap();
        let logged = fs::read_to_string(&log).unwrap_or_default();
        (val, logged)
    };

    // 1. Non-usage error (`state`): must propagate error directly and never call `show`.
    let (val_err, log_err) = run_case("state", "state");
    assert!(
        !log_err.contains("show "),
        "non-usage error must not fall back to serial show: {log_err}"
    );
    let dirs_err = val_err["dirs"].as_array().unwrap();
    assert!(
        dirs_err.iter().all(|d| d["wrote_error"]
            .as_str()
            .is_some_and(|e| e.contains("state: boom"))),
        "error must propagate to wrote_error: {val_err}"
    );

    // 2. `usage` error (older aigit without `op: "latest"`): falls back to `show`.
    let (val_usage, log_usage) = run_case("usage", "usage");
    assert!(
        log_usage.contains("show c1") && log_usage.contains("show c2"),
        "usage error must fall back to show: {log_usage}"
    );
    let dirs_usage = val_usage["dirs"].as_array().unwrap();
    assert!(
        dirs_usage.iter().all(|d| d["wrote_error"].is_null()),
        "fallback show should succeed cleanly: {val_usage}"
    );
}
