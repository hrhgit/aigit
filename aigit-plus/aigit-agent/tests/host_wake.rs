//! Host wake & lineage rule tests (`#09`):
//! - Claude direct `<pid>.json` lookup & unbounded scan past 128 session files;
//! - agy port caching in `session.wake_to` & fallback log rescan on stale port;
//! - Codex `--ephemeral` / missing `sessions/` refuses wake without `CODEX_HOME` fallback;
//! - `SessionEnd` clears `session.wake_to`.

mod common;

use common::Scene;
use common::wake::{
    FakeAgy, agy_hook, agy_session_start, agy_stop, tell_cmd, wake_token_raw, write_agy_log,
};
use serde_json::{Value, json};
use std::fs::{self, File};
#[cfg(unix)]
use std::path::Path;
use std::process::{Command, Stdio};

#[test]
fn agy_caches_port_in_wake_to_and_rescans_when_cached_port_is_unreachable() {
    let scene = Scene::new("host-wake-agy-cache", &["a"]);
    let (code, token) = wake_token_raw(&scene, &scene.repo, &[]);
    assert_eq!(code, 0);
    let fake1 = FakeAgy::start(&token);
    write_agy_log(&scene, "cli-20261207_120000.log", "sess-cache", fake1.port);

    agy_session_start(&scene, "a", "sess-cache");
    assert_eq!(agy_stop(&scene, "a", "sess-cache", true, false), json!({}));

    // Port must already be cached in `session.wake_to`.
    let wake_to_raw = scene.state("a")["session"]["wake_to"]
        .as_str()
        .expect("agy wake_to populated")
        .to_string();
    let wake_to: Value = serde_json::from_str(&wake_to_raw).expect("agy wake_to JSON");
    assert_eq!(wake_to["port"], json!(fake1.port), "{wake_to}");

    // Delete the log directory completely: wake STILL succeeds using the cached port!
    let log_dir = scene.home.join(".gemini/antigravity-cli/log");
    fs::remove_dir_all(&log_dir).unwrap();
    let (code, told) = tell_cmd(
        &scene,
        "a",
        &[
            "--key",
            "k1",
            "--todo",
            "--text",
            "aigit-test：命中缓存端口",
        ],
    );
    assert_eq!(code, 0, "{told}");
    assert_eq!(
        fake1.take().len(),
        1,
        "cached port must wake without log scan"
    );

    // Now stop fake1 (cached port becomes unreachable), start fake2 on a new port,
    // write a fresh log, re-idle the session (keeping stale cached port in state),
    // and verify wake falls back to rescanning `log/` and hits fake2!
    let stale_port = fake1.port;
    drop(fake1);
    let fake2 = FakeAgy::start(&token);
    assert_ne!(fake2.port, stale_port);
    write_agy_log(&scene, "cli-20261207_130000.log", "sess-cache", fake2.port);
    assert_eq!(agy_stop(&scene, "a", "sess-cache", true, false), json!({}));
    // Stale cached port is still in `wake_to` (hook did not re-scan while cached port was present).
    let still_cached: Value =
        serde_json::from_str(scene.state("a")["session"]["wake_to"].as_str().unwrap()).unwrap();
    assert_eq!(still_cached["port"], json!(stale_port));

    let (code, told) = tell_cmd(
        &scene,
        "a",
        &["--key", "k2", "--todo", "--text", "aigit-test：重扫新端口"],
    );
    assert_eq!(code, 0, "{told}");
    assert_eq!(
        fake2.take().len(),
        1,
        "unreachable cached port must fall back to log scan and reach new port"
    );
    assert_eq!(scene.agent_status("a")["woken"]["ok"], true);
}

#[test]
fn session_end_clears_wake_to() {
    let scene = Scene::new("host-wake-clear-end", &["a"]);
    let transcript = scene
        .root
        .join("cx-home/sessions/2026/12/09/rollout-s1.jsonl");
    let out = scene.host_hook(
        "codex",
        "SessionStart",
        &json!({
            "hook_event_name": "SessionStart",
            "session_id": "s1",
            "cwd": scene.dir("a"),
            "transcript_path": transcript,
            "source": "startup"
        }),
    );
    assert!(out.status.success(), "{out:?}");
    assert!(
        scene.state("a")["session"]["wake_to"].is_string(),
        "wake_to recorded on SessionStart"
    );

    let out = scene.host_hook(
        "codex",
        "SessionEnd",
        &json!({
            "hook_event_name": "SessionEnd",
            "session_id": "s1",
            "cwd": scene.dir("a")
        }),
    );
    assert!(out.status.success(), "{out:?}");
    assert!(
        scene.state("a")["session"]["wake_to"].is_null(),
        "SessionEnd must clear session.wake_to: {}",
        scene.state("a")["session"]
    );
}

#[test]
fn codex_ephemeral_does_not_fall_back_to_caller_codex_home_env() {
    let scene = Scene::new("host-wake-codex-ephem", &["a"]);
    let caller_codex_home = scene.root.join("caller-codex-home");
    let locks = caller_codex_home.join("thread-writer-locks");
    fs::create_dir_all(&locks).unwrap();
    let lock_file = File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(locks.join("thr-ephem.lock"))
        .unwrap();
    lock_file.lock().unwrap();

    // Ephemeral session: no `transcript_path` (no `sessions/` dir).
    let out = scene.host_hook(
        "codex",
        "SessionStart",
        &json!({
            "hook_event_name": "SessionStart",
            "session_id": "thr-ephem",
            "cwd": scene.dir("a"),
            "source": "startup"
        }),
    );
    assert!(out.status.success());
    let out = scene.host_hook(
        "codex",
        "Stop",
        &json!({
            "hook_event_name": "Stop",
            "session_id": "thr-ephem",
            "cwd": scene.dir("a"),
            "stop_hook_active": false
        }),
    );
    assert!(out.status.success());

    // Even if caller sets `CODEX_HOME`, wake must refuse with an explicit unwakeable reason.
    let mut cmd = Command::new(common::bin_dir().join("aigit"));
    cmd.arg("-C")
        .arg(scene.dir("a"))
        .args([
            "agent",
            "tell",
            "--key",
            "k1",
            "--todo",
            "--text",
            "aigit-test：临时会话不回退",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    scene.env(&mut cmd);
    cmd.env("CODEX_HOME", &caller_codex_home);
    let out = cmd.output().expect("run tell");
    assert!(out.status.success(), "{out:?}");

    let st = scene.agent_status("a");
    assert_eq!(st["woken"]["ok"], false, "{st}");
    let why = st["woken"]["why"].as_str().unwrap_or("");
    assert!(
        why.contains("叫不醒"),
        "expected explicit unwakeable reason: {why}"
    );
    drop(lock_file);
}

#[cfg(unix)]
#[test]
fn claude_wake_direct_pid_lookup_and_unbounded_scan_past_128_files() {
    use std::io::{BufRead, BufReader};
    use std::os::unix::net::UnixListener;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    let scene = Scene::new("host-wake-claude-direct", &["a"]);
    let sock = scene.root.join("77777.sock");
    let _ = fs::remove_file(&sock);
    let listener = UnixListener::bind(&sock).unwrap();
    listener.set_nonblocking(true).unwrap();

    let received: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let stop = Arc::new(AtomicBool::new(false));
    let recv_ref = Arc::clone(&received);
    let stop_ref = Arc::clone(&stop);
    let server = std::thread::spawn(move || {
        while !stop_ref.load(Ordering::Relaxed) {
            match listener.accept() {
                Ok((stream, _)) => {
                    let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                    let lines: Vec<String> = BufReader::new(stream)
                        .lines()
                        .map_while(Result::ok)
                        .collect();
                    recv_ref.lock().unwrap().extend(lines);
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(5));
                }
                Err(_) => break,
            }
        }
    });

    // Populate 200 session files (> old 128 cap):
    // 1. Direct `<pid>.json` (`77777.json`) matching `/.../77777.sock`.
    let sessions_dir = scene.home.join(".claude/sessions");
    fs::create_dir_all(&sessions_dir).unwrap();
    fs::write(
        sessions_dir.join("77777.json"),
        json!({
            "sessionId": "sess-direct",
            "messagingSocketPath": sock,
            "status": "idle"
        })
        .to_string(),
    )
    .unwrap();
    // 2. Non-matching filename `00001.json` for fallback scan past 128 newer noise files.
    let sock_fallback = scene.root.join("fb.sock");
    let _ = fs::remove_file(&sock_fallback);
    let listener_fb = UnixListener::bind(&sock_fallback).unwrap();
    listener_fb.set_nonblocking(true).unwrap();
    let recv_fb: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let recv_fb_ref = Arc::clone(&recv_fb);
    let stop_fb = Arc::clone(&stop);
    let server_fb = std::thread::spawn(move || {
        while !stop_fb.load(Ordering::Relaxed) {
            match listener_fb.accept() {
                Ok((stream, _)) => {
                    let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                    let lines: Vec<String> = BufReader::new(stream)
                        .lines()
                        .map_while(Result::ok)
                        .collect();
                    recv_fb_ref.lock().unwrap().extend(lines);
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(5));
                }
                Err(_) => break,
            }
        }
    });
    fs::write(
        sessions_dir.join("00001.json"),
        json!({
            "sessionId": "sess-fallback",
            "messagingSocketPath": sock_fallback,
            "status": "idle"
        })
        .to_string(),
    )
    .unwrap();
    for i in 2..202 {
        fs::write(
            sessions_dir.join(format!("{i:05}.json")),
            json!({
                "sessionId": format!("noise-{i}"),
                "messagingSocketPath": format!("/tmp/noise-{i}.sock"),
                "status": "idle"
            })
            .to_string(),
        )
        .unwrap();
    }

    let run_claude = |hook: &str, payload: &Value, sock_path: &Path| {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_aigit-agent"));
        cmd.args(["hook", "claude", hook])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        scene.env(&mut cmd);
        cmd.env("CLAUDE_CODE_MESSAGING_SOCKET", sock_path)
            .env("CLAUDE_CODE_MESSAGING_TOKEN", "tok-123");
        let mut child = cmd.spawn().unwrap();
        common::write_stdin(&mut child, payload.to_string().as_bytes(), false);
        let out = child.wait_with_output().unwrap();
        assert!(out.status.success(), "{out:?}");
    };

    // Test 1: direct lookup hits `77777.json` immediately.
    run_claude(
        "SessionStart",
        &common::base(&scene.dir("a"), "sess-direct", "SessionStart"),
        &sock,
    );
    let mut stop_ev = common::base(&scene.dir("a"), "sess-direct", "Stop");
    stop_ev["background_tasks"] = json!([]);
    run_claude("Stop", &stop_ev, &sock);
    let t0 = Instant::now();
    let (code, told) = tell_cmd(
        &scene,
        "a",
        &["--key", "k1", "--todo", "--text", "直接找到"],
    );
    let direct_ms = t0.elapsed().as_millis();
    assert_eq!(code, 0, "{told}");
    assert_eq!(scene.agent_status("a")["woken"]["ok"], true);
    assert!(!received.lock().unwrap().is_empty(), "direct lookup woke");

    // Test 2: fallback scan finds `00001.json` past 200 newer files (no 128 cap).
    run_claude(
        "SessionStart",
        &common::base(&scene.dir("a"), "sess-fallback", "SessionStart"),
        &sock_fallback,
    );
    let mut stop_fb_ev = common::base(&scene.dir("a"), "sess-fallback", "Stop");
    stop_fb_ev["background_tasks"] = json!([]);
    run_claude("Stop", &stop_fb_ev, &sock_fallback);
    let t1 = Instant::now();
    let (code, told) = tell_cmd(
        &scene,
        "a",
        &["--key", "k2", "--todo", "--text", "越过128上限"],
    );
    let fallback_ms = t1.elapsed().as_millis();
    assert_eq!(code, 0, "{told}");
    assert_eq!(scene.agent_status("a")["woken"]["ok"], true);
    assert!(
        !recv_fb.lock().unwrap().is_empty(),
        "unbounded fallback scan woke past 200 files (direct={direct_ms}ms, fallback={fallback_ms}ms)"
    );

    stop.store(true, Ordering::Relaxed);
    let _ = server.join();
    let _ = server_fb.join();
}

#[test]
fn agy_wake_address_preserves_custom_app_dir_when_stop_omits_artifact_path() {
    let scene = Scene::new("host-wake-agy-merge", &["a"]);
    let (_, token) = wake_token_raw(&scene, &scene.repo, &[]);
    let fake = FakeAgy::start(&token);
    let custom_app = scene.root.join("ide-app");
    let custom_log = custom_app.join("log");
    fs::create_dir_all(&custom_log).unwrap();

    // SessionStart has artifactDirectoryPath, BEFORE log exists -> stores app_dir only.
    agy_hook(
        &scene,
        "SessionStart",
        &json!({
            "hookEventName": "SessionStart",
            "conversationId": "sess-late-log",
            "cwd": scene.dir("a"),
            "artifactDirectoryPath": custom_app.join("brain/sess-late-log")
        }),
    );
    assert_eq!(
        scene.state("a")["session"]["wake_to"].as_str(),
        Some(custom_app.to_string_lossy().as_ref())
    );

    // Log appears later, then Stop omits artifactDirectoryPath -> still uses stored app_dir & caches port!
    fs::write(
        custom_log.join("ide.log"),
        format!(
            "server.go:1427] Language server listening on random port at {} for HTTP\n\
             cascadeId: sess-late-log\n",
            fake.port
        ),
    )
    .unwrap();
    assert_eq!(
        agy_stop(&scene, "a", "sess-late-log", true, false),
        json!({})
    );

    let cached: Value =
        serde_json::from_str(scene.state("a")["session"]["wake_to"].as_str().unwrap()).unwrap();
    assert_eq!(cached["port"], json!(fake.port));
    assert_eq!(cached["app_dir"], json!(custom_app.to_string_lossy()));

    // Remove log and verify cached port still wakes!
    fs::remove_dir_all(&custom_log).unwrap();
    let (code, told) = tell_cmd(
        &scene,
        "a",
        &["--key", "k1", "--todo", "--text", "IDE 缓存端口"],
    );
    assert_eq!(code, 0, "{told}");
    assert_eq!(fake.take().len(), 1);
}
