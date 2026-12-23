//! Concurrent `wake_dirty` + post-write read-timeout end-to-end replays for
//! `agy` and `dsh`.
//!
//! Unlike `agy_wake/transport` and `dsh_wake/transport` (which cover malformed
//! frames, single-todo read timeouts via `PreInvocation`/`turn-start`, and
//! concurrent `wake_dirty` with EOF), these replays verify the full
//! concurrency path when a busy peer accepts the wake request and replies
//! slower than `LOCAL_TCP_TIMEOUT` (3s) so the receipt is lost:
//! 1. An in-flight `tell --todo` (`k2`) arrives while `w1` (`k1`) is blocked
//!    waiting for the reply and sets `wake_dirty = true`.
//! 2. `w1` times out reading before the late `200 OK` / `{"ok":true}\n` reply,
//!    leaving `k1` unconfirmed (`due_next_turn = true`), `k2` queued cleanly,
//!    and no fallback / re-wake on `wake_dirty`, duplicate `k1`, or new `k3`.
//! 3. Exactly one active wake request is captured, with the expected protocol
//!    headers/fields and only `k1` in its payload.
//! 4. The next normal `Stop` / `turn-end` delivers `k1`, `k2`, and `k3` once
//!    to the original session and clears `undelivered`.
//! 5. Subsequent normal hooks see all todos settled, stay quiet, restore idle,
//!    and never fire another active wake.

use super::common::wake::{
    FakeAgy, RecordedReq, WAKE_ENDPOINT, agy_hook, agy_session_start, agy_stop, tell_cmd,
    wake_token_raw, write_agy_log,
};
use super::common::{Scene, undelivered};
use super::wake_server::{ReplyAction, ScriptedServer};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Read};
use std::net::TcpStream;
use std::sync::mpsc;
use std::time::{Duration, Instant};

fn read_http_request(reader: &mut BufReader<TcpStream>) -> RecordedReq {
    let mut req_line = String::new();
    assert!(reader.read_line(&mut req_line).unwrap() > 0);
    let mut parts = req_line.split_whitespace();
    let method = parts.next().unwrap_or("").to_string();
    let path = parts.next().unwrap_or("").to_string();

    let mut headers = BTreeMap::new();
    let mut content_length = 0usize;
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" || line == "\n" {
            break;
        }
        if let Some((k, v)) = line.split_once(':') {
            let key = k.trim().to_ascii_lowercase();
            let val = v.trim().to_string();
            if key == "content-length" {
                content_length = val.parse().unwrap_or(0);
            }
            headers.insert(key, val);
        }
    }

    let mut raw_body = vec![0u8; content_length];
    reader
        .read_exact(&mut raw_body)
        .expect("client must write complete HTTP request body");
    let body = serde_json::from_slice(&raw_body).expect("valid agy wake JSON body");
    RecordedReq {
        method,
        path,
        headers,
        body,
    }
}

fn read_dsh_request(reader: &mut BufReader<TcpStream>) -> Value {
    let mut line = String::new();
    let n = reader
        .read_line(&mut line)
        .expect("client must write complete dsh JSON line");
    assert!(
        n > 0 && line.ends_with('\n'),
        "incomplete dsh request: {line:?}"
    );
    serde_json::from_str(line.trim()).expect("valid dsh wake JSON")
}

fn agy_pre_invocation(scene: &Scene, session: &str) -> Value {
    agy_hook(
        scene,
        "PreInvocation",
        &json!({
            "hookEventName": "PreInvocation",
            "invocationNum": 1,
            "conversationId": session,
            "rootConversationId": session,
            "cwd": scene.dir("a"),
        }),
    )
}

fn dsh_hook_json(scene: &Scene, hook: &str, payload: &Value) -> Value {
    let out = scene.host_hook("dsh", hook, payload);
    assert!(out.status.success(), "dsh hook {hook} failed: {out:?}");
    let text = String::from_utf8_lossy(&out.stdout);
    let trimmed = text.trim();
    if trimmed.is_empty() {
        Value::Null
    } else {
        serde_json::from_str(trimmed).expect("dsh hook returns JSON")
    }
}

fn dsh_turn_end(scene: &Scene, session: &str, turn: u64, wake: &Value) -> Value {
    dsh_hook_json(
        scene,
        "agent/turn-stopping",
        &json!({
            "hook": "agent/turn-stopping",
            "dsh_event": "agent/turn-stopping",
            "session_id": session,
            "cwd": scene.dir("a"),
            "turn": turn,
            "stop_reason": "completed",
            "active_jobs": 0,
            "active_subagents": 0,
            "continued": false,
            "aigit_wake": wake,
        }),
    )
}

/// Drive the shared concurrency timeline: `w1` (`k1`) blocks waiting for a
/// reply past `LOCAL_TCP_TIMEOUT`, concurrent `k2` sets `wake_dirty = true`,
/// `w1` times out before the server's late receipt is released, and follow-up
/// duplicate `k1` plus new `k3` are queued without triggering another wake.
fn run_inflight_timeout_with_followups(
    scene: &Scene,
    arrived_rx: mpsc::Receiver<()>,
    release_tx: mpsc::Sender<()>,
    texts: (&str, &str, &str),
    label: &str,
) {
    let (k1_text, k2_text, k3_text) = texts;
    std::thread::scope(|s| {
        let w1 = s.spawn(move || {
            let started = Instant::now();
            let res = tell_cmd(
                scene,
                "a",
                &[
                    "--key",
                    "k1",
                    "--todo",
                    "--to-responsible",
                    "--text",
                    k1_text,
                ],
            );
            (res, started.elapsed())
        });
        arrived_rx
            .recv_timeout(Duration::from_secs(5))
            .unwrap_or_else(|e| panic!("{label}: first wake request must arrive: {e}"));

        // Concurrent todo arrives while w1 holds `.wake.lock`, marking `wake_dirty`.
        let (c2, t2) = tell_cmd(
            scene,
            "a",
            &[
                "--key",
                "k2",
                "--todo",
                "--to-responsible",
                "--text",
                k2_text,
            ],
        );
        assert_eq!(c2, 0, "{label}: {t2}");
        assert_eq!(t2["ok"], true, "{label}: {t2}");
        assert_eq!(scene.state("a")["inbox"]["wake_dirty"], true, "{label}");

        // Let w1 hit the real ~3s socket read timeout before releasing the late reply.
        let ((c1, t1), elapsed) = w1.join().unwrap();
        assert_eq!(c1, 0, "{label}: {t1}");
        assert_eq!(t1["ok"], true, "{label}: {t1}");
        assert!(
            elapsed >= Duration::from_millis(2500),
            "{label}: expected ~3s read timeout before late reply, got {elapsed:?}"
        );
    });
    let _ = release_tx.send(());

    let (c_dup, t_dup) = tell_cmd(
        scene,
        "a",
        &[
            "--key",
            "k1",
            "--todo",
            "--to-responsible",
            "--text",
            k1_text,
        ],
    );
    assert_eq!(c_dup, 0, "{label}: {t_dup}");
    assert_eq!(t_dup["ok"], true, "{label}: {t_dup}");
    let (c3, t3) = tell_cmd(
        scene,
        "a",
        &[
            "--key",
            "k3",
            "--todo",
            "--to-responsible",
            "--text",
            k3_text,
        ],
    );
    assert_eq!(c3, 0, "{label}: {t3}");
    assert_eq!(t3["ok"], true, "{label}: {t3}");
}

fn assert_delivered_once(text: &str, needles: &[&str], label: &str) {
    for needle in needles {
        assert_eq!(
            text.matches(needle).count(),
            1,
            "{label}: expected `{needle}` once in {text:?}"
        );
    }
}

#[test]
fn agy_read_timeout_defers_todo_without_rewake_and_settles_on_stop() {
    let scene = Scene::new("wake-agy-read-timeout", &["a"]);
    let (code, token) = wake_token_raw(&scene, &scene.repo, &[]);
    assert_eq!(code, 0);

    let (arrived_tx, arrived_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let server = ScriptedServer::start(
        read_http_request,
        vec![
            ReplyAction::Paused {
                arrived: arrived_tx,
                release: release_rx,
                bytes: b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n{}".to_vec(),
            },
            ReplyAction::Bytes(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n{}".to_vec()),
            ReplyAction::Bytes(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n{}".to_vec()),
        ],
    );
    let release_tx = release_tx;

    write_agy_log(
        &scene,
        "cli-20261207_120000.log",
        "sess-agy-to",
        server.port,
    );
    agy_session_start(&scene, "a", "sess-agy-to");
    assert_eq!(agy_stop(&scene, "a", "sess-agy-to", true, false), json!({}));
    assert!(scene.agent_status("a")["idle"].is_u64());

    // Newer log pointing to a second live port: post-send read timeout must NOT
    // fall back to rescanning logs and waking another port.
    let fallback = FakeAgy::start(&token);
    write_agy_log(
        &scene,
        "cli-20261207_130000.log",
        "sess-agy-to",
        fallback.port,
    );

    run_inflight_timeout_with_followups(
        &scene,
        arrived_rx,
        release_tx,
        ("todo-once", "todo-second", "todo-third"),
        "agy-read-timeout",
    );

    let reqs = server.requests();
    assert_eq!(
        reqs.len(),
        3,
        "each distinct todo wakes at most once without resending timed-out k1/k2: {reqs:?}"
    );
    assert_eq!(reqs[0].method, "POST");
    assert_eq!(reqs[0].path, WAKE_ENDPOINT);
    assert_eq!(
        reqs[0]
            .headers
            .get("x-antigravity-csrf-token")
            .map(String::as_str),
        Some(token.as_str())
    );
    assert_eq!(reqs[0].body["cascadeId"], "sess-agy-to");
    assert_eq!(
        reqs[0].body["deliveryStrategy"],
        "DELIVERY_STRATEGY_WHEN_IDLE"
    );
    let sent0 = reqs[0].body["items"][0]["text"].as_str().unwrap_or("");
    let sent1 = reqs[1].body["items"][0]["text"].as_str().unwrap_or("");
    let sent2 = reqs[2].body["items"][0]["text"].as_str().unwrap_or("");
    assert_delivered_once(sent0, &["todo-once"], "agy-wake-req-0");
    assert!(!sent0.contains("todo-second") && !sent0.contains("todo-third"));
    assert_delivered_once(sent1, &["todo-second"], "agy-wake-req-1");
    assert!(!sent1.contains("todo-once") && !sent1.contains("todo-third"));
    assert_delivered_once(sent2, &["todo-third"], "agy-wake-req-2");
    assert!(!sent2.contains("todo-once") && !sent2.contains("todo-second"));
    assert!(fallback.take().is_empty(), "must not fall back on timeout");

    // k3 delivered cleanly via wake; timed-out k1 & k2 remain deferred for Stop.
    let held = undelivered(&scene, "a");
    assert_eq!(held.len(), 2, "{held:?}");
    for key in ["k1", "k2"] {
        let note = held.iter().find(|n| n["key"] == key).unwrap();
        assert_eq!(note["wake_unconfirmed"], true, "{note}");
    }

    let stop_out = agy_stop(&scene, "a", "sess-agy-to", true, false);
    assert_eq!(stop_out["decision"], "continue", "{stop_out}");
    let stop_reason = stop_out["reason"].as_str().unwrap_or("");
    assert_delivered_once(
        stop_reason,
        &["todo-once", "todo-second"],
        "agy-stop-handover",
    );
    assert!(!stop_reason.contains("todo-third"), "{stop_out}");
    assert!(undelivered(&scene, "a").is_empty());

    assert_eq!(agy_pre_invocation(&scene, "sess-agy-to"), json!({}));
    assert_eq!(agy_stop(&scene, "a", "sess-agy-to", true, false), json!({}));
    assert!(undelivered(&scene, "a").is_empty());
    assert!(scene.agent_status("a")["idle"].is_u64());
    assert_eq!(server.requests().len(), 3);
    assert!(fallback.take().is_empty());
}

#[test]
fn dsh_read_timeout_defers_todo_without_rewake_and_settles_on_turn_end() {
    let scene = Scene::new("wake-dsh-read-timeout", &["a"]);
    let (arrived_tx, arrived_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let server = ScriptedServer::start(
        read_dsh_request,
        vec![
            ReplyAction::Paused {
                arrived: arrived_tx,
                release: release_rx,
                bytes: b"{\"ok\":true}\n".to_vec(),
            },
            ReplyAction::Bytes(b"{\"ok\":true}\n".to_vec()),
            ReplyAction::Bytes(b"{\"ok\":true}\n".to_vec()),
        ],
    );
    let release_tx = release_tx;
    let wake = json!({"port": server.port, "token": "tok-dsh-to"});

    let start = dsh_hook_json(
        &scene,
        "agent/created",
        &json!({
            "hook": "agent/created",
            "dsh_event": "agent/created",
            "session_id": "sess-dsh-to",
            "cwd": scene.dir("a"),
            "source": "startup",
            "aigit_wake": wake,
        }),
    );
    assert_eq!(start["action"], "context", "{start}");
    assert_eq!(dsh_turn_end(&scene, "sess-dsh-to", 1, &wake), Value::Null);
    assert!(scene.agent_status("a")["idle"].is_u64());

    run_inflight_timeout_with_followups(
        &scene,
        arrived_rx,
        release_tx,
        ("dsh-once", "dsh-second", "dsh-third"),
        "dsh-read-timeout",
    );

    let reqs = server.requests();
    assert_eq!(
        reqs.len(),
        3,
        "each distinct dsh todo wakes at most once without resending timed-out k1/k2: {reqs:?}"
    );
    assert_eq!(reqs[0]["token"], "tok-dsh-to");
    assert_eq!(reqs[0]["session"], "sess-dsh-to");
    let sent0 = reqs[0]["text"].as_str().unwrap_or("");
    let sent1 = reqs[1]["text"].as_str().unwrap_or("");
    let sent2 = reqs[2]["text"].as_str().unwrap_or("");
    assert_delivered_once(sent0, &["dsh-once"], "dsh-wake-req-0");
    assert!(!sent0.contains("dsh-second") && !sent0.contains("dsh-third"));
    assert_delivered_once(sent1, &["dsh-second"], "dsh-wake-req-1");
    assert!(!sent1.contains("dsh-once") && !sent1.contains("dsh-third"));
    assert_delivered_once(sent2, &["dsh-third"], "dsh-wake-req-2");
    assert!(!sent2.contains("dsh-once") && !sent2.contains("dsh-second"));

    let held = undelivered(&scene, "a");
    assert_eq!(held.len(), 2, "{held:?}");
    for key in ["k1", "k2"] {
        let note = held.iter().find(|n| n["key"] == key).unwrap();
        assert_eq!(note["wake_unconfirmed"], true, "{note}");
    }

    let reply = dsh_turn_end(&scene, "sess-dsh-to", 2, &wake);
    assert_eq!(reply["action"], "continue", "{reply}");
    let reason = reply["reason"].as_str().unwrap_or("");
    assert_delivered_once(reason, &["dsh-once", "dsh-second"], "dsh-turn-end-handover");
    assert!(!reason.contains("dsh-third"), "{reply}");
    assert!(undelivered(&scene, "a").is_empty());

    let turn_start = json!({
        "hook": "agent/pre-step",
        "dsh_event": "agent/pre-step",
        "session_id": "sess-dsh-to",
        "cwd": scene.dir("a"),
        "turn": 3,
        "step": 1,
        "aigit_wake": wake,
    });
    assert_eq!(
        dsh_hook_json(&scene, "agent/pre-step", &turn_start),
        Value::Null
    );
    assert_eq!(dsh_turn_end(&scene, "sess-dsh-to", 3, &wake), Value::Null);
    assert!(undelivered(&scene, "a").is_empty());
    assert!(scene.agent_status("a")["idle"].is_u64());
    assert_eq!(server.requests().len(), 3);
}
