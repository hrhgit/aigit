//! Loopback transport regressions for agy wake: post-send EOF, read timeouts,
//! half/truncated HTTP responses, and malformed replies must classify as
//! `Unconfirmed` (never re-waking on the next `tell` or falling back to a
//! second port, while preserving the todo for the next normal hook), whereas
//! explicit HTTP refusals, connect failures, and complete 200 responses keep
//! their semantics.

use super::common::wake::{
    FakeAgy, WAKE_ENDPOINT, agy_hook, agy_session_start, agy_stop, tell_cmd, wake_token_raw,
    write_agy_log,
};
use super::common::{Scene, undelivered};
use super::wake_server::{ReplyAction, ScriptedServer, assert_unconfirmed};
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Read};
use std::net::TcpStream;
use std::sync::mpsc;
use std::time::{Duration, Instant};

fn read_request(reader: &mut BufReader<TcpStream>) -> String {
    let mut req_line = String::new();
    assert!(reader.read_line(&mut req_line).unwrap() > 0);
    let mut content_length = 0usize;
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" || line == "\n" {
            break;
        }
        if let Some((k, v)) = line.split_once(':')
            && k.trim().eq_ignore_ascii_case("content-length")
        {
            content_length = v.trim().parse().unwrap_or(0);
        }
    }
    let mut body = vec![0u8; content_length];
    reader
        .read_exact(&mut body)
        .expect("client must write complete HTTP request body");
    format!("{req_line}{}", String::from_utf8_lossy(&body))
}

fn setup_idle_with_fallback(
    label: &str,
    session: &str,
    primary_port: u16,
) -> (Scene, FakeAgy, String) {
    let scene = Scene::new(label, &["a"]);
    let (code, token) = wake_token_raw(&scene, &scene.repo, &[]);
    assert_eq!(code, 0);
    write_agy_log(&scene, "cli-20261207_120000.log", session, primary_port);
    agy_session_start(&scene, "a", session);
    assert_eq!(agy_stop(&scene, "a", session, true, false), json!({}));
    assert!(scene.agent_status("a")["idle"].is_u64());

    // Newer log pointing to a second live server: post-send ambiguous replies
    // and explicit refusals must NOT trigger a fallback rescan to this port.
    let fallback = FakeAgy::start(&token);
    write_agy_log(&scene, "cli-20261207_130000.log", session, fallback.port);
    (scene, fallback, token)
}

fn pre_invocation(scene: &Scene, session: &str) -> Value {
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

#[test]
fn agy_post_send_ambiguous_replies_are_unconfirmed_and_never_re_wake() {
    let cases: [(&str, &[u8]); 9] = [
        ("eof-no-reply", b""),
        ("half-status-200", b"HTTP/1.1 200"),
        ("half-status-401", b"HTTP/1.1 401"),
        (
            "half-headers-200",
            b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n",
        ),
        (
            "half-headers-500",
            b"HTTP/1.1 500 Internal Server Error\r\nContent-Len",
        ),
        ("bad-status-garbage", b"GARBAGE\r\n\r\n"),
        ("bad-status-fake-200", b"NOTHTTP 200 OK\r\n\r\n"),
        ("bad-non-utf8", b"\xff\xfe\r\n"),
        (
            "unexpected-status-302",
            b"HTTP/1.1 302 Found\r\nContent-Length: 0\r\n\r\n",
        ),
    ];

    for (label, raw_reply) in cases {
        let server = ScriptedServer::start(
            read_request,
            vec![
                ReplyAction::Bytes(raw_reply.to_vec()),
                ReplyAction::Bytes(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n{}".to_vec()),
            ],
        );
        let session = format!("sess-agy-{label}");
        let (scene, fallback, _) =
            setup_idle_with_fallback(&format!("agy-tr-{label}"), &session, server.port);
        let msg = format!("aigit-test：修复 {label}");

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
        assert!(reqs[0].contains(WAKE_ENDPOINT), "{label}: {}", reqs[0]);
        assert!(reqs[0].contains(&msg), "{label}: {}", reqs[0]);
        assert!(
            fallback.take().is_empty(),
            "{label}: must not fall back to newer log port after request was sent"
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
        assert!(fallback.take().is_empty(), "{label}: fallback untouched");

        // Next normal hook (PreInvocation / BeforeModel) delivers the retained todo.
        let reply = pre_invocation(&scene, &session);
        let injected = reply["injectSteps"][0]["systemMessage"]["systemMessage"]
            .as_str()
            .unwrap_or("");
        assert!(
            injected.contains(&msg),
            "{label}: PreInvocation must deliver retained todo, got {reply}"
        );
        assert!(
            undelivered(&scene, "a").is_empty(),
            "{label}: delivered todo must clear"
        );
    }
}

#[test]
fn agy_explicit_refusal_allows_retry_to_chunked_200_without_fallback() {
    // Complete 503 refusal keeps idle & wake_unconfirmed=false, does not fall back,
    // and allows the next tell to retry and succeed with chunked 200 OK.
    let server = ScriptedServer::start(read_request, vec![
        ReplyAction::Bytes(
            b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 4\r\n\r\nbusy".to_vec(),
        ),
        ReplyAction::Bytes(
            b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nTransfer-Encoding: chunked\r\n\r\n2\r\n{}\r\n0\r\n\r\n"
                .to_vec(),
        ),
    ]);
    let (scene, fallback, _) =
        setup_idle_with_fallback("agy-tr-ctrl-refuse", "sess-refuse", server.port);

    let (c1, t1) = tell_cmd(
        &scene,
        "a",
        &[
            "--key",
            "work",
            "--todo",
            "--to-responsible",
            "--text",
            "aigit-test：明确拒绝对照",
        ],
    );
    assert_eq!(c1, 0, "{t1}");
    assert_eq!(server.requests().len(), 1);
    assert!(
        fallback.take().is_empty(),
        "explicit refusal must not rescan fallback port"
    );
    let st = scene.agent_status("a");
    assert!(st["idle"].is_u64(), "explicit refusal keeps idle: {st}");
    assert_eq!(st["woken"]["ok"], false, "{st}");
    assert!(st["woken"]["why"].as_str().unwrap().contains("503"), "{st}");
    assert_eq!(undelivered(&scene, "a")[0]["wake_unconfirmed"], false);

    // Retry on next tell succeeds on the same port with chunked 200 OK.
    let (c2, t2) = tell_cmd(
        &scene,
        "a",
        &[
            "--key",
            "work",
            "--todo",
            "--to-responsible",
            "--text",
            "aigit-test：明确拒绝对照",
        ],
    );
    assert_eq!(c2, 0, "{t2}");
    assert_eq!(server.requests().len(), 2, "explicit refusal allows retry");
    let st2 = scene.agent_status("a");
    assert_eq!(st2["woken"]["ok"], true, "{st2}");
    assert!(st2["idle"].is_null(), "{st2}");
    assert!(undelivered(&scene, "a").is_empty());
}

#[test]
fn agy_connect_failure_keeps_idle_and_retries_after_fresh_log() {
    let scene = Scene::new("agy-tr-ctrl-conn", &["a"]);
    let (_, token) = wake_token_raw(&scene, &scene.repo, &[]);
    let temp_srv = ScriptedServer::start(read_request, vec![]);
    let closed_port = temp_srv.port;
    write_agy_log(&scene, "cli-20261207_120000.log", "sess-conn", closed_port);
    agy_session_start(&scene, "a", "sess-conn");
    assert_eq!(agy_stop(&scene, "a", "sess-conn", true, false), json!({}));
    drop(temp_srv);

    let (c1, _) = tell_cmd(
        &scene,
        "a",
        &[
            "--key",
            "k",
            "--todo",
            "--to-responsible",
            "--text",
            "aigit-test：连接失败对照",
        ],
    );
    assert_eq!(c1, 0);
    let st = scene.agent_status("a");
    assert!(st["idle"].is_u64(), "connect failure keeps idle: {st}");
    assert_eq!(st["woken"]["ok"], false, "{st}");
    assert!(
        st["woken"]["why"].as_str().unwrap().contains("连不上"),
        "{st}"
    );
    assert_eq!(undelivered(&scene, "a")[0]["wake_unconfirmed"], false);

    let live = FakeAgy::start(&token);
    write_agy_log(&scene, "cli-20261207_130000.log", "sess-conn", live.port);
    let mut cmd = std::process::Command::new(super::common::bin_dir().join("aigit-agent"));
    scene.env(&mut cmd);
    let output = cmd
        .current_dir(&scene.repo)
        .arg("_resume")
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert_eq!(live.take().len(), 1);
    assert_eq!(scene.agent_status("a")["woken"]["ok"], true);
}

#[test]
fn agy_concurrent_wake_dirty_wakes_only_new_todo_after_post_send_eof() {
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
            ReplyAction::Bytes(b"HTTP/1.1 204 No Content\r\n\r\n".to_vec()),
        ],
    );
    let (scene, fallback, _) =
        setup_idle_with_fallback("agy-tr-dirty", "sess-dirty-eof", server.port);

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
                    "first-eof-todo",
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
                "later-todo",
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
    assert!(reqs[1].contains("later-todo") && !reqs[1].contains("first-eof-todo"));
    assert!(fallback.take().is_empty());
    let held = undelivered(&scene, "a");
    assert_eq!(held.len(), 1, "{held:?}");
    assert_eq!(held[0]["key"], "work");
    assert_eq!(held[0]["wake_unconfirmed"], true);

    let pre = pre_invocation(&scene, "sess-dirty-eof");
    let injected = pre["injectSteps"][0]["systemMessage"]["systemMessage"]
        .as_str()
        .unwrap_or("");
    assert!(injected.contains("first-eof-todo"), "{pre}");
    assert!(!injected.contains("later-todo"), "{pre}");
    assert!(undelivered(&scene, "a").is_empty());
}

#[test]
fn agy_unconfirmed_todo_delivers_on_direct_stop() {
    let server = ScriptedServer::start(read_request, vec![ReplyAction::Bytes(Vec::new())]);
    let (scene, _, _) =
        setup_idle_with_fallback("agy-tr-stop-deliver", "sess-stop-deliv", server.port);
    let (c, _) = tell_cmd(
        &scene,
        "a",
        &[
            "--key",
            "work",
            "--todo",
            "--to-responsible",
            "--text",
            "deliver-on-stop",
        ],
    );
    assert_eq!(c, 0);
    assert_unconfirmed(&scene, "work", "stop-deliver");
    let stop = agy_stop(&scene, "a", "sess-stop-deliv", true, false);
    assert_eq!(stop["decision"], "continue", "{stop}");
    assert!(
        stop["reason"]
            .as_str()
            .unwrap_or("")
            .contains("deliver-on-stop"),
        "{stop}"
    );
    assert!(undelivered(&scene, "a").is_empty());
}

#[test]
fn agy_read_timeout_is_unconfirmed_never_re_wakes_and_delivers_once_on_hook() {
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
            ReplyAction::Bytes(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n{}".to_vec()),
        ],
    );
    let session = "sess-agy-timeout";
    let (scene, fallback, _) = setup_idle_with_fallback("agy-tr-timeout", session, server.port);
    let msg = "aigit-test：agy 读超时后保留待办";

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
        .expect("server must receive complete HTTP request before read timeout");
    assert!(
        elapsed >= Duration::from_millis(2500),
        "expected ~3s socket read timeout, got {elapsed:?}"
    );

    let reqs = server.requests();
    assert_eq!(reqs.len(), 1, "expected 1 request, got {reqs:?}");
    assert!(reqs[0].contains(WAKE_ENDPOINT), "{}", reqs[0]);
    assert!(reqs[0].contains(session), "{}", reqs[0]);
    assert!(reqs[0].contains(msg), "{}", reqs[0]);
    assert!(
        fallback.take().is_empty(),
        "read timeout must not fall back to newer log port after request was sent"
    );
    assert_unconfirmed(&scene, "work", "read-timeout");
    let why = scene.agent_status("a")["woken"]["why"]
        .as_str()
        .unwrap_or("")
        .to_string();
    assert!(
        why.contains("没读到 agy 的回复"),
        "expected read-timeout error rather than EOF: {why}"
    );

    // Next tell for the same todo MUST NOT re-wake.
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
    assert!(fallback.take().is_empty(), "fallback must remain untouched");

    // Next normal hook delivers the retained todo and settles it once.
    let reply = pre_invocation(&scene, session);
    let injected = reply["injectSteps"][0]["systemMessage"]["systemMessage"]
        .as_str()
        .unwrap_or("");
    assert!(
        injected.contains(msg),
        "PreInvocation must deliver retained todo, got {reply}"
    );
    assert!(
        undelivered(&scene, "a").is_empty(),
        "delivered todo must clear"
    );

    // Subsequent normal hooks must not deliver the already-settled todo again.
    let reply2 = pre_invocation(&scene, session);
    let injected2 = reply2["injectSteps"][0]["systemMessage"]["systemMessage"]
        .as_str()
        .unwrap_or("");
    assert!(
        !injected2.contains(msg),
        "second PreInvocation must not re-deliver settled todo, got {reply2}"
    );
    assert_eq!(agy_stop(&scene, "a", session, true, false), json!({}));
    assert_eq!(server.requests().len(), 1, "no extra wake after settlement");
}
