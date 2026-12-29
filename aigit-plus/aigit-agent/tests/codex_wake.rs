//! Integration tests for waking an idle Codex session via `codex queue`.

use crate::common;
#[path = "codex_wake/timeout.rs"]
mod timeout;

use common::Scene;
use serde_json::{Value, json};
use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

#[derive(Debug, PartialEq, Eq)]
struct RecordedCall {
    codex_home: String,
    args: Vec<String>,
}

struct FakeCodex {
    bin_dir: PathBuf,
    log_path: PathBuf,
    exit_path: PathBuf,
    stderr_path: PathBuf,
}

impl FakeCodex {
    fn in_scene(scene: &Scene) -> Self {
        let bin_dir = scene.root.join("fake-codex-bin");
        fs::create_dir_all(&bin_dir).unwrap();
        let log_path = scene.root.join("fake-codex.log");
        let exit_path = scene.root.join("fake-codex.exit");
        let stderr_path = scene.root.join("fake-codex.stderr");
        let script = bin_dir.join("codex");
        let esc = |p: &Path| p.to_string_lossy().replace('\'', "'\\''");
        let body = format!(
            "#!/bin/sh\n\
             out='{}'\n\
             printf 'CODEX_HOME=%s\\0' \"${{CODEX_HOME:-}}\" >> \"$out\"\n\
             for arg in \"$@\"; do\n\
               printf 'ARG=%s\\0' \"$arg\" >> \"$out\"\n\
             done\n\
             printf 'END\\0' >> \"$out\"\n\
             if [ -f '{}' ]; then\n\
               cat '{}' >&2\n\
             fi\n\
             code=0\n\
             if [ -f '{}' ]; then\n\
               code=$(cat '{}')\n\
             fi\n\
             exit \"$code\"\n",
            esc(&log_path),
            esc(&stderr_path),
            esc(&stderr_path),
            esc(&exit_path),
            esc(&exit_path),
        );
        fs::write(&script, body).unwrap();
        let status = Command::new("chmod")
            .arg("+x")
            .arg(&script)
            .status()
            .expect("chmod fake codex");
        assert!(status.success(), "chmod +x fake codex failed");
        Self {
            bin_dir,
            log_path,
            exit_path,
            stderr_path,
        }
    }

    fn set_failure(&self, code: i32, stderr: &str) {
        fs::write(&self.exit_path, code.to_string()).unwrap();
        fs::write(&self.stderr_path, stderr).unwrap();
    }

    fn calls(&self) -> Vec<RecordedCall> {
        let Ok(raw) = fs::read(&self.log_path) else {
            return Vec::new();
        };
        let mut calls = Vec::new();
        let mut codex_home = String::new();
        let mut args = Vec::new();
        for field in raw.split(|&b| b == 0).filter(|s| !s.is_empty()) {
            let text = String::from_utf8_lossy(field);
            if let Some(val) = text.strip_prefix("CODEX_HOME=") {
                codex_home = val.to_string();
                args.clear();
            } else if let Some(arg) = text.strip_prefix("ARG=") {
                args.push(arg.to_string());
            } else if text == "END" {
                calls.push(RecordedCall {
                    codex_home: std::mem::take(&mut codex_home),
                    args: std::mem::take(&mut args),
                });
            }
        }
        calls
    }
}

#[test]
fn direct_steer_requires_a_server_and_only_explicit_queue_can_resume() {
    let scene = Scene::new("direct-message", &["a"]);
    let fake = FakeCodex::in_scene(&scene);
    let session = "018fa7a3-77c6-7000-8000-0123456789ab";
    let run = |op: &str, host: &str| {
        let mut cmd = Command::new(common::bin_dir().join("aigit"));
        scene.env(&mut cmd);
        let out = cmd
            .current_dir(scene.dir("a"))
            .args(["agent", op, host, session, "--text", "--help", "--json"])
            .env(
                "PATH",
                common::test_path([fake.bin_dir.clone(), common::bin_dir()]),
            )
            .env("CODEX_HOME", &scene.home)
            .env_remove("AIGIT_CODEX_APP_SERVER")
            .output()
            .unwrap();
        let reply: Value =
            serde_json::from_slice(&out.stdout).unwrap_or_else(|_| panic!("{out:?}"));
        assert_eq!(out.status.success(), reply["ok"] == true);
        reply
    };
    assert_eq!(run("steer", "claude")["error"], "steer_unsupported");
    assert_eq!(run("steer", "codex")["error"], "server_unavailable");
    assert!(fake.calls().is_empty());
    assert_eq!(run("queue", "codex"), json!({"ok":true, "queued":true}));
    let calls = fake.calls();
    assert_eq!(calls.len(), 1);
    assert_eq!(
        calls[0].args,
        [
            "queue",
            "--thread",
            session,
            "--message",
            "--help",
            "--resume"
        ]
    );
}

fn hold_writer_lock(codex_home: &Path, session: &str) -> File {
    let locks = codex_home.join("thread-writer-locks");
    fs::create_dir_all(&locks).unwrap();
    let path = locks.join(format!("{session}.lock"));
    let file = File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&path)
        .unwrap();
    file.lock().unwrap();
    file
}

fn codex_hook(scene: &Scene, name: &str, payload: &Value) -> Value {
    let out = scene.host_hook("codex", name, payload);
    assert!(out.status.success(), "codex hook {name} failed: {out:?}");
    let text = String::from_utf8_lossy(&out.stdout);
    if text.trim().is_empty() {
        Value::Null
    } else {
        serde_json::from_str(text.trim()).expect("codex hook returns JSON")
    }
}

fn codex_session_start(scene: &Scene, dir: &str, session: &str, transcript: &Path) -> Value {
    codex_hook(
        scene,
        "SessionStart",
        &json!({
            "hook_event_name": "SessionStart",
            "session_id": session,
            "cwd": scene.dir(dir),
            "transcript_path": transcript,
            "source": "startup"
        }),
    )
}

fn codex_stop(scene: &Scene, dir: &str, session: &str, background: Option<usize>) -> Value {
    let mut payload = json!({
        "hook_event_name": "Stop",
        "session_id": session,
        "cwd": scene.dir(dir),
        "stop_hook_active": false,
    });
    if let Some(n) = background {
        let tasks: Vec<Value> = (0..n).map(|i| json!({"id": format!("bg-{i}")})).collect();
        payload["background_tasks"] = json!(tasks);
    }
    codex_hook(scene, "Stop", &payload)
}

fn codex_edit(scene: &Scene, dir: &str, session: &str, file: &str, text: &str) -> Value {
    let path = scene.write(dir, file, text);
    codex_hook(
        scene,
        "PostToolUse",
        &json!({
            "hook_event_name": "PostToolUse",
            "session_id": session,
            "cwd": scene.dir(dir),
            "tool_name": "Write",
            "tool_use_id": "call-1",
            "tool_input": {"file_path": path},
            "tool_response": {"success": true}
        }),
    )
}

fn tell_with_fake_codex(scene: &Scene, fake: &FakeCodex, dir: &str, args: &[&str]) -> (i32, Value) {
    let mut cmd = Command::new(common::bin_dir().join("aigit"));
    cmd.arg("-C")
        .arg(scene.dir(dir))
        .args(["agent", "tell"])
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    scene.env(&mut cmd);
    cmd.env(
        "PATH",
        common::test_path([fake.bin_dir.clone(), common::bin_dir()]),
    )
    .env_remove("CODEX_HOME");
    let out = cmd.output().expect("run aigit agent tell");
    let value = serde_json::from_slice(&out.stdout).unwrap_or_else(|_| {
        panic!(
            "tell {args:?}: {}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        )
    });
    (out.status.code().unwrap_or(-1), value)
}

fn transcript_under(codex_home: &Path, session: &str) -> PathBuf {
    codex_home
        .join("sessions")
        .join("2026")
        .join("12")
        .join("07")
        .join(format!("rollout-{session}.jsonl"))
}

#[test]
fn idle_codex_tell_todo_wakes_with_inferred_codex_home_and_marks_said() {
    let scene = Scene::new("codex-wake-ok", &["a"]);
    let fake = FakeCodex::in_scene(&scene);
    let codex_home = scene.root.join("custom-codex-home");
    let session = "thr-idle-1";
    let _lock = hold_writer_lock(&codex_home, session);

    let transcript = transcript_under(&codex_home, session);
    codex_session_start(&scene, "a", session, &transcript);
    assert_eq!(codex_stop(&scene, "a", session, None), Value::Null);
    assert!(scene.agent_status("a")["idle"].is_u64());

    let (code, told) = tell_with_fake_codex(
        &scene,
        &fake,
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

    let calls = fake.calls();
    assert_eq!(
        calls,
        vec![RecordedCall {
            codex_home: codex_home.to_string_lossy().into_owned(),
            args: vec![
                "queue".into(),
                "--thread".into(),
                session.into(),
                "--message".into(),
                "aigit 转交：aigit-test：主干坏了，请修".into(),
            ],
        }]
    );

    let st = scene.agent_status("a");
    assert_eq!(st["woken"]["ok"], true, "{st}");
    assert_eq!(st["woken"]["why"], "", "{st}");
    assert!(st["woken"]["at"].is_u64(), "{st}");
    assert!(st["idle"].is_null(), "{st}");
    assert_eq!(st["held"], json!([]), "{st}");
}

#[test]
fn missing_or_unlocked_lock_file_skips_codex_and_keeps_word() {
    let scene = Scene::new("codex-wake-dead", &["a"]);
    let fake = FakeCodex::in_scene(&scene);
    let codex_home = scene.root.join("codex-home-dead");
    let session = "thr-dead-1";

    codex_session_start(
        &scene,
        "a",
        session,
        &transcript_under(&codex_home, session),
    );
    assert_eq!(codex_stop(&scene, "a", session, None), Value::Null);
    assert!(scene.agent_status("a")["idle"].is_u64());

    // 1. Lock file does not exist -> do not invoke codex, keep word and idle.
    let (code, told) = tell_with_fake_codex(
        &scene,
        &fake,
        "a",
        &[
            "--key",
            "k1",
            "--todo",
            "--to-responsible",
            "--text",
            "aigit-test：会话不在",
        ],
    );
    assert_eq!(code, 0, "{told}");
    assert_eq!(told["ok"], true, "{told}");
    assert!(fake.calls().is_empty(), "must not run codex without lock");
    let st = scene.agent_status("a");
    assert_eq!(st["woken"]["ok"], false, "{st}");
    assert!(
        st["woken"]["why"].as_str().unwrap().contains("锁文件"),
        "{st}"
    );
    assert!(st["idle"].is_u64(), "idle stays set on failure: {st}");
    assert_eq!(st["held"].as_array().unwrap().len(), 1, "{st}");

    // 2. Lock file exists but is not exclusively locked -> still do not invoke codex.
    let locks = codex_home.join("thread-writer-locks");
    fs::create_dir_all(&locks).unwrap();
    fs::write(locks.join(format!("{session}.lock")), "").unwrap();

    let (code, told) = tell_with_fake_codex(
        &scene,
        &fake,
        "a",
        &[
            "--key",
            "k1",
            "--todo",
            "--to-responsible",
            "--text",
            "aigit-test：锁没被占",
        ],
    );
    assert_eq!(code, 0, "{told}");
    assert!(
        fake.calls().is_empty(),
        "must not run codex when lock is free"
    );
    let st = scene.agent_status("a");
    assert_eq!(st["woken"]["ok"], false, "{st}");
    assert!(
        st["woken"]["why"].as_str().unwrap().contains("未被占用"),
        "{st}"
    );
    assert!(st["idle"].is_u64(), "{st}");
    assert_eq!(st["held"].as_array().unwrap().len(), 1, "{st}");
}

#[test]
fn nonzero_codex_exit_records_stderr_reason_and_keeps_word() {
    let scene = Scene::new("codex-wake-err", &["a"]);
    let fake = FakeCodex::in_scene(&scene);
    fake.set_failure(
        2,
        "Error: failed to load configuration\ncaused by: bad config.toml\nthird line ignored\n",
    );
    let codex_home = scene.root.join("codex-home-err");
    let session = "thr-err-1";
    let _lock = hold_writer_lock(&codex_home, session);

    codex_session_start(
        &scene,
        "a",
        session,
        &transcript_under(&codex_home, session),
    );
    assert_eq!(codex_stop(&scene, "a", session, None), Value::Null);

    let (code, told) = tell_with_fake_codex(
        &scene,
        &fake,
        "a",
        &[
            "--key",
            "k1",
            "--todo",
            "--to-responsible",
            "--text",
            "aigit-test：队列报错",
        ],
    );
    assert_eq!(code, 0, "{told}");
    assert_eq!(told["ok"], true, "{told}");
    assert_eq!(fake.calls().len(), 1);

    let st = scene.agent_status("a");
    assert_eq!(st["woken"]["ok"], false, "{st}");
    let why = st["woken"]["why"].as_str().unwrap();
    assert!(why.starts_with("codex queue 失败："), "{why}");
    assert!(why.contains("Error: failed to load configuration"), "{why}");
    assert!(why.contains("caused by: bad config.toml"), "{why}");
    assert!(!why.contains("third line ignored"), "{why}");
    assert_eq!(st["held"][0]["wake_unconfirmed"], false, "{st}");
    assert!(st["idle"].is_u64(), "idle stays set on failure: {st}");
    assert_eq!(st["held"].as_array().unwrap().len(), 1, "{st}");
}

#[test]
fn app_server_socket_adds_remote_unix_flag() {
    let scene = Scene::new("codex-wake-remote", &["a"]);
    let fake = FakeCodex::in_scene(&scene);
    let sockets = tempfile::tempdir_in(aigit_plugin_kit::testing::socket_temp_root()).unwrap();
    let codex_home = sockets.path();
    let session = "thr-daemon-1";
    let _lock = hold_writer_lock(codex_home, session);

    let sock_dir = codex_home.join("app-server-control");
    fs::create_dir_all(&sock_dir).unwrap();
    let sock_path = sock_dir.join("app-server-control.sock");
    // Stale regular file at the socket path must NOT trigger `--remote unix://`.
    fs::write(&sock_path, "").unwrap();

    codex_session_start(&scene, "a", session, &transcript_under(codex_home, session));
    assert_eq!(codex_stop(&scene, "a", session, None), Value::Null);

    let (code, told) = tell_with_fake_codex(
        &scene,
        &fake,
        "a",
        &[
            "--key",
            "k0",
            "--todo",
            "--to-responsible",
            "--text",
            "aigit-test：坏 socket",
        ],
    );
    assert_eq!(code, 0, "{told}");
    let stale_calls = fake.calls();
    assert_eq!(
        stale_calls,
        vec![RecordedCall {
            codex_home: codex_home.to_string_lossy().into_owned(),
            args: vec![
                "queue".into(),
                "--thread".into(),
                session.into(),
                "--message".into(),
                "aigit 转交：aigit-test：坏 socket".into(),
            ],
        }]
    );

    // Live listening Unix socket DOES trigger `--remote unix://`.
    #[cfg(unix)]
    {
        use std::os::unix::net::UnixListener;
        let _ = fs::remove_file(&sock_path);
        let _listener = UnixListener::bind(&sock_path).expect("bind live control socket");
        let _ = fs::remove_file(&fake.log_path);
        assert_eq!(codex_stop(&scene, "a", session, None), Value::Null);

        let (code, told) = tell_with_fake_codex(
            &scene,
            &fake,
            "a",
            &[
                "--key",
                "k1",
                "--todo",
                "--to-responsible",
                "--text",
                "aigit-test：走 daemon",
            ],
        );
        assert_eq!(code, 0, "{told}");

        let calls = fake.calls();
        assert_eq!(
            calls,
            vec![RecordedCall {
                codex_home: codex_home.to_string_lossy().into_owned(),
                args: vec![
                    "queue".into(),
                    "--thread".into(),
                    session.into(),
                    "--message".into(),
                    "aigit 转交：aigit-test：走 daemon".into(),
                    "--remote".into(),
                    "unix://".into(),
                ],
            }]
        );
        let st = scene.agent_status("a");
        assert_eq!(st["woken"]["ok"], true, "{st}");
        assert!(st["idle"].is_null(), "{st}");
        assert_eq!(st["held"], json!([]), "{st}");
    }
}

#[test]
fn busy_codex_session_does_not_wake() {
    let scene = Scene::new("codex-wake-busy", &["a"]);
    let fake = FakeCodex::in_scene(&scene);
    let codex_home = scene.root.join("codex-home-busy");
    let session = "thr-busy-1";
    let _lock = hold_writer_lock(&codex_home, session);

    codex_session_start(
        &scene,
        "a",
        session,
        &transcript_under(&codex_home, session),
    );

    // 1. Mid-turn (after PostToolUse): not idle.
    codex_edit(&scene, "a", session, "f.txt", "one\nchanged\nthree\n");
    tell_with_fake_codex(
        &scene,
        &fake,
        "a",
        &[
            "--key",
            "k1",
            "--todo",
            "--to-responsible",
            "--text",
            "aigit-test：忙时来了",
        ],
    );
    assert!(fake.calls().is_empty());
    assert!(scene.agent_status("a")["idle"].is_null());

    // 2. Stop that hands over k1 (decision: block -> continuing): not idle.
    let cont = codex_stop(&scene, "a", session, Some(0));
    assert_eq!(cont["decision"], "block", "{cont}");
    assert!(scene.agent_status("a")["idle"].is_null());
    tell_with_fake_codex(
        &scene,
        &fake,
        "a",
        &[
            "--key",
            "k2",
            "--todo",
            "--to-responsible",
            "--text",
            "aigit-test：续行中",
        ],
    );
    assert!(fake.calls().is_empty());

    // 3. Stop with active background tasks: the model has stopped, so it is idle
    //    (unconfirmed) and can be woken.
    tell_with_fake_codex(&scene, &fake, "a", &["--key", "k2", "--clear"]);
    assert_eq!(codex_stop(&scene, "a", session, Some(1)), Value::Null);
    let st = scene.agent_status("a");
    assert!(st["idle"].is_u64(), "{st}");
    assert_eq!(st["idle_confirmed"], false, "{st}");
    tell_with_fake_codex(
        &scene,
        &fake,
        "a",
        &[
            "--key",
            "k3",
            "--todo",
            "--to-responsible",
            "--text",
            "aigit-test：后台还在跑",
        ],
    );
    assert_eq!(fake.calls().len(), 1);
    assert_eq!(scene.agent_status("a")["woken"]["ok"], true);

    // 4. Interrupt (Failed): not idle.
    assert_eq!(
        codex_hook(
            &scene,
            "Interrupt",
            &json!({
                "hook_event_name": "Interrupt",
                "session_id": session,
                "cwd": scene.dir("a")
            })
        ),
        Value::Null
    );
    assert!(scene.agent_status("a")["idle"].is_null());
    tell_with_fake_codex(
        &scene,
        &fake,
        "a",
        &[
            "--key",
            "k4",
            "--todo",
            "--to-responsible",
            "--text",
            "aigit-test：刚被打断",
        ],
    );
    assert_eq!(fake.calls().len(), 1, "an interrupted session is not woken");
}

#[test]
fn ephemeral_or_missing_sessions_transcript_refuses_wake_without_home_fallback() {
    let scene = Scene::new("codex-wake-ephemeral", &["a"]);
    let fake = FakeCodex::in_scene(&scene);
    let default_home = scene.home.join(".codex");
    let session = "thr-ephemeral-1";
    let _lock = hold_writer_lock(&default_home, session);

    codex_session_start(&scene, "a", session, Path::new("/tmp/rollout.jsonl"));
    assert_eq!(codex_stop(&scene, "a", session, None), Value::Null);

    let (code, told) = tell_with_fake_codex(
        &scene,
        &fake,
        "a",
        &[
            "--key",
            "k1",
            "--todo",
            "--to-responsible",
            "--text",
            "aigit-test：临时会话",
        ],
    );
    assert_eq!(code, 0, "{told}");
    assert!(
        fake.calls().is_empty(),
        "ephemeral Codex session must never fall back to $HOME/.codex or CODEX_HOME"
    );
    let st = scene.agent_status("a");
    assert_eq!(st["woken"]["ok"], false, "{st}");
    assert!(
        st["woken"]["why"].as_str().unwrap().contains("叫不醒"),
        "{st}"
    );
}

#[test]
fn subagent_stop_after_idle_keeps_idle_and_still_wakes() {
    let scene = Scene::new("codex-wake-substop", &["a"]);
    let fake = FakeCodex::in_scene(&scene);
    let codex_home = scene.root.join("codex-home-substop");
    let session = "thr-substop-1";
    let _lock = hold_writer_lock(&codex_home, session);

    codex_session_start(
        &scene,
        "a",
        session,
        &transcript_under(&codex_home, session),
    );
    assert_eq!(codex_stop(&scene, "a", session, Some(0)), Value::Null);
    assert!(scene.agent_status("a")["idle"].is_u64());

    assert_eq!(
        codex_hook(
            &scene,
            "SubagentStop",
            &json!({
                "hook_event_name": "SubagentStop",
                "session_id": session,
                "agent_id": "sub-1",
                "cwd": scene.dir("a"),
                "stop_hook_active": false,
                "background_tasks": [],
            }),
        ),
        Value::Null
    );
    assert!(
        scene.agent_status("a")["idle"].is_u64(),
        "SubagentStop must not mark idle Codex session busy: {}",
        scene.agent_status("a")
    );

    let (code, told) = tell_with_fake_codex(
        &scene,
        &fake,
        "a",
        &[
            "--key",
            "dispatch-done",
            "--todo",
            "--to",
            session,
            "--text",
            "aigit-card：派工完成",
        ],
    );
    assert_eq!(code, 0, "{told}");
    let calls = fake.calls();
    assert_eq!(calls.len(), 1, "expected codex queue wake: {calls:?}");
    assert_eq!(
        calls[0].args,
        vec![
            "queue",
            "--thread",
            session,
            "--message",
            "aigit 转交：aigit-card：派工完成",
        ]
    );
    let st = scene.agent_status("a");
    assert_eq!(st["woken"]["ok"], true, "{st}");
    assert!(st["idle"].is_null(), "{st}");
    assert_eq!(st["held"], json!([]), "{st}");
}
