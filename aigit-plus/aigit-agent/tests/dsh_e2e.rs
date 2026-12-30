//! End-to-end binary hook flow, JS plugin bridge, stderr forwarding, and
//! offline verification of `hosts/dsh/`.

use crate::common;

use aigit_agent::contract::{HookEvent, Moment, Reply};
use common::TempDirGuard;
use serde_json::{Value, json};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

struct DshSandbox(TempDirGuard);

impl DshSandbox {
    fn new(label: &str) -> Self {
        Self(TempDirGuard::new(&format!("aigit-dsh-{label}")))
    }

    fn root(&self) -> &Path {
        self.0.path()
    }

    fn apply_isolated_env(&self, cmd: &mut Command) {
        let root = self.root();
        let home = root.join("home");
        let dsh_home = root.join("dsh-home");
        let agents_home = root.join("agents-home");
        let xdg_config = root.join("xdg-config");
        let xdg_cache = root.join("xdg-cache");
        let xdg_data = root.join("xdg-data");
        let pnpm_home = root.join("pnpm-home");
        let npm_cache = root.join("npm-cache");
        let tmp = root.join("tmp");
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

    fn dsh_output(&self, args: &[&str]) -> Output {
        let mut cmd = Command::new("dsh");
        self.apply_isolated_env(&mut cmd);
        cmd.args(args).output().expect("run dsh")
    }

    fn run_dsh(&self, args: &[&str]) -> Output {
        let out = self.dsh_output(args);
        assert!(
            out.status.success(),
            "dsh {args:?} failed:\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        out
    }

    fn dump_schema_metadata(&self) -> Value {
        let out = self.dsh_output(&["--profile", "headless", "--dump-config-schema"]);
        let schema: Value = serde_json::from_slice(&out.stdout).unwrap_or_else(|error| {
            panic!(
                "dsh schema was not JSON ({error}, {}): {}",
                out.status,
                String::from_utf8_lossy(&out.stderr)
            )
        });
        let metadata = &schema["x-cordis"];
        let diagnostics = metadata["diagnostics"]
            .as_array()
            .expect("schema diagnostics");
        // DSH can return an incomplete schema when a default-profile transform
        // cannot be projected. The plugin must not introduce new diagnostics.
        assert!(
            (out.status.success() && metadata["complete"] == true)
                || (out.status.code() == Some(1)
                    && metadata["complete"] == false
                    && !diagnostics.is_empty()
                    && diagnostics.iter().all(|item| item["level"] == "warning")),
            "dsh schema failed ({}): {metadata}",
            out.status
        );
        metadata.clone()
    }
}

fn package_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("hosts/dsh")
}

const BRIDGE_DRIVE_JS: &str = r#"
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

process.env.AIGIT_AGENT_REPLY = JSON.stringify({ kind: 'context', text: '开工提醒' })
await handlers.get('agent/created')({ agent, source: 'startup' })
assert.deepEqual(injected, ['开工提醒'])

const preStep = handlers.get('agent/pre-step')
const userMsg = { id: 'u1', role: 'user', content: [{ type: 'text', text: 'hi' }], source: { kind: 'user' } }
const d1 = await preStep({ agent, turn: 1, step: 1, messages: [userMsg] }, async () => ({ kind: 'enter', messages: [userMsg] }))
assert.equal(d1.messages.length, 2)
assert.equal(d1.messages[1].source.kind, 'aigit')

const d2 = await preStep({ agent, turn: 1, step: 2, messages: [] }, async () => ({ kind: 'enter', messages: [] }))
assert.equal(d2.messages.length, 1)

process.env.AIGIT_AGENT_REPLY = JSON.stringify({ kind: 'nothing' })
const preTool = handlers.get('tools/pre-execute')
const passed = await preTool(
  { name: 'write', callId: 'c1', arguments: { file_path: 'a.txt', content: 'x' }, agent: childAgent },
  async () => ({ kind: 'allow' }),
)
assert.deepEqual(passed, { kind: 'allow' })

process.env.AIGIT_AGENT_REPLY = JSON.stringify({ kind: 'context', text: '版本已记下' })
const postTool = handlers.get('tools/post-execute')
const accepted = await postTool(
  { name: 'bash', callId: 'c2', arguments: { command: 'cargo test' }, agent },
  { isError: false, value: { kind: 'foreground', cwd: workDir, exitCode: 0, signal: null, timedOut: false, aborted: false } },
  async () => ({ kind: 'accept', additionalContexts: [] }),
)
assert.equal(accepted.additionalContexts.length, 1)
assert.equal(accepted.additionalContexts[0].content[0].text, '版本已记下')

process.env.AIGIT_AGENT_REPLY = JSON.stringify({ kind: 'continue', reason: '落地未过，接着修' })
await handlers.get('agent/turn-stopping')({ agent, turn: 1 })
assert.deepEqual(steered, ['落地未过，接着修'])

process.env.AIGIT_AGENT_REPLY = JSON.stringify({ kind: 'nothing' })
await handlers.get('agent/turn-stopping')({ agent, turn: 1 })

await handlers.get('session/disposed')(session)
"#;

#[test]
fn old_dsh_hook_rejects_and_adapter_uses_native_event_name() {
    common::assert_old_hook_rejected("dsh");
}

#[test]
fn e2e_aigit_agent_binary_logs_event_and_renders_reply() {
    let sandbox = DshSandbox::new("e2e-cli");
    let log_path = sandbox.root().join("events.jsonl");
    let exe = common::dsh_bin();

    let payload = json!({
        "hook": "tools/pre-execute",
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

    let mut cmd = aigit_plugin_kit::testing::test_command(exe);
    sandbox.apply_isolated_env(&mut cmd);
    let mut child = cmd
        .args(["hook", "tools/pre-execute"])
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
    assert!(output.status.success(), "{output:?}");
    assert!(output.stderr.is_empty());

    let stdout_json: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(
        stdout_json,
        json!({"action": "context", "text": "src/main.rs 正和主干冲突"})
    );

    let logged_event: HookEvent =
        serde_json::from_str(fs::read_to_string(&log_path).unwrap().trim()).unwrap();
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
    let sandbox = DshSandbox::new("e2e-node-bridge");
    let log_path = sandbox.root().join("bridge-events.jsonl");
    let work_dir = sandbox.root().join("worktree");
    fs::create_dir_all(&work_dir).unwrap();

    let exe = common::dsh_bin();
    let plugin_module = package_dir().join("lib/index.js");
    let script_path = sandbox.root().join("drive.mjs");
    fs::write(&script_path, BRIDGE_DRIVE_JS).unwrap();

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
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );

    let events: Vec<HookEvent> = fs::read_to_string(&log_path)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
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
    for (event, native) in events.iter().zip([
        "agent/created",
        "agent/pre-step",
        "agent/pre-step",
        "tools/pre-execute",
        "tools/post-execute",
        "agent/turn-stopping",
        "agent/turn-stopping",
        "session/disposed",
    ]) {
        assert_eq!(event.hook_name, native);
        assert_eq!(event.raw["dsh_event"], native);
        assert_eq!(event.raw["hook"], native);
    }
}

#[test]
fn dsh_spawn_forwards_stderr_diagnostics() {
    let spawn_js = package_dir().join("lib/spawn.js");
    let spawn_err_runner = r#"
import assert from 'node:assert/strict'
import { pathToFileURL } from 'node:url'
const mod = await import(pathToFileURL(process.argv[1]).href)
const reply = await mod.spawnHook(
  { executable: 'definitely-no-such-aigit-agent-bin-xyz' },
  'after-tool',
  { hook: 'tools/post-execute', dsh_event: 'tools/post-execute' },
  process.cwd(),
)
assert.deepEqual(reply, { action: 'nothing' })
"#;
    let out = Command::new("node")
        .args(["--input-type=module", "-e", spawn_err_runner])
        .arg(&spawn_js)
        .output()
        .expect("run node");
    assert!(out.status.success(), "{out:?}");
    assert!(out.stdout.is_empty());
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("[aigit-agent] after-tool: spawn failed:")
    );

    let child_stderr_runner = r#"
import assert from 'node:assert/strict'
import { pathToFileURL } from 'node:url'
const mod = await import(pathToFileURL(process.argv[1]).href)
const reply = await mod.spawnHook(
  { executable: process.argv[2] },
  'after-tool',
  { hook: 'wrong-hook', dsh_event: 'tools/post-execute' },
  process.cwd(),
)
assert.deepEqual(reply, { action: 'nothing' })
"#;
    let out2 = Command::new("node")
        .args(["--input-type=module", "-e", child_stderr_runner])
        .arg(&spawn_js)
        .arg(common::dsh_bin())
        .output()
        .expect("run node with aigit-agent");
    assert!(out2.status.success(), "{out2:?}");
    assert!(out2.stdout.is_empty());
    let stderr2 = String::from_utf8_lossy(&out2.stderr);
    assert!(
        stderr2.contains("[aigit-agent] after-tool: aigit-agent: dsh: usage:")
            && stderr2.contains("wrong-hook"),
        "{stderr2}"
    );
}

#[test]
fn verify_dsh_plugin_package_offline_with_temp_home() {
    if !common::expensive() {
        return;
    }
    let sandbox = DshSandbox::new("dsh-cli-verify");
    let pkg_dir = package_dir();
    let pkg_str = pkg_dir.to_str().unwrap();
    let baseline_schema = sandbox.dump_schema_metadata();

    sandbox.run_dsh(&["plugin", "--profile", "headless", "add", pkg_str]);
    let profile_manifest_path = sandbox
        .root()
        .join("dsh-home/profiles/headless/package.json");
    let profile_manifest: Value =
        serde_json::from_str(&fs::read_to_string(&profile_manifest_path).unwrap()).unwrap();
    let bundles = profile_manifest["dsh"]["profile"]["bundles"]
        .as_array()
        .expect("dsh.profile.bundles array");
    assert!(bundles.iter().any(|b| b.as_str() == Some("aigit-agent")));

    let dump_out = sandbox.run_dsh(&["--profile", "headless", "--dump-config"]);
    let dump_yaml = String::from_utf8_lossy(&dump_out.stdout);
    assert!(dump_yaml.contains("aigit-agent") && dump_yaml.contains("id: aigit-agent"));

    let schema = sandbox.dump_schema_metadata();
    assert_eq!(schema["complete"], baseline_schema["complete"]);
    assert_eq!(schema["diagnostics"], baseline_schema["diagnostics"]);
    assert!(
        schema["entries"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["id"] == "aigit-agent"
                && e["name"] == "aigit-agent"
                && e["status"] != "error")
    );

    sandbox.run_dsh(&["plugin", "--profile", "headless", "remove", "aigit-agent"]);
    let after_rm: Value =
        serde_json::from_str(&fs::read_to_string(&profile_manifest_path).unwrap()).unwrap();
    assert!(
        !after_rm["dsh"]["profile"]["bundles"]
            .as_array()
            .unwrap()
            .iter()
            .any(|b| b.as_str() == Some("aigit-agent"))
    );
}
