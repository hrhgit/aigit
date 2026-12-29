//! Wake concurrency and locking rules: lock-free wake I/O, in-flight waking
//! dedup window, session switch during wake, wake-lock failure isolation,
//! `wake_dirty` recheck pass, and post-write read-timeout deferral.

use crate::common;
#[path = "wake_concurrency/read_timeout.rs"]
mod read_timeout;
use crate::wake_server;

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
                &[
                    "--key",
                    "k-wake",
                    "--todo",
                    "--to-responsible",
                    "--text",
                    "slow wake",
                ],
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
                "--to-responsible",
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
                    "--to-responsible",
                    "--text",
                    "inflight-msg",
                ],
            )
        });
        arrived_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("wake HTTP call must start");

        let reply =
            common::wake::agy_edit(scene_ref, "a", "sess-win", "f.txt", "edit during wake\n");
        assert!(
            !reply.to_string().contains("inflight-msg"),
            "concurrent hook must not duplicate in-flight waking todo: {reply}"
        );

        let _ = release_tx.send(());
        w.join().unwrap();
    });
    server.join().unwrap();

    let answer = agy_stop(&scene, "a", "sess-win", true, false);
    assert!(
        answer.to_string().contains("inflight-msg"),
        "after failed wake clears window, Stop must deliver the todo: {answer}"
    );
}

/// If a new session starts while `host.wake()` is blocked in flight for an older
/// session, the old wake completion must NOT finish the new session's todo or
/// overwrite its `idle`/`woken`.
#[test]
fn second_session_during_wake_preserves_old_delivery() {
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
                &[
                    "--key",
                    "shared-k",
                    "--todo",
                    "--to-responsible",
                    "--text",
                    "same text",
                ],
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
    let sessions = st["sessions"].as_array().unwrap();
    let new = sessions
        .iter()
        .find(|r| r["session"] == "sess-new")
        .unwrap();
    let old = sessions
        .iter()
        .find(|r| r["session"] == "sess-old")
        .unwrap();
    assert!(new["woken"].is_null(), "{st}");
    assert_eq!(old["woken"]["ok"], true, "{st}");
    assert!(undelivered(&scene, "a").is_empty(), "{st}");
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
        &[
            "--key",
            "k1",
            "--todo",
            "--to-responsible",
            "--text",
            "must save despite wake",
        ],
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
                &[
                    "--key",
                    "k1",
                    "--todo",
                    "--to-responsible",
                    "--text",
                    "todo-one",
                ],
            )
        });
        first_arrived_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("first wake must arrive");

        let (c2, t2) = tell_cmd(
            scene_ref,
            "a",
            &[
                "--key",
                "k2",
                "--todo",
                "--to-responsible",
                "--text",
                "todo-two",
            ],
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
