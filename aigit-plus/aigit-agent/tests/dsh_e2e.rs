//! End-to-end binary hook flow, JS plugin bridge, and offline verification of `hosts/dsh/`.
mod common;

use aigit_agent::contract::{HookEvent, Moment, Reply};
use serde_json::{Value, json};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};

static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

struct TempSandbox {
    root: PathBuf,
}

impl TempSandbox {
    fn new(label: &str) -> Self {
        let base = if let Some(dir) = std::env::var_os("TMPDIR") {
            PathBuf::from(dir)
        } else if Path::new("/dev/shm/aigit-agent-ws").is_dir() {
            PathBuf::from("/dev/shm/aigit-agent-ws/tmp-dsh")
        } else {
            std::env::temp_dir()
        };
        let id = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let root = base.join(format!(
            "aigit-dsh-test-{}-{}-{id}",
            std::process::id(),
            label
        ));
        fs::create_dir_all(&root).expect("create temp sandbox");
        Self { root }
    }

    fn apply_isolated_env(&self, cmd: &mut Command) {
        let home = self.root.join("home");
        let dsh_home = self.root.join("dsh-home");
        let agents_home = self.root.join("agents-home");
        let xdg_config = self.root.join("xdg-config");
        let xdg_cache = self.root.join("xdg-cache");
        let xdg_data = self.root.join("xdg-data");
        let pnpm_home = self.root.join("pnpm-home");
        let npm_cache = self.root.join("npm-cache");
        let tmp = self.root.join("tmp");
        for dir in [
            &home,
            &dsh_home,
            &agents_home,
            &xdg_config,
            &xdg_cache,
            &xdg_data,
            &pnpm_home,
            &npm_cache,
            &tmp,
        ] {
            fs::create_dir_all(dir).expect("create isolated env subdir");
        }
        cmd.env("HOME", &home)
            .env("DSH_HOME", &dsh_home)
            .env("DSH_AGENTS_HOME", &agents_home)
            .env("XDG_CONFIG_HOME", &xdg_config)
            .env("XDG_CACHE_HOME", &xdg_cache)
            .env("XDG_DATA_HOME", &xdg_data)
            .env("PNPM_HOME", &pnpm_home)
            .env("npm_config_cache", &npm_cache)
            .env("TMPDIR", &tmp);
    }
}

impl Drop for TempSandbox {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn package_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("hosts/dsh")
}

// ---------------------------------------------------------------------------
// 7. End-to-end: `aigit-agent` binary + `hosts/dsh` JS plugin bridge
// ---------------------------------------------------------------------------

#[test]
fn e2e_aigit_agent_binary_logs_event_and_renders_reply() {
    let sandbox = TempSandbox::new("e2e-cli");
    let log_path = sandbox.root.join("events.jsonl");
    let exe = env!("CARGO_BIN_EXE_aigit-agent");

    let payload = json!({
        "hook": "before-tool",
        "dsh_event": "tools/pre-execute",
        "session_id": "session-e2e-1",
        "cwd": "/work/demo",
        "tool_name": "edit",
        "call_id": "call-e2e-1",
        "tool_input": {
            "file_path": "src/main.rs",
            "old_string": "fn a()",
            "new_string": "fn b()"
        }
    });
    let reply_env = serde_json::to_string(&Reply::Context {
        text: "src/main.rs 正和主干冲突".into(),
    })
    .unwrap();

    let mut cmd = Command::new(exe);
    sandbox.apply_isolated_env(&mut cmd);
    let mut child = cmd
        .args(["hook", "dsh", "before-tool"])
        .env("AIGIT_AGENT_LOG", &log_path)
        .env("AIGIT_AGENT_REPLY", &reply_env)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn aigit-agent");

    child
        .stdin
        .take()
        .unwrap()
        .write_all(payload.to_string().as_bytes())
        .expect("write payload");
    let output = child.wait_with_output().expect("wait aigit-agent");

    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(output.stderr.is_empty());

    let stdout_json: Value = serde_json::from_slice(&output.stdout).expect("stdout JSON");
    assert_eq!(
        stdout_json,
        json!({"action": "context", "text": "src/main.rs 正和主干冲突"})
    );

    let logged_line = fs::read_to_string(&log_path).expect("read AIGIT_AGENT_LOG");
    let logged_event: HookEvent =
        serde_json::from_str(logged_line.trim()).expect("parse logged HookEvent");
    assert_eq!(logged_event.host, "dsh");
    assert_eq!(logged_event.moment, Moment::BeforeTool);
    assert_eq!(logged_event.session.as_deref(), Some("session-e2e-1"));
    assert_eq!(logged_event.cwd.as_deref(), Some(Path::new("/work/demo")));
    assert_eq!(
        logged_event.tool.as_ref().unwrap().writes,
        Some(vec![PathBuf::from("src/main.rs")])
    );
}

#[test]
fn e2e_dsh_js_plugin_drives_aigit_agent_binary() {
    let sandbox = TempSandbox::new("e2e-node-bridge");
    let log_path = sandbox.root.join("bridge-events.jsonl");
    let work_dir = sandbox.root.join("worktree");
    fs::create_dir_all(&work_dir).unwrap();

    let exe = env!("CARGO_BIN_EXE_aigit-agent");
    let plugin_module = package_dir().join("lib/index.js");
    let script_path = sandbox.root.join("drive.mjs");

    // 用真实 Node 加载 hosts/dsh/lib/index.js，驱动各 Cordis 事件与真实 aigit-agent 进程交互。
    let script = r#"
import assert from 'node:assert/strict'
import { pathToFileURL } from 'node:url'

const [pluginPath, exe, workDir] = process.argv.slice(2)
const plugin = await import(pathToFileURL(pluginPath).href)

const handlers = new Map()
const ctx = {
  on(event, fn) { handlers.set(event, fn) },
  get() { return undefined },
}
plugin.apply(ctx, { executable: exe })

const injected = []
const steered = []
const session = { id: 'session-js-1', header: { cwd: workDir } }
const agent = {
  id: session.id,
  session,
  inject(msg) { injected.push(msg.content[0].text) },
  steer(msg) { steered.push(msg.content[0].text) },
}
const childSession = {
  id: 'session-child-1',
  header: { cwd: workDir, origin: 'subagent', agentPreset: 'reviewer' },
}
const childAgent = { id: childSession.id, session: childSession }

// 1. SessionStart -> Context via agent.inject
process.env.AIGIT_AGENT_REPLY = JSON.stringify({ kind: 'context', text: '开工提醒' })
await handlers.get('agent/created')({ agent, source: 'startup' })
assert.deepEqual(injected, ['开工提醒'])

// 2. TurnStart (step 1) & BeforeModel (step 2) -> Context appended to decision.messages
const preStep = handlers.get('agent/pre-step')
const userMsg = { id: 'u1', role: 'user', content: [{ type: 'text', text: 'hi' }], source: { kind: 'user' } }
const d1 = await preStep({ agent, turn: 1, step: 1, messages: [userMsg] }, async () => ({ kind: 'enter', messages: [userMsg] }))
assert.equal(d1.messages.length, 2)
assert.equal(d1.messages[1].source.kind, 'aigit')

const d2 = await preStep({ agent, turn: 1, step: 2, messages: [] }, async () => ({ kind: 'enter', messages: [] }))
assert.equal(d2.messages.length, 1)

// 3. BeforeTool -> the call goes on; nothing refuses it
process.env.AIGIT_AGENT_REPLY = JSON.stringify({ kind: 'nothing' })
const preTool = handlers.get('tools/pre-execute')
const passed = await preTool(
  { name: 'write', callId: 'c1', arguments: { file_path: 'a.txt', content: 'x' }, agent: childAgent },
  async () => ({ kind: 'allow' }),
)
assert.deepEqual(passed, { kind: 'allow' })

// 4. AfterTool -> Context appended to additionalContexts
process.env.AIGIT_AGENT_REPLY = JSON.stringify({ kind: 'context', text: '版本已记下' })
const postTool = handlers.get('tools/post-execute')
const accepted = await postTool(
  { name: 'bash', callId: 'c2', arguments: { command: 'cargo test' }, agent },
  { isError: false, value: { kind: 'foreground', cwd: workDir, exitCode: 0, signal: null, timedOut: false, aborted: false } },
  async () => ({ kind: 'accept', additionalContexts: [] }),
)
assert.equal(accepted.additionalContexts.length, 1)
assert.equal(accepted.additionalContexts[0].content[0].text, '版本已记下')

// 5. TurnEnd -> first call steers (continued=false), second call in same turn reports continued=true
process.env.AIGIT_AGENT_REPLY = JSON.stringify({ kind: 'continue', reason: '落地未过，接着修' })
await handlers.get('agent/turn-stopping')({ agent, turn: 1 })
assert.deepEqual(steered, ['落地未过，接着修'])

process.env.AIGIT_AGENT_REPLY = JSON.stringify({ kind: 'nothing' })
await handlers.get('agent/turn-stopping')({ agent, turn: 1 })

// 6. SessionEnd -> event is observed from dsh's session/disposed lifecycle.
await handlers.get('session/disposed')(session)
"#;
    fs::write(&script_path, script).unwrap();

    let mut cmd = Command::new("node");
    sandbox.apply_isolated_env(&mut cmd);
    let out = cmd
        .arg(&script_path)
        .arg(&plugin_module)
        .arg(exe)
        .arg(&work_dir)
        .env("AIGIT_AGENT_LOG", &log_path)
        .output()
        .expect("run node bridge test");

    assert!(
        out.status.success(),
        "node bridge failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );

    let events: Vec<HookEvent> = fs::read_to_string(&log_path)
        .expect("read bridge log")
        .lines()
        .map(|line| serde_json::from_str(line).expect("parse HookEvent"))
        .collect();
    let moments: Vec<Moment> = events.iter().map(|e| e.moment.clone()).collect();
    assert_eq!(
        moments,
        vec![
            Moment::SessionStart,
            Moment::TurnStart,
            Moment::BeforeModel,
            Moment::BeforeTool,
            Moment::AfterTool,
            Moment::TurnEnd,
            Moment::TurnEnd,
            Moment::SessionEnd,
        ]
    );
    assert_eq!(events[4].tool.as_ref().unwrap().ok, Some(true));
    assert_eq!(
        events[3].subagent.as_ref().unwrap().id.as_deref(),
        Some("session-child-1")
    );
    assert_eq!(
        events[3].subagent.as_ref().unwrap().kind.as_deref(),
        Some("reviewer")
    );
    assert!(!events[5].turn_end.as_ref().unwrap().continued);
    assert!(events[6].turn_end.as_ref().unwrap().continued);
    assert_eq!(events[7].hook_name, "session-end");
    assert_eq!(events[7].raw["dsh_event"], "session/disposed");
}

// ---------------------------------------------------------------------------
// 8. Offline plugin bundle verification via `dsh` CLI (in temporary HOME)
// ---------------------------------------------------------------------------

#[test]
fn verify_dsh_plugin_package_offline_with_temp_home() {
    if !common::expensive() {
        return;
    }
    let sandbox = TempSandbox::new("dsh-cli-verify");
    let pkg_dir = package_dir();

    // 1) 用 dsh 自己的插件管理命令装入临时 HOME 的 headless profile
    let mut add_cmd = Command::new("dsh");
    sandbox.apply_isolated_env(&mut add_cmd);
    let add_out = add_cmd
        .args(["plugin", "--profile", "headless", "add"])
        .arg(&pkg_dir)
        .output()
        .expect("run dsh plugin add");
    assert!(
        add_out.status.success(),
        "dsh plugin add failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&add_out.stdout),
        String::from_utf8_lossy(&add_out.stderr)
    );

    let profile_manifest_path = sandbox.root.join("dsh-home/profiles/headless/package.json");
    let profile_manifest: Value =
        serde_json::from_str(&fs::read_to_string(&profile_manifest_path).unwrap()).unwrap();
    let bundles = profile_manifest["dsh"]["profile"]["bundles"]
        .as_array()
        .expect("dsh.profile.bundles array");
    assert!(
        bundles.iter().any(|b| b.as_str() == Some("aigit-agent")),
        "expected aigit-agent in bundles, got {bundles:?}"
    );

    // 2) 离线导出合并后的配置树（--dump-config），确认 patch 层被正确合成
    let mut dump_cmd = Command::new("dsh");
    sandbox.apply_isolated_env(&mut dump_cmd);
    let dump_out = dump_cmd
        .args(["--profile", "headless", "--dump-config"])
        .output()
        .expect("run dsh --dump-config");
    assert!(
        dump_out.status.success(),
        "dsh --dump-config failed:\n{}",
        String::from_utf8_lossy(&dump_out.stderr)
    );
    let dump_yaml = String::from_utf8_lossy(&dump_out.stdout);
    assert!(
        dump_yaml.contains("aigit-agent"),
        "dump missing bundle label"
    );
    assert!(
        dump_yaml.contains("id: aigit-agent"),
        "dump missing inserted plugin entry"
    );

    // 3) 离线导入全部插件模块并校验配置 schema（--dump-config-schema）
    let mut schema_cmd = Command::new("dsh");
    sandbox.apply_isolated_env(&mut schema_cmd);
    let schema_out = schema_cmd
        .args(["--profile", "headless", "--dump-config-schema"])
        .output()
        .expect("run dsh --dump-config-schema");
    assert!(
        schema_out.status.success(),
        "dsh --dump-config-schema failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&schema_out.stdout),
        String::from_utf8_lossy(&schema_out.stderr)
    );
    let schema_json: Value = serde_json::from_slice(&schema_out.stdout).expect("parse schema JSON");
    assert_eq!(schema_json["x-cordis"]["complete"], json!(true));
    let entries = schema_json["x-cordis"]["entries"]
        .as_array()
        .expect("x-cordis.entries");
    assert!(
        entries.iter().any(|e| e["id"] == "aigit-agent"
            && e["name"] == "aigit-agent"
            && e["status"] != "error"),
        "expected healthy aigit-agent entry in schema dump"
    );

    // 4) 用 dsh 自己的插件管理命令卸载
    let mut rm_cmd = Command::new("dsh");
    sandbox.apply_isolated_env(&mut rm_cmd);
    let rm_out = rm_cmd
        .args(["plugin", "--profile", "headless", "remove", "aigit-agent"])
        .output()
        .expect("run dsh plugin remove");
    assert!(
        rm_out.status.success(),
        "dsh plugin remove failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&rm_out.stdout),
        String::from_utf8_lossy(&rm_out.stderr)
    );
    let after_rm: Value =
        serde_json::from_str(&fs::read_to_string(&profile_manifest_path).unwrap()).unwrap();
    let bundles_after = after_rm["dsh"]["profile"]["bundles"].as_array().unwrap();
    assert!(
        !bundles_after
            .iter()
            .any(|b| b.as_str() == Some("aigit-agent"))
    );
}
