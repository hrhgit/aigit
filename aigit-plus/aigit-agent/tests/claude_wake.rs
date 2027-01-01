//! Integration tests for waking an idle Claude Code session via its
//! cross-session messaging Unix socket.
#![cfg(unix)]

use crate::common;

use aigit_test_kit::socket_temp_root;
use common::Scene;
use common::wake::tell_cmd;
use serde_json::{Value, json};
use std::fs;
use std::io::{BufRead, BufReader};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

mod background;

/// A local fake Claude Code cross-session messaging Unix socket server.
struct FakeClaude {
    _sockets: tempfile::TempDir,
    path: PathBuf,
    messages: Arc<Mutex<Vec<Vec<Value>>>>,
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl FakeClaude {
    fn start() -> FakeClaude {
        let sockets = tempfile::tempdir_in(socket_temp_root()).unwrap();
        let path = sockets.path().join("m.sock");
        let listener = UnixListener::bind(&path)
            .unwrap_or_else(|e| panic!("bind fake claude socket {}: {e}", path.display()));
        listener.set_nonblocking(true).unwrap();

        let messages = Arc::new(Mutex::new(Vec::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let msgs_ref = Arc::clone(&messages);
        let stop_ref = Arc::clone(&stop);

        let handle = std::thread::spawn(move || {
            while !stop_ref.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((stream, _)) => {
                        stream.set_nonblocking(false).unwrap();
                        handle_conn(stream, &msgs_ref);
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => break,
                }
            }
        });

        FakeClaude {
            _sockets: sockets,
            path,
            messages,
            stop,
            handle: Some(handle),
        }
    }

    fn take(&self) -> Vec<Vec<Value>> {
        std::mem::take(&mut *self.messages.lock().unwrap())
    }
}

impl Drop for FakeClaude {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

fn handle_conn(stream: UnixStream, out: &Arc<Mutex<Vec<Vec<Value>>>>) {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
    let reader = BufReader::new(stream);
    let mut lines = Vec::new();
    for line in reader.lines() {
        let Ok(line) = line else {
            break;
        };
        if line.is_empty() {
            continue;
        }
        let parsed: Value = serde_json::from_str(&line)
            .unwrap_or_else(|e| panic!("invalid JSON line {line:?}: {e}"));
        lines.push(parsed);
    }
    out.lock().unwrap().push(lines);
}

fn write_claude_session(
    scene: &Scene,
    pid: u32,
    session_id: &str,
    socket: &Path,
    status: &str,
    cwd: &Path,
) {
    let dir = scene.home.join(".claude").join("sessions");
    fs::create_dir_all(&dir).unwrap();
    let body = json!({
        "sessionId": session_id,
        "cwd": cwd,
        "messagingSocketPath": socket,
        "status": status,
        "procStart": 1_700_000_000u64,
    });
    fs::write(dir.join(format!("{pid}.json")), body.to_string()).unwrap();
}

fn claude_hook_env(
    scene: &Scene,
    name: &str,
    payload: &Value,
    messaging: Option<(&Path, &str)>,
) -> Value {
    let mut cmd = Command::new(crate::common::claude_bin());
    cmd.args(["hook", name])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    scene.env(&mut cmd);
    match messaging {
        Some((socket, token)) => {
            cmd.env("CLAUDE_CODE_MESSAGING_SOCKET", socket)
                .env("CLAUDE_CODE_MESSAGING_TOKEN", token);
        }
        None => {
            cmd.env_remove("CLAUDE_CODE_MESSAGING_SOCKET")
                .env_remove("CLAUDE_CODE_MESSAGING_TOKEN");
        }
    }
    let mut child = cmd.spawn().expect("spawn aigit-agent");
    let may_close_early = matches!(name, "PreToolUse" | "before-tool" | "tools/pre-execute");
    common::write_stdin(&mut child, payload.to_string().as_bytes(), may_close_early);
    let out = child.wait_with_output().expect("wait aigit-agent");
    assert!(out.status.success(), "claude hook {name} failed: {out:?}");
    let text = String::from_utf8_lossy(&out.stdout);
    if text.trim().is_empty() {
        Value::Null
    } else {
        serde_json::from_str(text.trim()).expect("claude hook output is JSON")
    }
}

fn claude_session_start(
    scene: &Scene,
    dir: &str,
    session: &str,
    messaging: Option<(&Path, &str)>,
) -> Value {
    let mut payload = common::base(&scene.dir(dir), session, "SessionStart");
    payload["source"] = json!("startup");
    claude_hook_env(scene, "SessionStart", &payload, messaging)
}

fn claude_stop(
    scene: &Scene,
    dir: &str,
    session: &str,
    background_tasks: usize,
    messaging: Option<(&Path, &str)>,
) -> Value {
    let mut payload = common::base(&scene.dir(dir), session, "Stop");
    payload["stop_hook_active"] = json!(false);
    let tasks: Vec<Value> = (0..background_tasks)
        .map(|i| json!({"id": format!("t{i}")}))
        .collect();
    payload["background_tasks"] = json!(tasks);
    claude_hook_env(scene, "Stop", &payload, messaging)
}

fn claude_edit(
    scene: &Scene,
    dir: &str,
    session: &str,
    file: &str,
    text: &str,
    messaging: Option<(&Path, &str)>,
) -> Value {
    let path = scene.write(dir, file, text);
    let payload = common::post_tool(&scene.dir(dir), session, "Edit", json!({"file_path": path}));
    claude_hook_env(scene, "PostToolUse", &payload, messaging)
}

#[test]
fn idle_tell_todo_wakes_claude_with_auth_and_user_lines() {
    let scene = Scene::new("cw-ok", &["a"]);
    let fake = FakeClaude::start();
    let sock = &fake.path;
    let token = "claude-session-token-123";
    let messaging = Some((sock.as_path(), token));

    write_claude_session(&scene, 4242, "sess-c1", sock, "idle", &scene.dir("a"));
    claude_session_start(&scene, "a", "sess-c1", messaging);
    assert!(claude_stop(&scene, "a", "sess-c1", 0, messaging).is_null());
    assert!(scene.agent_status("a")["idle"].is_u64());

    let (code, told) = tell_cmd(
        &scene,
        "a",
        &[
            "--key",
            "test-fail",
            "--todo",
            "--to-responsible",
            "--text",
            "aigit-test：主干坏了，请修",
        ],
    );
    assert_eq!(code, 0, "{told}");
    assert_eq!(told["ok"], true, "{told}");

    let conns = fake.take();
    assert_eq!(conns.len(), 1, "expected one wake connection: {conns:?}");
    let lines = &conns[0];
    assert_eq!(lines.len(), 2, "expected auth + user lines: {lines:?}");
    assert_eq!(lines[0], json!({"type": "auth", "token": token}));
    assert_eq!(
        lines[1],
        json!({
            "type": "user",
            "from": "aigit-agent",
            "message": {
                "role": "user",
                "content": "aigit 转交：aigit-test：主干坏了，请修"
            }
        })
    );

    let st = scene.agent_status("a");
    assert_eq!(st["woken"]["ok"], true, "{st}");
    assert_eq!(st["woken"]["why"], "", "{st}");
    assert!(st["woken"]["at"].is_u64(), "{st}");
    assert!(st["idle"].is_null(), "idle must be cleared: {st}");
    assert_eq!(st["held"], json!([]), "todo must be marked said: {st}");

    // Confirm the delivered content matches what turn end hands over.
    let turn_end_scene = Scene::new("cw-cmp", &["a"]);
    claude_session_start(&turn_end_scene, "a", "sess-cmp", None);
    let _ = tell_cmd(
        &turn_end_scene,
        "a",
        &[
            "--key",
            "test-fail",
            "--todo",
            "--to-responsible",
            "--text",
            "aigit-test：主干坏了，请修",
        ],
    );
    let stop_reply = claude_stop(&turn_end_scene, "a", "sess-cmp", 0, None);
    assert_eq!(
        lines[1]["message"]["content"], stop_reply["reason"],
        "wake text must match turn-end hand-over text"
    );
}

#[test]
fn busy_session_file_does_not_send_and_records_failure() {
    let scene = Scene::new("cw-busy", &["a"]);
    let fake = FakeClaude::start();
    let sock = &fake.path;
    let messaging = Some((sock.as_path(), "tok-busy"));

    write_claude_session(&scene, 5001, "sess-busy", sock, "busy", &scene.dir("a"));
    claude_session_start(&scene, "a", "sess-busy", messaging);
    assert!(claude_stop(&scene, "a", "sess-busy", 0, messaging).is_null());
    assert!(scene.agent_status("a")["idle"].is_u64());

    let (code, told) = tell_cmd(
        &scene,
        "a",
        &[
            "--key",
            "k1",
            "--todo",
            "--to-responsible",
            "--text",
            "aigit-test：正在忙",
        ],
    );
    assert_eq!(code, 0, "{told}");
    assert!(fake.take().is_empty(), "must not send when session is busy");

    let st = scene.agent_status("a");
    assert_eq!(st["woken"]["ok"], false, "{st}");
    assert!(
        st["woken"]["why"].as_str().unwrap().contains("busy"),
        "{st}"
    );
    assert!(st["idle"].is_u64(), "idle stays set on failure: {st}");
    assert_eq!(st["held"].as_array().unwrap().len(), 1, "{st}");
}

#[test]
fn mismatched_session_id_does_not_send_and_records_failure() {
    let scene = Scene::new("cw-sess", &["a"]);
    let fake = FakeClaude::start();
    let sock = &fake.path;
    let messaging = Some((sock.as_path(), "tok-clear"));

    // Session cleared: same socket path, but registration now has a new sessionId.
    write_claude_session(
        &scene,
        5002,
        "sess-after-clear",
        sock,
        "idle",
        &scene.dir("a"),
    );
    claude_session_start(&scene, "a", "sess-before-clear", messaging);
    assert!(claude_stop(&scene, "a", "sess-before-clear", 0, messaging).is_null());

    let (code, told) = tell_cmd(
        &scene,
        "a",
        &[
            "--key",
            "k1",
            "--todo",
            "--to-responsible",
            "--text",
            "aigit-test：会话已清空",
        ],
    );
    assert_eq!(code, 0, "{told}");
    assert!(
        fake.take().is_empty(),
        "must not send when sessionId mismatches"
    );

    let st = scene.agent_status("a");
    assert_eq!(st["woken"]["ok"], false, "{st}");
    assert!(
        st["woken"]["why"].as_str().unwrap().contains("会话号不符"),
        "{st}"
    );
    assert!(st["idle"].is_u64(), "{st}");
    assert_eq!(st["held"].as_array().unwrap().len(), 1, "{st}");
}

#[test]
fn missing_env_vars_does_not_send_and_records_failure() {
    let scene = Scene::new("cw-noenv", &["a"]);
    let fake = FakeClaude::start();
    let sock = &fake.path;

    write_claude_session(&scene, 5003, "sess-noenv", sock, "idle", &scene.dir("a"));
    claude_session_start(&scene, "a", "sess-noenv", None);
    assert!(claude_stop(&scene, "a", "sess-noenv", 0, None).is_null());

    let (code, told) = tell_cmd(
        &scene,
        "a",
        &[
            "--key",
            "k1",
            "--todo",
            "--to-responsible",
            "--text",
            "aigit-test：没环境变量",
        ],
    );
    assert_eq!(code, 0, "{told}");
    assert!(fake.take().is_empty());

    let st = scene.agent_status("a");
    assert_eq!(st["woken"]["ok"], false, "{st}");
    assert!(
        st["woken"]["why"]
            .as_str()
            .unwrap()
            .contains("CLAUDE_CODE_MESSAGING_SOCKET"),
        "{st}"
    );
    assert!(st["idle"].is_u64(), "{st}");
    assert_eq!(st["held"].as_array().unwrap().len(), 1, "{st}");
}

#[test]
fn dead_socket_records_failure_and_keeps_word() {
    let scene = Scene::new("cw-dead", &["a"]);
    let sockets = tempfile::tempdir_in(socket_temp_root()).unwrap();
    let sock = sockets.path().join("dead.sock");
    {
        // Bind and drop without removing the socket file, simulating a stale socket.
        let _listener = UnixListener::bind(&sock).expect("bind temporary socket");
    }
    assert!(sock.exists());

    let messaging = Some((sock.as_path(), "tok-dead"));
    write_claude_session(&scene, 5004, "sess-dead", &sock, "idle", &scene.dir("a"));
    claude_session_start(&scene, "a", "sess-dead", messaging);
    assert!(claude_stop(&scene, "a", "sess-dead", 0, messaging).is_null());

    let (code, told) = tell_cmd(
        &scene,
        "a",
        &[
            "--key",
            "k1",
            "--todo",
            "--to-responsible",
            "--text",
            "aigit-test：没人听",
        ],
    );
    assert_eq!(code, 0, "{told}");

    let st = scene.agent_status("a");
    assert_eq!(st["woken"]["ok"], false, "{st}");
    assert!(!st["woken"]["why"].as_str().unwrap().is_empty(), "{st}");
    assert!(st["idle"].is_u64(), "{st}");
    assert_eq!(st["held"].as_array().unwrap().len(), 1, "{st}");
}

#[test]
fn not_idle_session_does_not_send() {
    let scene = Scene::new("cw-active", &["a"]);
    let fake = FakeClaude::start();
    let sock = &fake.path;
    let messaging = Some((sock.as_path(), "tok-active"));

    write_claude_session(&scene, 5005, "sess-act", sock, "idle", &scene.dir("a"));
    claude_session_start(&scene, "a", "sess-act", messaging);

    // Mid-turn (after PostToolUse, before Stop).
    claude_edit(
        &scene,
        "a",
        "sess-act",
        "f.txt",
        "one\nchanged\nthree\n",
        messaging,
    );
    let (code, told) = tell_cmd(
        &scene,
        "a",
        &[
            "--key",
            "k1",
            "--todo",
            "--to-responsible",
            "--text",
            "aigit-test：回合中",
        ],
    );
    assert_eq!(code, 0, "{told}");
    assert!(fake.take().is_empty());
    let st = scene.agent_status("a");
    assert!(st["idle"].is_null(), "{st}");
    assert!(st["woken"].is_null(), "{st}");
}

#[test]
fn unconfirmed_idle_stop_without_background_tasks_checks_session_and_wakes() {
    let scene = Scene::new("cw-unconfirmed", &["a"]);
    let fake = FakeClaude::start();
    let sock = &fake.path;
    let token = "tok-unconfirmed";
    let messaging = Some((sock.as_path(), token));

    write_claude_session(&scene, 5006, "sess-un", sock, "busy", &scene.dir("a"));
    claude_session_start(&scene, "a", "sess-un", messaging);

    // Stop without `background_tasks` -> TurnDisposition::Unverified (unconfirmed idle).
    let mut stop_payload = common::base(&scene.dir("a"), "sess-un", "Stop");
    stop_payload["stop_hook_active"] = json!(false);
    assert!(claude_hook_env(&scene, "Stop", &stop_payload, messaging).is_null());
    assert!(scene.agent_status("a")["idle"].is_u64());

    // While session file says busy, wake refuses to cut in.
    let (code, told) = tell_cmd(
        &scene,
        "a",
        &[
            "--key",
            "k1",
            "--todo",
            "--to-responsible",
            "--text",
            "aigit-test：不确定闲着",
        ],
    );
    assert_eq!(code, 0, "{told}");
    assert!(fake.take().is_empty());
    let st = scene.agent_status("a");
    assert_eq!(st["woken"]["ok"], false, "{st}");
    assert!(st["idle"].is_u64(), "{st}");

    // Once session file flips to idle, a new tell wakes immediately.
    write_claude_session(&scene, 5006, "sess-un", sock, "idle", &scene.dir("a"));
    let (code, told) = tell_cmd(
        &scene,
        "a",
        &[
            "--key",
            "k1",
            "--todo",
            "--to-responsible",
            "--text",
            "aigit-test：现在闲着了",
        ],
    );
    assert_eq!(code, 0, "{told}");
    let conns = fake.take();
    assert_eq!(conns.len(), 1, "expected wake once idle: {conns:?}");
    assert_eq!(conns[0][0], json!({"type": "auth", "token": token}));
    assert_eq!(
        conns[0][1]["message"]["content"],
        "aigit 转交：aigit-test：现在闲着了"
    );
    let st = scene.agent_status("a");
    assert_eq!(st["woken"]["ok"], true, "{st}");
    assert!(st["idle"].is_null(), "{st}");
}

#[test]
fn claude_wake_persists_claude_config_dir_across_processes() {
    use std::io::{BufRead, BufReader};
    use std::os::unix::net::UnixListener;
    use std::sync::mpsc;

    let scene = Scene::new("claude-cfg-dir", &["a"]);
    let custom_cfg = scene.root.join("my-claude-cfg");
    let sessions_dir = custom_cfg.join("sessions");
    fs::create_dir_all(&sessions_dir).unwrap();
    let sockets = tempfile::tempdir_in(socket_temp_root()).unwrap();
    let sock_path = sockets.path().join("cc.sock");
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
        let mut cmd = common::hook_command("claude", payload["hook_event_name"].as_str().unwrap());
        cmd.stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());
        scene.env(&mut cmd);
        cmd.env("CLAUDE_CODE_MESSAGING_SOCKET", &sock_path)
            .env("CLAUDE_CODE_MESSAGING_TOKEN", "cc-secret")
            .env("CLAUDE_CONFIG_DIR", &custom_cfg);
        let mut child = cmd.spawn().unwrap();
        common::write_stdin(&mut child, payload.to_string().as_bytes(), false);
        assert!(child.wait_with_output().unwrap().status.success());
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

    let mut cmd = std::process::Command::new(common::bin_dir().join("aigit"));
    cmd.arg("-C")
        .arg(scene.dir("a"))
        .args([
            "agent",
            "tell",
            "--key",
            "k",
            "--todo",
            "--to-responsible",
            "--text",
            "cross-proc",
        ])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    scene.env(&mut cmd);
    cmd.env_remove("CLAUDE_CONFIG_DIR");
    assert!(cmd.output().unwrap().status.success());

    let received = msg_rx.recv_timeout(Duration::from_secs(5)).unwrap();
    server.join().unwrap();
    assert_eq!(received.len(), 2, "{received:?}");
    assert_eq!(received[0]["type"], "auth");
    assert_eq!(received[1]["message"]["content"], "aigit 转交：cross-proc");
}

#[test]
fn subagent_stop_after_idle_keeps_idle_and_still_wakes() {
    let scene = Scene::new("cw-substop", &["a"]);
    let fake = FakeClaude::start();
    let sock = &fake.path;
    let token = "tok-substop";
    let messaging = Some((sock.as_path(), token));

    write_claude_session(&scene, 5007, "sess-csub", sock, "idle", &scene.dir("a"));
    claude_session_start(&scene, "a", "sess-csub", messaging);
    let mut prompt = common::base(&scene.dir("a"), "sess-csub", "UserPromptSubmit");
    prompt["prompt"] = json!("dispatch work");
    claude_hook_env(&scene, "UserPromptSubmit", &prompt, messaging);
    assert!(claude_stop(&scene, "a", "sess-csub", 0, messaging).is_null());
    assert!(scene.agent_status("a")["idle"].is_u64());

    let mut sub_stop = common::base(&scene.dir("a"), "sess-csub", "SubagentStop");
    sub_stop["agent_id"] = json!("away-summary-1");
    sub_stop["stop_hook_active"] = json!(false);
    sub_stop["background_tasks"] = json!([]);
    assert!(claude_hook_env(&scene, "SubagentStop", &sub_stop, messaging).is_null());
    assert!(
        scene.agent_status("a")["idle"].is_u64(),
        "SubagentStop must not mark idle main session busy: {}",
        scene.agent_status("a")
    );

    let (code, told) = tell_cmd(
        &scene,
        "a",
        &[
            "--key",
            "dispatch-done",
            "--todo",
            "--to",
            "sess-csub",
            "--text",
            "aigit-card：派工完成",
        ],
    );
    assert_eq!(code, 0, "{told}");
    let conns = fake.take();
    assert_eq!(
        conns.len(),
        1,
        "expected wake after SubagentStop: {conns:?}"
    );
    assert_eq!(conns[0][0], json!({"type": "auth", "token": token}));
    assert_eq!(
        conns[0][1]["message"]["content"],
        "aigit 转交：aigit-card：派工完成"
    );
    let st = scene.agent_status("a");
    assert_eq!(st["woken"]["ok"], true, "{st}");
    assert!(st["idle"].is_null(), "{st}");
    assert_eq!(st["held"], json!([]), "{st}");
}

#[test]
fn compaction_while_idle_keeps_idle_and_still_wakes() {
    let scene = Scene::new("cw-compact", &["a"]);
    let fake = FakeClaude::start();
    let messaging = Some((fake.path.as_path(), "tok-compact"));
    let compact = || {
        let mut start = common::base(&scene.dir("a"), "sess-compact", "SessionStart");
        start["source"] = json!("compact");
        claude_hook_env(&scene, "SessionStart", &start, messaging)
    };
    let pid = 5008;
    write_claude_session(
        &scene,
        pid,
        "sess-compact",
        &fake.path,
        "idle",
        &scene.dir("a"),
    );
    claude_session_start(&scene, "a", "sess-compact", messaging);
    let mut prompt = common::base(&scene.dir("a"), "sess-compact", "UserPromptSubmit");
    prompt["prompt"] = json!("dispatch work");
    claude_hook_env(&scene, "UserPromptSubmit", &prompt, messaging);

    compact();
    let st = scene.agent_status("a");
    assert!(st["idle"].is_null(), "回合中途压缩仍在忙：{st}");

    assert!(claude_stop(&scene, "a", "sess-compact", 0, messaging).is_null());
    compact();
    let st = scene.agent_status("a");
    assert!(st["idle"].is_u64(), "空闲时压缩仍是空闲：{st}");

    let words = [
        "--key",
        "done",
        "--todo",
        "--to",
        "sess-compact",
        "--text",
        "派工完成",
    ];
    let (code, told) = tell_cmd(&scene, "a", &words);
    assert_eq!(code, 0, "{told}");
    let conns = fake.take();
    assert_eq!(conns.len(), 1, "{conns:?}");
    assert_eq!(conns[0][1]["message"]["content"], "aigit 转交：派工完成");
}
