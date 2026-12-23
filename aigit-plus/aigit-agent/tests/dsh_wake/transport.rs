//! Loopback transport regressions for dsh wake: post-send EOF, read timeouts,
//! truncated/missing newline responses, and malformed JSON replies must
//! classify as `Unconfirmed` (never re-waking on the next `tell` or re-idle,
//! while preserving the todo for the next normal hook), whereas explicit
//! `{"ok":false,...}` refusals, connect failures, and valid `{"ok":true}\n`
//! replies keep their semantics.

use super::common::wake::tell_cmd;
use super::common::{Scene, undelivered};
use super::wake_server::{ReplyAction, ScriptedServer, assert_unconfirmed};
use super::{FakeDsh, dsh_hook, dsh_session_start, dsh_stop, with_wake};
use serde_json::{Value, json};
use std::io::{BufRead, BufReader};
use std::net::TcpStream;
use std::sync::mpsc;
use std::time::{Duration, Instant};

fn read_request(reader: &mut BufReader<TcpStream>) -> Value {
    let mut line = String::new();
    let n = reader
        .read_line(&mut line)
        .expect("client must write complete JSON line");
    assert!(
        n > 0 && line.ends_with('\n'),
        "incomplete request: {line:?}"
    );
    serde_json::from_str(line.trim()).expect("valid request JSON")
}

fn setup_idle_dsh(label: &str, session: &str, port: u16, token: &str) -> Scene {
    let scene = Scene::new(label, &["a"]);
    let wake = Some((port, token));
    dsh_session_start(&scene, "a", session, wake);
    assert_eq!(dsh_stop(&scene, "a", session, 0, false, wake), Value::Null);
    assert!(scene.agent_status("a")["idle"].is_u64());
    scene
}

fn dsh_quiet_turn_end(scene: &Scene, session: &str, wake: Option<(u16, &str)>) -> Value {
    dsh_hook(
        scene,
        "turn/end",
        &with_wake(
            json!({
                "hook": "turn/end",
                "dsh_event": "turn/end",
                "session_id": session,
                "cwd": scene.dir("a"),
                "turn": 2,
                "stop_reason": "completed",
                "active_jobs": 0,
                "active_subagents": 0,
                "continued": false,
            }),
            wake,
        ),
    )
}

fn dsh_turn_start(scene: &Scene, session: &str, wake: Option<(u16, &str)>) -> Value {
    dsh_hook(
        scene,
        "agent/pre-step",
        &with_wake(
            json!({
                "hook": "agent/pre-step",
                "dsh_event": "agent/pre-step",
                "session_id": session,
                "cwd": scene.dir("a"),
                "turn": 2,
                "step": 1,
            }),
            wake,
        ),
    )
}

#[test]
fn dsh_post_send_ambiguous_replies_are_unconfirmed_and_never_re_wake() {
    let cases: [(&str, &[u8]); 15] = [
        ("eof-no-reply", b""),
        ("half-json-ok", br#"{"ok":true"#),
        ("half-json-reject", br#"{"ok":false,"why":"bu"#),
        ("missing-newline-ok", br#"{"ok":true}"#),
        ("missing-newline-reject", br#"{"ok":false,"why":"busy"}"#),
        ("bad-plain-text", b"not json\n"),
        ("bad-empty-line", b"\n"),
        ("bad-trailing-json", b"{\"ok\":true} {}\n"),
        ("duplicate-ok", b"{\"ok\":false,\"ok\":true}\n"),
        ("bad-array-ok", b"[true,null]\n"),
        ("bad-array-reject", b"[false,\"busy\"]\n"),
        ("bad-missing-ok", b"{\"why\":\"busy\"}\n"),
        ("bad-ok-type", b"{\"ok\":\"true\"}\n"),
        ("bad-why-type", b"{\"ok\":false,\"why\":123}\n"),
        ("bad-non-utf8", b"\xff\xfe\n"),
    ];

    for (label, raw_reply) in cases {
        let server = ScriptedServer::start(
            read_request,
            vec![
                ReplyAction::Bytes(raw_reply.to_vec()),
                ReplyAction::Bytes(b"{\"ok\":true}\n".to_vec()),
            ],
        );
        let session = format!("sess-dsh-{label}");
        let token = "tok-dsh-tr";
        let scene = setup_idle_dsh(&format!("dsh-tr-{label}"), &session, server.port, token);
        let msg = format!("aigit-test：dsh 修复 {label}");

        let (c1, t1) = tell_cmd(
            &scene,
            "a",
            &[
                "--key",
                "work",
                "--todo",
                "--to-responsible",
                "--text",
                &msg,
            ],
        );
        assert_eq!(c1, 0, "{label}: {t1}");
        assert_eq!(t1["ok"], true, "{label}: {t1}");

        let reqs = server.requests();
        assert_eq!(reqs.len(), 1, "{label}: expected 1 request, got {reqs:?}");
        assert_eq!(reqs[0]["token"], token, "{label}");
        assert_eq!(reqs[0]["session"], session, "{label}");
        assert!(
            reqs[0]["text"].as_str().unwrap_or("").contains(&msg),
            "{label}: {}",
            reqs[0]
        );
        assert_unconfirmed(&scene, "work", label);

        // Next tell for the same todo MUST NOT automatically resend it.
        let (c2, t2) = tell_cmd(
            &scene,
            "a",
            &[
                "--key",
                "work",
                "--todo",
                "--to-responsible",
                "--text",
                &msg,
            ],
        );
        assert_eq!(c2, 0, "{label}: {t2}");
        assert_eq!(
            server.requests().len(),
            1,
            "{label}: second tell must not resend unconfirmed todo"
        );

        // Next normal hook (`turn-start`) delivers the retained todo cleanly.
        let reply = dsh_turn_start(&scene, &session, Some((server.port, token)));
        assert_eq!(reply["action"], "context", "{label}: {reply}");
        assert!(
            reply["text"].as_str().unwrap_or("").contains(&msg),
            "{label}: {reply}"
        );
        assert!(
            undelivered(&scene, "a").is_empty(),
            "{label}: delivered todo must clear"
        );
    }
}

#[test]
fn dsh_unconfirmed_stays_suppressed_after_reidle_while_fresh_todo_can_wake() {
    let server = ScriptedServer::start(
        read_request,
        vec![
            ReplyAction::Bytes(Vec::new()),
            ReplyAction::Bytes(b"{\"ok\":true}\n".to_vec()),
        ],
    );
    let session = "sess-dsh-reidle";
    let token = "tok-reidle";
    let wake = Some((server.port, token));
    let scene = setup_idle_dsh("dsh-tr-reidle", session, server.port, token);

    let (c1, _) = tell_cmd(
        &scene,
        "a",
        &[
            "--key",
            "old",
            "--todo",
            "--to-responsible",
            "--text",
            "hold-for-hook",
        ],
    );
    assert_eq!(c1, 0);
    assert_eq!(server.requests().len(), 1);
    assert_unconfirmed(&scene, "old", "reidle");

    // Non-continuing `turn/end` re-idles without delivering `old`.
    assert_eq!(dsh_quiet_turn_end(&scene, session, wake), Value::Null);
    assert!(scene.agent_status("a")["idle"].is_u64());

    // Re-telling `old` while idle again MUST NOT wake.
    let (c2, _) = tell_cmd(
        &scene,
        "a",
        &[
            "--key",
            "old",
            "--todo",
            "--to-responsible",
            "--text",
            "hold-for-hook",
        ],
    );
    assert_eq!(c2, 0);
    assert_eq!(server.requests().len(), 1);

    // A brand-new todo wakes without carrying `old`.
    let (c3, _) = tell_cmd(
        &scene,
        "a",
        &[
            "--key",
            "fresh",
            "--todo",
            "--to-responsible",
            "--text",
            "fresh-only",
        ],
    );
    assert_eq!(c3, 0);
    let reqs = server.requests();
    assert_eq!(reqs.len(), 2);
    let text = reqs[1]["text"].as_str().unwrap_or("");
    assert!(text.contains("fresh-only"), "{text}");
    assert!(!text.contains("hold-for-hook"), "{text}");
    assert!(undelivered(&scene, "a").iter().all(|n| n["key"] != "fresh"));

    // Next normal `turn-start` delivers `old`.
    let reply = dsh_turn_start(&scene, session, wake);
    assert_eq!(reply["action"], "context", "{reply}");
    assert!(
        reply["text"]
            .as_str()
            .unwrap_or("")
            .contains("hold-for-hook")
    );
    assert!(undelivered(&scene, "a").is_empty());
}

#[test]
fn dsh_explicit_refusal_connect_failure_and_success_keep_semantics() {
    // 1. Explicit refusal (`ok: false`) with and without `why` keeps idle and allows retry to succeed.
    let server = ScriptedServer::start(
        read_request,
        vec![
            ReplyAction::Bytes(
                b"{\"ok\":false,\"why\":\"\xe4\xbc\x9a\xe8\xaf\x9d\xe6\xad\xa3\xe5\xbf\x99\"}\n"
                    .to_vec(),
            ),
            ReplyAction::Bytes(b"{\"ok\":false}\n".to_vec()),
            ReplyAction::Bytes(b"{\"ok\":true}\n".to_vec()),
        ],
    );
    let scene = setup_idle_dsh("dsh-tr-ctrl-refuse", "sess-ref", server.port, "tok-ref");

    let (c1, _) = tell_cmd(
        &scene,
        "a",
        &[
            "--key",
            "work",
            "--todo",
            "--to-responsible",
            "--text",
            "dsh-retry-me",
        ],
    );
    assert_eq!(c1, 0);
    let st1 = scene.agent_status("a");
    assert!(st1["idle"].is_u64(), "{st1}");
    assert_eq!(st1["woken"]["ok"], false, "{st1}");
    assert!(st1["woken"]["why"].as_str().unwrap().contains("会话正忙"));
    assert_eq!(undelivered(&scene, "a")[0]["wake_unconfirmed"], false);

    let (c2, _) = tell_cmd(
        &scene,
        "a",
        &[
            "--key",
            "work",
            "--todo",
            "--to-responsible",
            "--text",
            "dsh-retry-me",
        ],
    );
    assert_eq!(c2, 0);
    let st2 = scene.agent_status("a");
    assert!(st2["idle"].is_u64(), "{st2}");
    assert_eq!(st2["woken"]["ok"], false, "{st2}");
    assert!(st2["woken"]["why"].as_str().unwrap().contains("拒绝"));
    assert_eq!(undelivered(&scene, "a")[0]["wake_unconfirmed"], false);

    let (c3, _) = tell_cmd(
        &scene,
        "a",
        &[
            "--key",
            "work",
            "--todo",
            "--to-responsible",
            "--text",
            "dsh-retry-me",
        ],
    );
    assert_eq!(c3, 0);
    assert_eq!(server.requests().len(), 3);
    let st3 = scene.agent_status("a");
    assert_eq!(st3["woken"]["ok"], true, "{st3}");
    assert!(st3["idle"].is_null(), "{st3}");
    assert!(undelivered(&scene, "a").is_empty());

    // 2. Connect failure keeps idle and allows retry once a live endpoint is reported.
    let closed = FakeDsh::start(json!({"ok": true}));
    let dead_port = closed.port;
    let scene_conn = setup_idle_dsh("dsh-tr-ctrl-conn", "sess-conn", dead_port, "tok-conn");
    closed.close();

    let (c4, _) = tell_cmd(
        &scene_conn,
        "a",
        &[
            "--key",
            "k",
            "--todo",
            "--to-responsible",
            "--text",
            "dsh-conn-retry",
        ],
    );
    assert_eq!(c4, 0);
    let st4 = scene_conn.agent_status("a");
    assert!(st4["idle"].is_u64(), "{st4}");
    assert_eq!(st4["woken"]["ok"], false, "{st4}");
    assert_eq!(undelivered(&scene_conn, "a")[0]["wake_unconfirmed"], false);

    let live = FakeDsh::start(json!({"ok": true}));
    assert_eq!(
        dsh_quiet_turn_end(&scene_conn, "sess-conn", Some((live.port, "tok-live"))),
        Value::Null
    );
    let (c5, _) = tell_cmd(
        &scene_conn,
        "a",
        &[
            "--key",
            "k",
            "--todo",
            "--to-responsible",
            "--text",
            "dsh-conn-retry",
        ],
    );
    assert_eq!(c5, 0);
    assert_eq!(live.take().len(), 1);
    assert_eq!(scene_conn.agent_status("a")["woken"]["ok"], true);
}

#[test]
fn dsh_concurrent_wake_dirty_wakes_only_new_todo_after_post_send_eof() {
    let (arrived_tx, arrived_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let server = ScriptedServer::start(
        read_request,
        vec![
            ReplyAction::Paused {
                arrived: arrived_tx,
                release: release_rx,
                bytes: Vec::new(),
            },
            ReplyAction::Bytes(b"{\"ok\":true}\n".to_vec()),
        ],
    );
    let session = "sess-dsh-dirty";
    let token = "tok-dirty";
    let wake = Some((server.port, token));
    let scene = setup_idle_dsh("dsh-tr-dirty", session, server.port, token);

    let scene_ref = &scene;
    std::thread::scope(|scope| {
        let w1 = scope.spawn(move || {
            tell_cmd(
                scene_ref,
                "a",
                &[
                    "--key",
                    "work",
                    "--todo",
                    "--to-responsible",
                    "--text",
                    "dsh-first-eof",
                ],
            )
        });
        arrived_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("first wake must reach server");

        let (c2, t2) = tell_cmd(
            scene_ref,
            "a",
            &[
                "--key",
                "later",
                "--todo",
                "--to-responsible",
                "--text",
                "dsh-later-todo",
            ],
        );
        assert_eq!(c2, 0, "{t2}");
        let _ = release_tx.send(());
        let (c1, t1) = w1.join().unwrap();
        assert_eq!(c1, 0, "{t1}");
    });

    let reqs = server.requests();
    assert_eq!(
        reqs.len(),
        2,
        "unrelated later todo must wake without resending unconfirmed work: {reqs:?}"
    );
    let wake2 = reqs[1]["text"].as_str().unwrap_or("");
    assert!(wake2.contains("dsh-later-todo") && !wake2.contains("dsh-first-eof"));
    let held = undelivered(&scene, "a");
    assert_eq!(held.len(), 1, "{held:?}");
    assert_eq!(held[0]["key"], "work");
    assert_eq!(held[0]["wake_unconfirmed"], true);

    let start = dsh_turn_start(&scene, session, wake);
    assert_eq!(start["action"], "context", "{start}");
    assert!(
        start["text"]
            .as_str()
            .unwrap_or("")
            .contains("dsh-first-eof")
    );
    assert!(
        !start["text"]
            .as_str()
            .unwrap_or("")
            .contains("dsh-later-todo")
    );
    assert!(undelivered(&scene, "a").is_empty());
}

#[test]
fn dsh_read_timeout_is_unconfirmed_never_re_wakes_and_delivers_once_on_hook() {
    let (arrived_tx, arrived_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let server = ScriptedServer::start(
        read_request,
        vec![
            ReplyAction::Paused {
                arrived: arrived_tx,
                release: release_rx,
                bytes: Vec::new(),
            },
            ReplyAction::Bytes(b"{\"ok\":true}\n".to_vec()),
        ],
    );
    let session = "sess-dsh-timeout";
    let token = "tok-dsh-timeout";
    let wake = Some((server.port, token));
    let scene = setup_idle_dsh("dsh-tr-timeout", session, server.port, token);
    let msg = "aigit-test：dsh 读超时后保留待办";

    let started = Instant::now();
    let (c1, t1) = tell_cmd(
        &scene,
        "a",
        &["--key", "work", "--todo", "--to-responsible", "--text", msg],
    );
    let elapsed = started.elapsed();
    let _ = release_tx.send(());
    assert_eq!(c1, 0, "{t1}");
    assert_eq!(t1["ok"], true, "{t1}");
    arrived_rx
        .recv_timeout(Duration::from_secs(1))
        .expect("server must receive complete JSON line before read timeout");
    assert!(
        elapsed >= Duration::from_millis(2500),
        "expected ~3s socket read timeout, got {elapsed:?}"
    );

    let reqs = server.requests();
    assert_eq!(reqs.len(), 1, "expected 1 request, got {reqs:?}");
    assert_eq!(reqs[0]["token"], token);
    assert_eq!(reqs[0]["session"], session);
    assert!(
        reqs[0]["text"].as_str().unwrap_or("").contains(msg),
        "{}",
        reqs[0]
    );
    assert_unconfirmed(&scene, "work", "read-timeout");
    let why = scene.agent_status("a")["woken"]["why"]
        .as_str()
        .unwrap_or("")
        .to_string();
    assert!(
        why.contains("没读到 dsh 叫醒入口的回复"),
        "expected read-timeout error rather than EOF: {why}"
    );

    // Next tell for the same todo (and even after re-idle) MUST NOT re-wake.
    let (c2, t2) = tell_cmd(
        &scene,
        "a",
        &["--key", "work", "--todo", "--to-responsible", "--text", msg],
    );
    assert_eq!(c2, 0, "{t2}");
    assert_eq!(t2["ok"], true, "{t2}");
    assert_eq!(
        server.requests().len(),
        1,
        "second tell must not re-wake after read timeout"
    );

    assert_eq!(dsh_quiet_turn_end(&scene, session, wake), Value::Null);
    assert!(scene.agent_status("a")["idle"].is_u64());
    let (c3, t3) = tell_cmd(
        &scene,
        "a",
        &["--key", "work", "--todo", "--to-responsible", "--text", msg],
    );
    assert_eq!(c3, 0, "{t3}");
    assert_eq!(t3["ok"], true, "{t3}");
    assert_eq!(
        server.requests().len(),
        1,
        "re-idle tell must not re-wake unconfirmed todo"
    );

    // Next normal hook (`turn-start`) delivers the retained todo and settles it once.
    let reply = dsh_turn_start(&scene, session, wake);
    assert_eq!(reply["action"], "context", "{reply}");
    assert!(
        reply["text"].as_str().unwrap_or("").contains(msg),
        "{reply}"
    );
    assert!(
        undelivered(&scene, "a").is_empty(),
        "delivered todo must clear"
    );

    // Subsequent normal hooks must not deliver the already-settled todo again.
    assert_eq!(
        dsh_turn_start(&scene, session, wake),
        Value::Null,
        "second turn-start must not re-deliver settled todo"
    );
    assert_eq!(
        dsh_stop(&scene, "a", session, 0, false, wake),
        Value::Null,
        "turn-end after settlement must stay quiet"
    );
    assert_eq!(server.requests().len(), 1, "no extra wake after settlement");
}
