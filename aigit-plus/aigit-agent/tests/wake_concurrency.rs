//! Wake concurrency and locking rules: lock-free wake I/O, in-flight waking
//! dedup window, session switch during wake, wake-lock failure isolation, and
//! `wake_dirty` recheck pass.

mod common;

use common::wake::{FakeAgy, agy_session_start, agy_stop, tell_cmd, wake_token_raw, write_agy_log};
use common::{Scene, tell, undelivered};
use serde_json::json;
use std::fs;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::mpsc;
use std::time::{Duration, Instant};

#[test]
fn wake_io_releases_directory_lock_for_concurrent_tell() {
    let scene = Scene::new("wake-lock-free", &["a"]);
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

    write_agy_log(&scene, "cli-20261207_120000.log", "sess-slow", port);
    agy_session_start(&scene, "a", "sess-slow");
    assert_eq!(agy_stop(&scene, "a", "sess-slow", true, false), json!({}));

    let scene_ref = &scene;
    std::thread::scope(|s| {
        let waker = s.spawn(move || {
            tell_cmd(
                scene_ref,
                "a",
                &["--key", "k-wake", "--todo", "--text", "slow wake"],
            )
        });
        arrived_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("wake HTTP request must arrive");

        let started = Instant::now();
        let (c2, t2) = tell_cmd(
            scene_ref,
            "a",
            &[
                "--key",
                "k-concurrent",
                "--path",
                "f.txt",
                "--text",
                "note while waking",
            ],
        );
        let elapsed = started.elapsed();
        assert_eq!(c2, 0, "{t2}");
        assert!(
            elapsed < Duration::from_secs(2),
            "concurrent tell was blocked by wake lock for {elapsed:?}"
        );

        let _ = release_tx.send(());
        let (c1, t1) = waker.join().unwrap();
        assert_eq!(c1, 0, "{t1}");
        assert_eq!(t1["waiting"], false, "{t1}");
    });
    server.join().unwrap();

    let st = scene.agent_status("a");
    assert_eq!(st["woken"]["ok"], true, "{st}");
    let held = undelivered(&scene, "a");
    assert_eq!(held.len(), 1, "{st}");
    assert_eq!(held[0]["key"], "k-concurrent");
}

/// While `host.wake()` is in flight outside the directory lock, the picked todo
/// carries a short `waking_until` window so a concurrent hook editing the file
/// does NOT deliver a duplicate copy; if `host.wake()` fails, the window is
/// cleared so the next turn/hook delivers it normally.
#[test]
fn inflight_wake_window_dedups_concurrent_hook_and_clears_on_failure() {
    let scene = Scene::new("inflight-wake-win", &["a"]);
    assert_eq!(wake_token_raw(&scene, &scene.repo, &[]).0, 0);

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
        let _ = stream
            .write_all(b"HTTP/1.1 500 Internal Server Error\r\nContent-Length: 4\r\n\r\nfail");
    });

    write_agy_log(&scene, "cli-20261208_120000.log", "sess-win", port);
    agy_session_start(&scene, "a", "sess-win");
    assert_eq!(agy_stop(&scene, "a", "sess-win", true, false), json!({}));

    let scene_ref = &scene;
    std::thread::scope(|s| {
        let w = s.spawn(move || {
            tell(
                scene_ref,
                "a",
                &[
                    "--key",
                    "k-win",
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

        let reply = scene_ref.edit("a", "sess-win", "f.txt", "edit during wake\n");
        assert!(
            Scene::said(&reply).is_empty(),
            "concurrent hook must not duplicate in-flight waking todo: {reply}"
        );

        let _ = release_tx.send(());
        w.join().unwrap();
    });
    server.join().unwrap();

    let answer = scene.stop("a", "sess-win", Some(0), false);
    assert!(
        Scene::said(&answer).contains("inflight-msg"),
        "after failed wake clears window, Stop must deliver the todo: {answer}"
    );
}

/// If a new session starts while `host.wake()` is blocked in flight for an older
/// session, the old wake completion must NOT finish the new session's todo or
/// overwrite its `idle`/`woken`.
#[test]
fn session_switch_during_wake_does_not_swallow_new_session_todo() {
    let scene = Scene::new("wake-sess-switch", &["a"]);
    assert_eq!(wake_token_raw(&scene, &scene.repo, &[]).0, 0);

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

        agy_session_start(scene_ref, "a", "sess-new");
        let _ = release_tx.send(());
        let (c1, t1) = waker.join().unwrap();
        assert_eq!(c1, 0, "{t1}");
    });
    server.join().unwrap();

    let st = scene.agent_status("a");
    assert_eq!(st["session"], "sess-new", "{st}");
    assert!(st["woken"].is_null(), "{st}");
    let held = undelivered(&scene, "a");
    assert_eq!(held.len(), 1, "{st}");
    assert_eq!(held[0]["key"], "shared-k");
}

/// A wake lock error after `tell` has durably saved its note must not turn
/// `tell` into `ok: false` / exit 1.
#[test]
fn tell_still_succeeds_when_wake_lock_fails() {
    let scene = Scene::new("tell-wake-err", &["a"]);
    let (code, token) = wake_token_raw(&scene, &scene.repo, &[]);
    assert_eq!(code, 0);
    let fake = FakeAgy::start(&token);
    write_agy_log(&scene, "cli-20261207_120000.log", "sess-werr", fake.port);
    agy_session_start(&scene, "a", "sess-werr");
    assert_eq!(agy_stop(&scene, "a", "sess-werr", true, false), json!({}));

    let wake_lock = scene.state_file("a").with_extension("wake.lock");
    let _ = fs::remove_file(&wake_lock);
    fs::create_dir_all(&wake_lock).unwrap();

    let (code, told) = tell_cmd(
        &scene,
        "a",
        &["--key", "k1", "--todo", "--text", "must save despite wake"],
    );
    assert_eq!(code, 0, "{told}");
    assert_eq!(told["ok"], true, "{told}");
    assert_eq!(told["waiting"], true, "{told}");
    assert_eq!(undelivered(&scene, "a").len(), 1);
}

/// When a second `tell --todo` arrives while wake #1 holds `.wake.lock`,
/// setting `wake_dirty` makes wake #1 re-check before dropping the wake lock so
/// the second todo is delivered when wake #1 failed.
#[test]
fn concurrent_todo_during_failed_wake_triggers_recheck_via_wake_dirty() {
    let scene = Scene::new("wake-dirty-recheck", &["a"]);
    assert_eq!(wake_token_raw(&scene, &scene.repo, &[]).0, 0);

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let (first_arrived_tx, first_arrived_rx) = mpsc::channel::<()>();
    let (first_release_tx, first_release_rx) = mpsc::channel::<()>();
    let (bodies_tx, bodies_rx) = mpsc::channel::<String>();

    let server = std::thread::spawn(move || {
        let (mut s1, _) = listener.accept().unwrap();
        let _ = s1.set_read_timeout(Some(Duration::from_secs(3)));
        let mut buf = [0u8; 4096];
        let n = s1.read(&mut buf).unwrap_or(0);
        let _ = bodies_tx.send(String::from_utf8_lossy(&buf[..n]).into_owned());
        let _ = first_arrived_tx.send(());
        let _ = first_release_rx.recv_timeout(Duration::from_secs(5));
        let _ = s1.write_all(b"HTTP/1.1 503 Unavailable\r\nContent-Length: 4\r\n\r\nbusy");
        let _ = s1.flush();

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

struct SlowLocalServer {
    port: u16,
    hits: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    arrived: mpsc::Receiver<String>,
    release: Option<mpsc::Sender<()>>,
    stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl SlowLocalServer {
    fn start(reply: &'static [u8]) -> Self {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        listener.set_nonblocking(true).unwrap();
        let hits = Arc::new(AtomicUsize::new(0));
        let stop = Arc::new(AtomicBool::new(false));
        let (arrived_tx, arrived) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let (hits_bg, stop_bg) = (Arc::clone(&hits), Arc::clone(&stop));
        let handle = std::thread::spawn(move || {
            while !stop_bg.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                        let mut buf = [0u8; 4096];
                        let n = stream.read(&mut buf).unwrap_or(0);
                        let req = String::from_utf8_lossy(&buf[..n]).into_owned();
                        let count = hits_bg.fetch_add(1, Ordering::SeqCst) + 1;
                        let _ = arrived_tx.send(req);
                        if count == 1 {
                            let _ = release_rx.recv_timeout(Duration::from_secs(10));
                        }
                        let _ = stream.write_all(reply);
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
            hits,
            arrived,
            release: Some(release_tx),
            stop,
            handle: Some(handle),
        }
    }

    fn hits(&self) -> usize {
        self.hits.load(std::sync::atomic::Ordering::SeqCst)
    }

    fn release_first(&mut self) {
        if let Some(tx) = self.release.take() {
            let _ = tx.send(());
        }
    }
}

impl Drop for SlowLocalServer {
    fn drop(&mut self) {
        self.release_first();
        self.stop.store(true, std::sync::atomic::Ordering::Relaxed);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

/// When a busy local agy server accepts a wake request and replies slower than
/// `LOCAL_TCP_TIMEOUT` (3s), neither `wake_dirty` recheck, a fallback log port,
/// an explicit duplicate `tell`, nor the next `Stop` may deliver the already-sent
/// todo a second time — while todos arriving after it are preserved.
#[test]
fn agy_read_timeout_does_not_duplicate_todo_on_retry_or_stop() {
    let scene = Scene::new("wake-agy-read-timeout", &["a"]);
    let (code, token) = wake_token_raw(&scene, &scene.repo, &[]);
    assert_eq!(code, 0);

    let mut slow = SlowLocalServer::start(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n{}");
    write_agy_log(&scene, "cli-20261207_120000.log", "sess-agy-to", slow.port);
    agy_session_start(&scene, "a", "sess-agy-to");
    assert_eq!(agy_stop(&scene, "a", "sess-agy-to", true, false), json!({}));

    // Write a newer log pointing to a different live port: a post-send read
    // timeout must NOT fall back to rescanning logs and waking a second port.
    let fallback = FakeAgy::start(&token);
    write_agy_log(
        &scene,
        "cli-20261207_130000.log",
        "sess-agy-to",
        fallback.port,
    );

    let scene_ref = &scene;
    std::thread::scope(|s| {
        let w1 = s.spawn(move || {
            tell_cmd(
                scene_ref,
                "a",
                &["--key", "k1", "--todo", "--text", "todo-once"],
            )
        });
        let first_req = slow
            .arrived
            .recv_timeout(Duration::from_secs(5))
            .expect("first wake request must arrive");
        assert!(first_req.contains("todo-once"), "{first_req}");

        // Concurrent todo sets `wake_dirty = true` while w1 waits for LOCAL_TCP_TIMEOUT.
        let (c2, t2) = tell_cmd(
            scene_ref,
            "a",
            &["--key", "k2", "--todo", "--text", "todo-second"],
        );
        assert_eq!(c2, 0, "{t2}");

        let (c1, t1) = w1.join().unwrap();
        assert_eq!(c1, 0, "{t1}");
    });
    slow.release_first();

    // Follow-up retry of the same key and a new todo must not fire a second wake.
    let (c_dup, _) = tell_cmd(
        &scene,
        "a",
        &["--key", "k1", "--todo", "--text", "todo-once"],
    );
    assert_eq!(c_dup, 0);
    let (c3, _) = tell_cmd(
        &scene,
        "a",
        &["--key", "k3", "--todo", "--text", "todo-third"],
    );
    assert_eq!(c3, 0);

    assert_eq!(slow.hits(), 1, "must not resend timed-out wake request");
    assert!(
        fallback.take().is_empty(),
        "must not fall back on read timeout"
    );
    let st = scene.agent_status("a");
    assert_eq!(st["woken"]["ok"], false, "{st}");
    assert!(st["idle"].is_null(), "{st}");

    // When the woken turn finishes, Stop hands over k2 & k3 without duplicating k1.
    let stop_out = agy_stop(&scene, "a", "sess-agy-to", true, false);
    assert_eq!(stop_out["decision"], "continue", "{stop_out}");
    let reason = stop_out["reason"].as_str().unwrap_or("");
    assert!(
        !reason.contains("todo-once"),
        "k1 duplicated at Stop: {reason}"
    );
    assert!(
        reason.contains("todo-second") && reason.contains("todo-third"),
        "{reason}"
    );
}

/// Same guarantee for the local dsh TCP wake bridge after `LOCAL_TCP_TIMEOUT` (3s).
#[test]
fn dsh_read_timeout_does_not_duplicate_todo_on_retry_or_stop() {
    let scene = Scene::new("wake-dsh-read-timeout", &["a"]);
    let mut slow = SlowLocalServer::start(b"{\"ok\":true}\n");
    let wake = json!({"port": slow.port, "token": "tok-dsh-to"});

    let start = scene.host_hook(
        "dsh",
        "session-start",
        &json!({
            "hook": "session-start",
            "dsh_event": "agent/created",
            "session_id": "sess-dsh-to",
            "cwd": scene.dir("a"),
            "source": "startup",
            "aigit_wake": wake,
        }),
    );
    assert!(start.status.success(), "{start:?}");
    let stop_payload = json!({
        "hook": "turn-end",
        "dsh_event": "agent/turn-stopping",
        "session_id": "sess-dsh-to",
        "cwd": scene.dir("a"),
        "turn": 1,
        "stop_reason": "completed",
        "active_jobs": 0,
        "active_subagents": 0,
        "continued": false,
        "aigit_wake": wake,
    });
    let idle = scene.host_hook("dsh", "turn-end", &stop_payload);
    assert!(idle.status.success(), "{idle:?}");

    let scene_ref = &scene;
    std::thread::scope(|s| {
        let w1 = s.spawn(move || {
            tell_cmd(
                scene_ref,
                "a",
                &["--key", "k1", "--todo", "--text", "dsh-once"],
            )
        });
        let first_req = slow
            .arrived
            .recv_timeout(Duration::from_secs(5))
            .expect("first dsh wake must arrive");
        assert!(first_req.contains("dsh-once"), "{first_req}");

        let (c2, t2) = tell_cmd(
            scene_ref,
            "a",
            &["--key", "k2", "--todo", "--text", "dsh-second"],
        );
        assert_eq!(c2, 0, "{t2}");

        let (c1, t1) = w1.join().unwrap();
        assert_eq!(c1, 0, "{t1}");
    });
    slow.release_first();

    let (c_dup, _) = tell_cmd(
        &scene,
        "a",
        &["--key", "k1", "--todo", "--text", "dsh-once"],
    );
    assert_eq!(c_dup, 0);
    assert_eq!(slow.hits(), 1, "must not resend timed-out dsh wake");

    let st = scene.agent_status("a");
    assert_eq!(st["woken"]["ok"], false, "{st}");
    assert!(st["idle"].is_null(), "{st}");

    let turn_end = scene.host_hook("dsh", "turn-end", &stop_payload);
    assert!(turn_end.status.success(), "{turn_end:?}");
    let reply: serde_json::Value =
        serde_json::from_slice(&turn_end.stdout).expect("dsh turn-end JSON");
    assert_eq!(reply["action"], "continue", "{reply}");
    let reason = reply["reason"].as_str().unwrap_or("");
    assert!(
        !reason.contains("dsh-once"),
        "k1 duplicated at turn-end: {reason}"
    );
    assert!(reason.contains("dsh-second"), "{reason}");
}
