//! Wake coordination regressions: 4-pass exhaustion alarm & `wake_dirty`
//! cleanup, `SessionEnd` during wake I/O, and idempotent `on-event` redelivery
//! without rewriting `stirred` or fsyncing.

mod common;

use common::Scene;
use common::wake::{agy_session_start, agy_stop, tell_cmd, wake_token_raw, write_agy_log};
use serde_json::json;
use std::fs;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

fn run_on_event(scene: &Scene, jsonl: &str) {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_aigit-agent"));
    cmd.arg("on-event")
        .current_dir(&scene.repo)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    scene.env(&mut cmd);
    let mut child = cmd.spawn().unwrap();
    common::write_stdin(&mut child, jsonl.as_bytes(), false);
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success(), "{out:?}");
}

struct OneShotServer {
    port: u16,
    stop: Arc<AtomicBool>,
    hits: Arc<AtomicUsize>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl OneShotServer {
    fn start(on_req: impl Fn(usize) -> &'static str + Send + 'static) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        listener.set_nonblocking(true).unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let hits = Arc::new(AtomicUsize::new(0));
        let stop_bg = stop.clone();
        let hits_bg = hits.clone();
        let handle = std::thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(10);
            while !stop_bg.load(Ordering::Relaxed) && Instant::now() < deadline {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        let _ = stream.set_read_timeout(Some(Duration::from_secs(1)));
                        let mut buf = [0u8; 4096];
                        let _ = stream.read(&mut buf);
                        let n = hits_bg.fetch_add(1, Ordering::Relaxed) + 1;
                        let resp = on_req(n);
                        let _ = stream.write_all(resp.as_bytes());
                        let _ = stream.flush();
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(10));
                    }
                    Err(_) => break,
                }
            }
        });
        Self {
            port,
            stop,
            hits,
            handle: Some(handle),
        }
    }
}

impl Drop for OneShotServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

fn setup_idle_agy(label: &str, session: &str, port: u16) -> Scene {
    let scene = Scene::new(label, &["a"]);
    let (code, _) = wake_token_raw(&scene, &scene.repo, &["--json"]);
    assert_eq!(code, 0);
    write_agy_log(&scene, "cli-20261207_120000.log", session, port);
    agy_session_start(&scene, "a", session);
    agy_stop(&scene, "a", session, true, false);
    assert_eq!(scene.state("a")["session"]["idle"]["state"], "idle");
    scene
}

#[test]
fn wake_exhaustion_clears_wake_dirty_and_raises_wake_failed_alarm() {
    let err_resp =
        "HTTP/1.1 500 Internal Server Error\r\nContent-Length: 4\r\nConnection: close\r\n\r\nfail";
    let state_slot: Arc<std::sync::Mutex<Option<std::path::PathBuf>>> =
        Arc::new(std::sync::Mutex::new(None));
    let slot_bg = state_slot.clone();
    let server = OneShotServer::start(move |_| {
        // Simulate a concurrent caller setting `wake_dirty = true` on every pass.
        if let Some(sf) = slot_bg.lock().unwrap().clone()
            && let Ok(bytes) = fs::read(&sf)
            && let Ok(mut v) = serde_json::from_slice::<serde_json::Value>(&bytes)
        {
            v["inbox"]["wake_dirty"] = json!(true);
            let _ = fs::write(&sf, serde_json::to_vec(&v).unwrap());
        }
        err_resp
    });
    let scene = setup_idle_agy("wake-exhaust", "s-exhaust", server.port);
    *state_slot.lock().unwrap() = Some(scene.state_file("a"));

    let (code, out) = tell_cmd(&scene, "a", &["--todo", "--key", "w1", "--text", "wake me"]);
    assert_eq!(code, 0, "{out}");
    assert_eq!(
        server.hits.load(Ordering::Relaxed),
        4,
        "must stop after 4 passes"
    );

    // `wake_dirty` must be cleared and `wake_failed` alarm must be raised.
    let st_raw = scene.state("a");
    assert!(
        !st_raw["inbox"]["wake_dirty"].as_bool().unwrap_or(false),
        "wake_dirty must not stay stranded after 4 passes: {st_raw}"
    );
    let st = scene.agent_status("a");
    assert!(
        st["alarms"]
            .as_array()
            .unwrap()
            .iter()
            .any(|a| a["kind"] == "wake_failed"),
        "exhausted wake must surface wake_failed alarm: {st}"
    );

    // Next active hook clears `wake_failed`.
    scene.read("a", "s-exhaust");
    let st2 = scene.agent_status("a");
    assert!(
        !st2["alarms"]
            .as_array()
            .unwrap()
            .iter()
            .any(|a| a["kind"] == "wake_failed"),
        "active hook must clear wake_failed alarm: {st2}"
    );
}

#[test]
fn session_end_during_wake_io_does_not_finish_todo_or_write_woken() {
    let ok_resp = "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}";
    let dir_slot: Arc<std::sync::Mutex<Option<(std::path::PathBuf, std::path::PathBuf)>>> =
        Arc::new(std::sync::Mutex::new(None));
    let slot_bg = dir_slot.clone();
    let server = OneShotServer::start(move |_| {
        // End the session while wake HTTP I/O is in flight.
        if let Some((data, dir_a)) = slot_bg.lock().unwrap().clone() {
            let dir_str = dir_a.to_string_lossy().into_owned();
            if let Ok(mut locked) = aigit_agent::core::state::lock_light(&data, &dir_str) {
                locked.state.close_session();
                let _ = locked.save(true);
            }
        }
        ok_resp
    });
    let scene = setup_idle_agy("wake-session-end", "s-end", server.port);
    let dir_a = scene.git(&scene.dir("a"), &["rev-parse", "--show-toplevel"]);
    *dir_slot.lock().unwrap() = Some((scene.data(), std::path::PathBuf::from(dir_a)));

    let (code, out) = tell_cmd(
        &scene,
        "a",
        &["--todo", "--key", "w-end", "--text", "do work"],
    );
    assert_eq!(code, 0, "{out}");
    assert_eq!(server.hits.load(Ordering::Relaxed), 1);

    let st = scene.state("a");
    assert!(
        st["session"]["ended"].is_u64(),
        "session must stay ended: {st}"
    );
    assert!(
        st["session"]["woken"].is_null(),
        "ended session must not record woken after SessionEnd: {st}"
    );
    let todo = st["inbox"]["words"]
        .as_array()
        .unwrap()
        .iter()
        .find(|w| w["key"] == "w-end")
        .expect("todo must remain unfinished");
    assert!(
        todo["said"].is_null(),
        "todo must NOT be marked finished after SessionEnd during wake: {todo}"
    );
    assert!(
        todo["waking_until"].is_null(),
        "waking lease must be cleared: {todo}"
    );
}

#[test]
fn on_event_redelivery_of_seen_batch_skips_rewrite_and_keeps_stirred_clear() {
    let scene = Scene::new("on-event-redeliver", &["a"]);
    scene.session_start("a", "s1");

    let batch = format!(
        "{}\n",
        json!({"seq": 500, "kind": "main_advanced", "to": "1234abcd"})
    );
    run_on_event(&scene, &batch);
    assert_eq!(scene.state("a")["inbox"]["event_seq"], 500);

    // Hook consumes `stirred`.
    scene.read_file("a", "s1", "f.txt");
    let before = scene.state("a");
    assert!(before["inbox"]["stirred"].is_null());
    let stir_seq_before = before["inbox"]["stir_seq"].as_u64().unwrap();
    let sf = scene.state_file("a");
    let bytes_before = fs::read(&sf).unwrap();

    // Redelivering the exact same already-seen batch must NOT set `stirred`,
    // bump `stir_seq`, or rewrite the state file.
    run_on_event(&scene, &batch);
    let after = scene.state("a");
    assert!(
        after["inbox"]["stirred"].is_null(),
        "redelivered seen batch must not re-set stirred: {after}"
    );
    assert_eq!(
        after["inbox"]["stir_seq"].as_u64().unwrap(),
        stir_seq_before
    );
    assert_eq!(fs::read(&sf).unwrap(), bytes_before);
}
