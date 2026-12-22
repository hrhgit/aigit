//! Helpers for wake tests: a local fake agy HTTP server and agy hook payloads.

use super::{Scene, bin_dir};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

pub const WAKE_ENDPOINT: &str =
    "/exa.language_server_pb.LanguageServerService/SendUserCascadeMessage";

#[derive(Clone, Debug)]
pub struct RecordedReq {
    pub method: String,
    pub path: String,
    pub headers: BTreeMap<String, String>,
    pub body: Value,
}

/// A local fake agy HTTP server listening on `127.0.0.1:0`.
pub struct FakeAgy {
    pub port: u16,
    requests: Arc<Mutex<Vec<RecordedReq>>>,
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl FakeAgy {
    pub fn start(expected_token: impl Into<String>) -> FakeAgy {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind fake agy");
        let port = listener.local_addr().unwrap().port();
        listener.set_nonblocking(true).unwrap();
        let requests = Arc::new(Mutex::new(Vec::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let reqs_ref = Arc::clone(&requests);
        let stop_ref = Arc::clone(&stop);
        let expected = expected_token.into();

        let handle = std::thread::spawn(move || {
            while !stop_ref.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((stream, _)) => {
                        stream.set_nonblocking(false).unwrap();
                        handle_conn(stream, &expected, &reqs_ref);
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => break,
                }
            }
        });

        FakeAgy {
            port,
            requests,
            stop,
            handle: Some(handle),
        }
    }

    pub fn take(&self) -> Vec<RecordedReq> {
        std::mem::take(&mut *self.requests.lock().unwrap())
    }

    pub fn count(&self) -> usize {
        self.requests.lock().unwrap().len()
    }
}

impl Drop for FakeAgy {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

fn handle_conn(mut stream: TcpStream, expected: &str, out: &Arc<Mutex<Vec<RecordedReq>>>) {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(30)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(30)));
    let mut reader = BufReader::new(stream.try_clone().unwrap());

    let mut req_line = String::new();
    if reader.read_line(&mut req_line).unwrap_or(0) == 0 {
        return;
    }
    let mut parts = req_line.split_whitespace();
    let method = parts.next().unwrap_or("").to_string();
    let path = parts.next().unwrap_or("").to_string();

    let mut headers = BTreeMap::new();
    let mut len = 0usize;
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" || line == "\n" {
            break;
        }
        if let Some((k, v)) = line.split_once(':') {
            let key = k.trim().to_ascii_lowercase();
            let val = v.trim().to_string();
            if key == "content-length" {
                len = val.parse().unwrap_or(0);
            }
            headers.insert(key, val);
        }
    }

    let mut raw_body = vec![0u8; len];
    let _ = reader.read_exact(&mut raw_body);
    let body: Value = serde_json::from_slice(&raw_body).unwrap_or(Value::Null);

    let authed = headers
        .get("x-antigravity-csrf-token")
        .is_some_and(|t| t == expected);
    out.lock().unwrap().push(RecordedReq {
        method,
        path,
        headers,
        body,
    });

    let (status, resp_body) = if authed {
        ("200 OK", "{}")
    } else {
        (
            "401 Unauthorized",
            r#"{"code":"unauthenticated","message":"unauthenticated: missing CSRF token"}"#,
        )
    };
    let resp = format!(
        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{resp_body}",
        resp_body.len()
    );
    let _ = stream.write_all(resp.as_bytes());
    let _ = stream.flush();
}

pub fn write_agy_log(scene: &Scene, name: &str, session: &str, port: u16) {
    let dir = scene.home.join(".gemini/antigravity-cli/log");
    fs::create_dir_all(&dir).unwrap();
    let content = format!(
        "I0401 12:00:00.000000 1 server.go:1420] Language server listening on random port at 1 for HTTPS (gRPC)\n\
         I0401 12:00:00.001000 1 server.go:1427] Language server listening on random port at {port} for HTTP\n\
         I0401 12:00:01.000000 1 cascade.go:10] cascadeId={session}\n"
    );
    fs::write(dir.join(name), content).unwrap();
}

pub fn agy_hook(scene: &Scene, name: &str, payload: &Value) -> Value {
    let out = scene.host_hook("agy", name, payload);
    assert!(out.status.success(), "agy hook {name} failed: {out:?}");
    let text = String::from_utf8_lossy(&out.stdout);
    let trimmed = text.trim();
    if trimmed.is_empty() {
        Value::Null
    } else {
        serde_json::from_str(trimmed).expect("agy hook returns JSON")
    }
}

pub fn agy_session_start(scene: &Scene, dir: &str, session: &str) -> Value {
    agy_hook(
        scene,
        "SessionStart",
        &json!({
            "hookEventName": "SessionStart",
            "conversationId": session,
            "cwd": scene.dir(dir),
        }),
    )
}

pub fn agy_edit(scene: &Scene, dir: &str, session: &str, file: &str, text: &str) -> Value {
    let path = scene.write(dir, file, text);
    agy_hook(
        scene,
        "PostToolUse",
        &json!({
            "hookEventName": "PostToolUse",
            "conversationId": session,
            "cwd": scene.dir(dir),
            "toolCall": {
                "id": "call-1",
                "name": "write_file",
                "args": {"Path": path}
            },
            "error": ""
        }),
    )
}

pub fn agy_stop(
    scene: &Scene,
    dir: &str,
    session: &str,
    fully_idle: bool,
    continued: bool,
) -> Value {
    agy_hook(
        scene,
        "Stop",
        &json!({
            "hookEventName": "Stop",
            "conversationId": session,
            "cwd": scene.dir(dir),
            "terminationReason": "NO_TOOL_CALL",
            "error": "",
            "fullyIdle": fully_idle,
            "continuationActive": continued
        }),
    )
}

pub fn tell_cmd(scene: &Scene, dir: &str, args: &[&str]) -> (i32, Value) {
    let mut cmd = Command::new(bin_dir().join("aigit"));
    cmd.arg("-C")
        .arg(scene.dir(dir))
        .args(["agent", "tell"])
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    scene.env(&mut cmd);
    let out = cmd.output().expect("run tell");
    if !out.stderr.is_empty() {
        eprintln!("DBG tell stderr: {}", String::from_utf8_lossy(&out.stderr));
    }
    let value = serde_json::from_slice(&out.stdout).unwrap_or_else(|_| {
        panic!(
            "tell {args:?}: {}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        )
    });
    (out.status.code().unwrap_or(-1), value)
}

pub fn wake_token_raw(scene: &Scene, dir: &Path, args: &[&str]) -> (i32, String) {
    let mut cmd = Command::new(bin_dir().join("aigit"));
    cmd.arg("-C")
        .arg(dir)
        .args(["agent", "wake-token"])
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    scene.env(&mut cmd);
    let out = cmd.output().expect("run wake-token");
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).trim().to_string(),
    )
}
