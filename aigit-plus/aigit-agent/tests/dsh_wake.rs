//! Waking an idle dsh session via its local TCP bridge endpoint.

use crate::common;
#[path = "dsh_wake/transport.rs"]
mod transport;
use crate::wake_server;

use common::wake::tell_cmd;
use common::{Scene, bin_dir};
use serde_json::{Value, json};
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

/// A local fake dsh wake TCP server listening on `127.0.0.1:0`.
struct FakeDsh {
    port: u16,
    requests: Arc<Mutex<Vec<Value>>>,
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl FakeDsh {
    fn start(reply: Value) -> FakeDsh {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind fake dsh");
        let port = listener.local_addr().unwrap().port();
        listener.set_nonblocking(true).unwrap();
        let requests = Arc::new(Mutex::new(Vec::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let reqs_ref = Arc::clone(&requests);
        let stop_ref = Arc::clone(&stop);

        let handle = std::thread::spawn(move || {
            while !stop_ref.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((stream, _)) => {
                        // Keep the listener nonblocking while making each
                        // accepted connection's request read blocking.
                        stream.set_nonblocking(false).unwrap();
                        handle_conn(stream, &reply, &reqs_ref);
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => break,
                }
            }
        });

        FakeDsh {
            port,
            requests,
            stop,
            handle: Some(handle),
        }
    }

    fn take(&self) -> Vec<Value> {
        std::mem::take(&mut *self.requests.lock().unwrap())
    }

    fn close(mut self) {
        self.shutdown();
    }

    fn shutdown(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

impl Drop for FakeDsh {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn handle_conn(mut stream: TcpStream, reply: &Value, out: &Arc<Mutex<Vec<Value>>>) {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));
    let mut reader = BufReader::new(stream.try_clone().unwrap());
    let mut line = String::new();
    if reader.read_line(&mut line).unwrap_or(0) == 0 {
        return;
    }
    let body: Value = serde_json::from_str(line.trim()).unwrap_or(Value::Null);
    out.lock().unwrap().push(body);
    let mut resp = reply.to_string();
    resp.push('\n');
    let _ = stream.write_all(resp.as_bytes());
    let _ = stream.flush();
}

fn dsh_hook(scene: &Scene, name: &str, payload: &Value) -> Value {
    let out = scene.host_hook("dsh", name, payload);
    assert!(out.status.success(), "dsh hook {name} failed: {out:?}");
    let text = String::from_utf8_lossy(&out.stdout);
    if text.trim().is_empty() {
        Value::Null
    } else {
        serde_json::from_str(text.trim()).expect("dsh hook returns JSON")
    }
}

fn with_wake(mut payload: Value, wake: Option<(u16, &str)>) -> Value {
    if let Some((port, token)) = wake {
        payload["aigit_wake"] = json!({"port": port, "token": token});
    }
    payload
}

fn dsh_session_start(scene: &Scene, dir: &str, session: &str, wake: Option<(u16, &str)>) -> Value {
    dsh_hook(
        scene,
        "agent/created",
        &with_wake(
            json!({
                "hook": "agent/created",
                "dsh_event": "agent/created",
                "session_id": session,
                "cwd": scene.dir(dir),
                "source": "startup",
            }),
            wake,
        ),
    )
}

fn dsh_edit(
    scene: &Scene,
    dir: &str,
    session: &str,
    file: &str,
    text: &str,
    wake: Option<(u16, &str)>,
) -> Value {
    let path = scene.write(dir, file, text);
    dsh_hook(
        scene,
        "tools/post-execute",
        &with_wake(
            json!({
                "hook": "tools/post-execute",
                "dsh_event": "tools/post-execute",
                "session_id": session,
                "cwd": scene.dir(dir),
                "tool_name": "write",
                "call_id": "call-1",
                "tool_input": {"file_path": path},
                "tool_result": {"is_error": false},
            }),
            wake,
        ),
    )
}

fn dsh_stop(
    scene: &Scene,
    dir: &str,
    session: &str,
    active_jobs: u64,
    continued: bool,
    wake: Option<(u16, &str)>,
) -> Value {
    dsh_hook(
        scene,
        "agent/turn-stopping",
        &with_wake(
            json!({
                "hook": "agent/turn-stopping",
                "dsh_event": "agent/turn-stopping",
                "session_id": session,
                "cwd": scene.dir(dir),
                "turn": 1,
                "stop_reason": "completed",
                "active_jobs": active_jobs,
                "active_subagents": 0,
                "continued": continued,
            }),
            wake,
        ),
    )
}

#[test]
fn idle_tell_todo_wakes_dsh_with_same_text_as_turn_end() {
    let scene = Scene::new("dsh-wake-ok", &["a"]);
    let fake = FakeDsh::start(json!({"ok": true}));
    let wake = Some((fake.port, "secret-token-hex"));

    dsh_session_start(&scene, "a", "session-idle-1", wake);
    assert_eq!(
        dsh_stop(&scene, "a", "session-idle-1", 0, false, wake),
        Value::Null
    );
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

    let reqs = fake.take();
    assert_eq!(reqs.len(), 1, "expected one wake request: {reqs:?}");
    assert_eq!(reqs[0]["token"], "secret-token-hex");
    assert_eq!(reqs[0]["session"], "session-idle-1");
    assert_eq!(reqs[0]["text"], "aigit 转交：aigit-test：主干坏了，请修");

    let st = scene.agent_status("a");
    assert_eq!(st["held"], json!([]), "{st}");
    assert!(st["idle"].is_null(), "{st}");
    assert_eq!(st["woken"]["ok"], true, "{st}");
    assert_eq!(st["woken"]["why"], "", "{st}");
    assert!(st["woken"]["at"].is_u64(), "{st}");
}

#[test]
fn rejected_wake_records_reason_and_keeps_word_and_idle() {
    let scene = Scene::new("dsh-wake-reject", &["a"]);
    let fake = FakeDsh::start(json!({"ok": false, "why": "会话正忙，不打断"}));
    let wake = Some((fake.port, "tok-1"));

    dsh_session_start(&scene, "a", "session-rej", wake);
    assert_eq!(
        dsh_stop(&scene, "a", "session-rej", 0, false, wake),
        Value::Null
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
            "aigit-test：请看下",
        ],
    );
    assert_eq!(code, 0, "{told}");
    assert_eq!(told["ok"], true, "{told}");
    assert_eq!(fake.take().len(), 1);

    let st = scene.agent_status("a");
    assert_eq!(st["woken"]["ok"], false, "{st}");
    assert!(
        st["woken"]["why"]
            .as_str()
            .unwrap()
            .contains("会话正忙，不打断"),
        "{st}"
    );
    assert!(st["idle"].is_u64(), "idle stays set on failure: {st}");
    assert_eq!(st["held"].as_array().unwrap().len(), 1, "{st}");
}

#[test]
fn missing_aigit_wake_records_failure_without_connecting() {
    let scene = Scene::new("dsh-wake-missing", &["a"]);

    dsh_session_start(&scene, "a", "session-no-addr", None);
    assert_eq!(
        dsh_stop(&scene, "a", "session-no-addr", 0, false, None),
        Value::Null
    );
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
            "aigit-test：没入口",
        ],
    );
    assert_eq!(code, 0, "{told}");
    assert_eq!(told["ok"], true, "{told}");

    let st = scene.agent_status("a");
    assert_eq!(st["woken"]["ok"], false, "{st}");
    assert_eq!(
        st["woken"]["why"], "没有 dsh 叫醒入口：dsh 桥接没开入口或者版本太旧",
        "{st}"
    );
    assert!(st["idle"].is_u64(), "{st}");
    assert_eq!(st["held"].as_array().unwrap().len(), 1, "{st}");
}

#[test]
fn closed_endpoint_records_connection_failure() {
    let scene = Scene::new("dsh-wake-closed", &["a"]);
    let fake = FakeDsh::start(json!({"ok": true}));
    let wake = Some((fake.port, "tok-closed"));

    dsh_session_start(&scene, "a", "session-closed", wake);
    assert_eq!(
        dsh_stop(&scene, "a", "session-closed", 0, false, wake),
        Value::Null
    );
    fake.close();

    let (code, told) = tell_cmd(
        &scene,
        "a",
        &[
            "--key",
            "k1",
            "--todo",
            "--to-responsible",
            "--text",
            "aigit-test：dsh 退了",
        ],
    );
    assert_eq!(code, 0, "{told}");
    assert_eq!(told["ok"], true, "{told}");

    let st = scene.agent_status("a");
    assert_eq!(st["woken"]["ok"], false, "{st}");
    assert!(
        st["woken"]["why"]
            .as_str()
            .unwrap()
            .contains("连不上本机 dsh 叫醒入口"),
        "{st}"
    );
    assert!(st["idle"].is_u64(), "{st}");
    assert_eq!(st["held"].as_array().unwrap().len(), 1, "{st}");
}

#[test]
fn busy_dsh_session_does_not_connect() {
    let scene = Scene::new("dsh-wake-busy", &["a"]);
    let fake = FakeDsh::start(json!({"ok": true}));
    let wake = Some((fake.port, "tok-busy"));

    dsh_session_start(&scene, "a", "session-busy", wake);

    // 1. Mid-turn after a tool call.
    dsh_edit(
        &scene,
        "a",
        "session-busy",
        "f.txt",
        "one\nchanged\nthree\n",
        wake,
    );
    tell_cmd(
        &scene,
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
    assert!(fake.take().is_empty());
    assert!(scene.agent_status("a")["idle"].is_null());

    // 2. Turn end with an active background job: the model has stopped, so it
    //    takes the todo now, and once quiet it is idle and can be woken.
    let handed = dsh_stop(&scene, "a", "session-busy", 1, false, wake);
    assert_eq!(handed["action"], "continue", "{handed}");
    assert!(handed["reason"].as_str().unwrap().contains("忙时来了"));
    assert_eq!(
        dsh_stop(&scene, "a", "session-busy", 1, false, wake),
        Value::Null
    );
    assert_eq!(scene.agent_status("a")["idle_confirmed"], false);
    assert!(scene.agent_status("a")["idle"].is_u64());
    tell_cmd(
        &scene,
        "a",
        &[
            "--key",
            "k2",
            "--todo",
            "--to-responsible",
            "--text",
            "aigit-test：后台还在跑",
        ],
    );
    assert_eq!(
        fake.take().len(),
        1,
        "background work must not block waking"
    );

    // 3. Turn end returning continue keeps the session busy.
    let args = [
        "--key",
        "k2b",
        "--todo",
        "--to-responsible",
        "--text",
        "醒来后又来了",
    ];
    tell_cmd(&scene, "a", &args);
    assert!(fake.take().is_empty(), "woken session is busy again");
    let cont2 = dsh_stop(&scene, "a", "session-busy", 0, false, wake);
    assert_eq!(cont2["action"], "continue", "{cont2}");
    assert!(scene.agent_status("a")["idle"].is_null());
    tell_cmd(
        &scene,
        "a",
        &[
            "--key",
            "k3",
            "--todo",
            "--to-responsible",
            "--text",
            "aigit-test：续行中",
        ],
    );
    assert!(fake.take().is_empty());

    // 4. Main hook (`agent/pre-step`) after idle clears idle and does not connect.
    tell_cmd(&scene, "a", &["--key", "k3", "--clear"]);
    assert_eq!(
        dsh_stop(&scene, "a", "session-busy", 0, false, wake),
        Value::Null
    );
    assert!(scene.agent_status("a")["idle"].is_u64());
    dsh_hook(
        &scene,
        "agent/pre-step",
        &with_wake(
            json!({
                "hook": "agent/pre-step",
                "dsh_event": "agent/pre-step",
                "session_id": "session-busy",
                "cwd": scene.dir("a"),
                "turn": 2,
                "step": 1,
            }),
            wake,
        ),
    );
    assert!(scene.agent_status("a")["idle"].is_null());
    tell_cmd(
        &scene,
        "a",
        &[
            "--key",
            "k4",
            "--todo",
            "--to-responsible",
            "--text",
            "aigit-test：主会话又动了",
        ],
    );
    assert!(fake.take().is_empty());
}

#[test]
fn subagent_stop_after_idle_keeps_idle_and_still_wakes() {
    let scene = Scene::new("dsh-wake-substop", &["a"]);
    let fake = FakeDsh::start(json!({"ok": true}));
    let wake = Some((fake.port, "tok-substop"));

    dsh_session_start(&scene, "a", "session-dsub", wake);
    assert_eq!(
        dsh_stop(&scene, "a", "session-dsub", 0, false, wake),
        Value::Null
    );
    assert!(scene.agent_status("a")["idle"].is_u64());

    assert_eq!(
        dsh_hook(
            &scene,
            "agent/turn-stopping",
            &with_wake(
                json!({
                    "hook": "agent/turn-stopping",
                    "dsh_event": "agent/turn-stopping",
                    "session_id": "session-child",
                    "cwd": scene.dir("a"),
                    "origin": "subagent",
                    "subagent": {
                        "id": "session-child",
                        "kind": "reviewer",
                        "parent_is_root": true,
                        "root_session": "session-dsub"
                    },
                    "turn": 1,
                    "stop_reason": "completed",
                    "active_jobs": 0,
                    "active_subagents": 0,
                    "continued": false,
                }),
                wake,
            ),
        ),
        Value::Null
    );
    assert!(
        scene.agent_status("a")["idle"].is_u64(),
        "subagent turn-stopping must not clear main idle: {}",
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
            "session-dsub",
            "--text",
            "aigit-card：派工完成",
        ],
    );
    assert_eq!(code, 0, "{told}");
    let reqs = fake.take();
    assert_eq!(reqs.len(), 1, "expected wake after subagent stop: {reqs:?}");
    assert_eq!(reqs[0]["session"], "session-dsub");
    assert_eq!(reqs[0]["text"], "aigit 转交：aigit-card：派工完成");
    let st = scene.agent_status("a");
    assert_eq!(st["woken"]["ok"], true, "{st}");
    assert!(st["idle"].is_null(), "{st}");
    assert_eq!(st["held"], json!([]), "{st}");
}

#[test]
fn dsh_js_bridge_wake_server_validates_and_calls_followup() {
    let test_file = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("hosts/dsh/test/wake.test.mjs");
    let out = Command::new("node")
        .args(["--test"])
        .arg(&test_file)
        .output()
        .expect("run node bridge wake test");
    assert!(
        out.status.success(),
        "node bridge wake test failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn e2e_dsh_js_bridge_woken_by_aigit_agent_tell() {
    let scene = Scene::new("dsh-bridge-wake-e2e", &["a"]);
    let plugin_module = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("hosts/dsh/lib/index.js");
    let script_path = scene.root.join("test-wake-e2e.mjs");
    let work_dir = scene.dir("a");
    let aigit_exe = bin_dir().join("aigit");

    let script = r#"
import assert from 'node:assert/strict'
import { spawn } from 'node:child_process'
import { pathToFileURL } from 'node:url'

const [pluginPath, dshExe, aigitExe, workDir] = process.argv.slice(2)
const plugin = await import(pathToFileURL(pluginPath).href)

const handlers = new Map()
const agentsMap = new Map()
const ctx = {
  on(event, fn) { handlers.set(event, fn) },
  get(key) {
    if (key === 'agents') {
      return {
        get(id) { return agentsMap.get(id) },
        list() { return [...agentsMap.values()] },
        isOwnedBy() { return false },
      }
    }
    if (key === 'jobs') return { list() { return [] } }
    return undefined
  },
}
plugin.apply(ctx, { executable: dshExe })

const followups = []
const session = { id: 'session-e2e-wake', header: { cwd: workDir }, seq: 0, eventAt() { return undefined } }
const agent = {
  id: session.id,
  status: 'idle',
  session,
  ctx: { on() { return () => {} } },
  inject() {},
  steer() {},
  followup(msg) {
    agent.status = 'running'
    followups.push(msg)
  },
}
agentsMap.set(session.id, agent)

await handlers.get('agent/created')({ agent, source: 'startup' })
await handlers.get('agent/turn-stopping')({ agent, turn: 1 })

const tellOut = await new Promise((resolve, reject) => {
  const child = spawn(
    aigitExe,
    ['-C', workDir, 'agent', 'tell', '--key', 'k1', '--todo', '--to-responsible', '--text', 'aigit-test：从真桥接叫醒'],
    { stdio: ['ignore', 'pipe', 'pipe'] },
  )
  let stdout = ''
  let stderr = ''
  child.stdout.setEncoding('utf8')
  child.stderr.setEncoding('utf8')
  child.stdout.on('data', d => { stdout += d })
  child.stderr.on('data', d => { stderr += d })
  child.on('error', reject)
  child.on('close', code => resolve({ code, stdout, stderr }))
})

assert.equal(tellOut.code, 0, tellOut.stderr)
assert.equal(JSON.parse(tellOut.stdout).ok, true)
assert.equal(followups.length, 1)
assert.equal(followups[0].role, 'user')
assert.deepEqual(followups[0].source, { kind: 'aigit' })
assert.equal(followups[0].content[0].text, 'aigit 转交：aigit-test：从真桥接叫醒')
"#;
    fs::write(&script_path, script).unwrap();

    let mut cmd = Command::new("node");
    cmd.arg(&script_path)
        .arg(&plugin_module)
        .arg(common::dsh_bin())
        .arg(&aigit_exe)
        .arg(&work_dir);
    scene.env(&mut cmd);
    let out = cmd.output().expect("run node e2e wake test");
    assert!(
        out.status.success(),
        "node e2e wake test failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );

    let session = &scene.state("a")["session"];
    assert_eq!(session["host"], "dsh");
    assert_eq!(session["id"], "session-e2e-wake");
    assert_eq!(session["binding"]["version"], 1);
    let st = scene.agent_status("a");
    assert_eq!(st["woken"]["ok"], true, "{st}");
    assert!(st["idle"].is_null(), "{st}");
    assert_eq!(st["held"], json!([]), "{st}");
}
