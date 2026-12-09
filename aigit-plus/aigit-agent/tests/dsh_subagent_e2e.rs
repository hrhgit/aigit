//! End-to-end JS plugin bridge tests for dsh subagent lineage and subagent end flows.

use aigit_agent::contract::{HookEvent, Moment, Subagent, SubagentMoment};
use serde_json::json;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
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
            "aigit-dsh-sub-test-{}-{}-{id}",
            std::process::id(),
            label
        ));
        fs::create_dir_all(&root).expect("create temp sandbox");
        Self { root }
    }

    fn apply_isolated_env(&self, cmd: &mut Command) {
        let home = self.root.join("home");
        let dsh_home = self.root.join("dsh-home");
        let tmp = self.root.join("tmp");
        for dir in [&home, &dsh_home, &tmp] {
            fs::create_dir_all(dir).expect("create isolated env subdir");
        }
        cmd.env("HOME", &home)
            .env("DSH_HOME", &dsh_home)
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

#[test]
fn e2e_dsh_js_bridge_subagent_lineage_and_end_flows() {
    let sandbox = TempSandbox::new("e2e-node-subagent");
    let log_path = sandbox.root.join("subagent-bridge-events.jsonl");
    let root_dir = sandbox.root.join("root-worktree");
    let child_dir = sandbox.root.join("child-worktree");
    fs::create_dir_all(&root_dir).unwrap();
    fs::create_dir_all(&child_dir).unwrap();

    let exe = env!("CARGO_BIN_EXE_aigit-agent");
    let plugin_module = package_dir().join("lib/index.js");
    let script_path = sandbox.root.join("drive-subagent.mjs");

    let script = r#"
import assert from 'node:assert/strict'
import { pathToFileURL } from 'node:url'

const [pluginPath, exe, rootDir, childDir] = process.argv.slice(2)
const plugin = await import(pathToFileURL(pluginPath).href)

const handlers = new Map()
const ctx = {
  on(event, fn) { handlers.set(event, fn) },
  get() { return undefined },
}
plugin.apply(ctx, { executable: exe })

const rootSubagentListeners = new Map()
const rootInjected = []
const rootSteered = []
const rootSession = { id: 'session-root', header: { cwd: rootDir } }
const rootAgent = {
  id: rootSession.id,
  session: rootSession,
  ctx: {
    on(event, fn) {
      rootSubagentListeners.set(event, fn)
      return () => rootSubagentListeners.delete(event)
    },
  },
  inject(msg) { rootInjected.push(msg.content[0].text) },
  steer(msg) { rootSteered.push(msg.content[0].text) },
}

const childD1Steered = []
const childD1Session = {
  id: 'session-child-d1',
  header: {
    cwd: childDir,
    origin: 'subagent',
    agentPreset: 'reviewer',
    parentSession: 'session-root',
    delegationDepth: 1,
  },
}
const childD1Agent = {
  id: childD1Session.id,
  session: childD1Session,
  steer(msg) { childD1Steered.push(msg.content[0].text) },
}

const childD2Steered = []
const childD2Session = {
  id: 'session-child-d2',
  header: {
    cwd: childDir,
    origin: 'subagent',
    agentPreset: 'worker',
    parentSession: 'session-child-d1',
    delegationDepth: 2,
  },
}
const childD2Agent = {
  id: childD2Session.id,
  session: childD2Session,
  steer(msg) { childD2Steered.push(msg.content[0].text) },
}

const childUnknownSession = {
  id: 'session-child-unknown',
  header: { cwd: childDir, origin: 'subagent' },
}
const childUnknownAgent = {
  id: childUnknownSession.id,
  session: childUnknownSession,
}

// Attach parent subagent listeners via root agent/created
process.env.AIGIT_AGENT_REPLY = JSON.stringify({ kind: 'nothing' })
await handlers.get('agent/created')({ agent: rootAgent, source: 'startup' })
rootSubagentListeners.get('subagent/start')({
  runId: 'run-d1',
  provider: 'spawn-in-process',
  id: childD1Session.id,
  local: true,
})

// 1. Depth-1 subagent BeforeTool & AfterTool (context goes to additionalContexts, not root inject)
const preTool = handlers.get('tools/pre-execute')
const postTool = handlers.get('tools/post-execute')
await preTool(
  { name: 'edit', callId: 'c-d1-1', arguments: { file_path: 'a.rs' }, agent: childD1Agent },
  async () => ({ kind: 'allow' }),
)
process.env.AIGIT_AGENT_REPLY = JSON.stringify({ kind: 'context', text: '给子 agent 的提示' })
const postRes = await postTool(
  { name: 'edit', callId: 'c-d1-1', arguments: { file_path: 'a.rs' }, agent: childD1Agent },
  { isError: false, value: {} },
  async () => ({ kind: 'accept', additionalContexts: [] }),
)
assert.equal(postRes.additionalContexts.length, 1)
assert.equal(postRes.additionalContexts[0].content[0].text, '给子 agent 的提示')
assert.deepEqual(rootInjected, [])

// 2. Depth-1 subagent agent/turn-stopping -> Continue steers child (not root), then settles
process.env.AIGIT_AGENT_REPLY = JSON.stringify({ kind: 'continue', reason: '子 agent 再补改一轮' })
await handlers.get('agent/turn-stopping')({ agent: childD1Agent, turn: 1 })
assert.deepEqual(childD1Steered, ['子 agent 再补改一轮'])
assert.deepEqual(rootSteered, [])

process.env.AIGIT_AGENT_REPLY = JSON.stringify({ kind: 'nothing' })
await handlers.get('agent/turn-stopping')({ agent: childD1Agent, turn: 1 })

// Matching local subagent/end on parent should not duplicate turn-end
await rootSubagentListeners.get('subagent/end')({
  runId: 'run-d1',
  provider: 'spawn-in-process',
  id: childD1Session.id,
  local: true,
  stopReason: 'completed',
})

// 3. Depth-2 subagent BeforeTool + abnormal turn/end (must not steer even if Continue reply set)
process.env.AIGIT_AGENT_REPLY = JSON.stringify({ kind: 'nothing' })
await preTool(
  { name: 'write', callId: 'c-d2-1', arguments: { file_path: 'b.rs' }, agent: childD2Agent },
  async () => ({ kind: 'allow' }),
)
process.env.AIGIT_AGENT_REPLY = JSON.stringify({ kind: 'continue', reason: '不应续行' })
await handlers.get('session/event')(childD2Session, {
  type: 'turn/end',
  data: { turn: 1, reason: { kind: 'aborted', reason: { kind: 'user' } } },
})
assert.deepEqual(childD2Steered, [])

// 4. Unknown-parent subagent BeforeTool (neither parent nor parent_is_root)
process.env.AIGIT_AGENT_REPLY = JSON.stringify({ kind: 'nothing' })
await preTool(
  { name: 'read', callId: 'c-unk-1', arguments: { file_path: 'c.rs' }, agent: childUnknownAgent },
  async () => ({ kind: 'allow' }),
)

// 5. Parent-side external subagent/end (post-hoc only, no steer, no fake parent cwd)
rootSubagentListeners.get('subagent/start')({
  runId: 'run-ext',
  provider: 'external-runner',
  id: 'session-ext-1',
  local: false,
})
process.env.AIGIT_AGENT_REPLY = JSON.stringify({ kind: 'continue', reason: '外部不能续行' })
await rootSubagentListeners.get('subagent/end')({
  runId: 'run-ext',
  provider: 'external-runner',
  id: 'session-ext-1',
  local: false,
  stopReason: 'completed',
})
assert.deepEqual(rootSteered, [])
"#;
    fs::write(&script_path, script).unwrap();

    let mut cmd = Command::new("node");
    sandbox.apply_isolated_env(&mut cmd);
    let out = cmd
        .arg(&script_path)
        .arg(&plugin_module)
        .arg(exe)
        .arg(&root_dir)
        .arg(&child_dir)
        .env("AIGIT_AGENT_LOG", &log_path)
        .output()
        .expect("run node subagent bridge test");

    assert!(
        out.status.success(),
        "node subagent bridge failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );

    let events: Vec<HookEvent> = fs::read_to_string(&log_path)
        .expect("read subagent bridge log")
        .lines()
        .map(|line| serde_json::from_str(line).expect("parse HookEvent"))
        .collect();
    let moments: Vec<Moment> = events.iter().map(|e| e.moment.clone()).collect();
    assert_eq!(
        moments,
        vec![
            Moment::SessionStart, // 0: root agent/created
            Moment::BeforeTool,   // 1: child d1 before-tool
            Moment::AfterTool,    // 2: child d1 after-tool
            Moment::TurnEnd,      // 3: child d1 turn-stopping (Continue)
            Moment::TurnEnd,      // 4: child d1 turn-stopping (continued=true)
            Moment::BeforeTool,   // 5: child d2 before-tool
            Moment::TurnEnd,      // 6: child d2 abnormal turn/end
            Moment::BeforeTool,   // 7: unknown-parent child before-tool
            Moment::TurnEnd,      // 8: external subagent/end on parent
        ]
    );

    // Root agent carries no subagent field.
    assert_eq!(events[0].subagent, None);
    assert!(events[0].raw.get("subagent").is_none());

    // Depth-1 child tool events carry parent_is_root=true without parent, and child's own cwd.
    for idx in [1, 2] {
        assert_eq!(events[idx].cwd.as_deref(), Some(child_dir.as_path()));
        assert_eq!(
            events[idx].subagent,
            Some(Subagent {
                id: Some("session-child-d1".into()),
                kind: Some("reviewer".into()),
                parent: None,
                parent_is_root: true,
                moment: None,
            })
        );
        assert_eq!(events[idx].raw["subagent"]["parent_is_root"], json!(true));
        assert!(events[idx].raw["subagent"].get("parent").is_none());
    }

    // Depth-1 child agent/turn-stopping -> SubagentMoment::End, can_continue=true.
    assert!(events[3].is_subagent_end());
    assert_eq!(events[3].raw["dsh_event"], "agent/turn-stopping");
    assert_eq!(
        events[3].subagent,
        Some(Subagent {
            id: Some("session-child-d1".into()),
            kind: Some("reviewer".into()),
            parent: None,
            parent_is_root: true,
            moment: Some(SubagentMoment::End),
        })
    );
    assert!(events[3].raw["subagent"].get("parent").is_none());
    assert!(events[3].turn_end.as_ref().unwrap().can_continue);
    assert!(!events[3].turn_end.as_ref().unwrap().continued);

    assert!(events[4].is_subagent_end());
    assert!(events[4].turn_end.as_ref().unwrap().can_continue);
    assert!(events[4].turn_end.as_ref().unwrap().continued);

    // Depth-2 child tool & abnormal turn/end carry parent="session-child-d1", no parent_is_root.
    assert_eq!(
        events[5].subagent,
        Some(Subagent {
            id: Some("session-child-d2".into()),
            kind: Some("worker".into()),
            parent: Some("session-child-d1".into()),
            parent_is_root: false,
            moment: None,
        })
    );
    assert!(events[5].raw["subagent"].get("parent_is_root").is_none());

    assert!(events[6].is_subagent_end());
    assert_eq!(events[6].raw["dsh_event"], "turn/end");
    assert_eq!(
        events[6].subagent,
        Some(Subagent {
            id: Some("session-child-d2".into()),
            kind: Some("worker".into()),
            parent: Some("session-child-d1".into()),
            parent_is_root: false,
            moment: Some(SubagentMoment::End),
        })
    );
    assert!(!events[6].turn_end.as_ref().unwrap().can_continue);
    assert_eq!(events[6].turn_end.as_ref().unwrap().settled(), Some(false));

    // Unknown-parent child carries neither parent nor parent_is_root.
    assert_eq!(
        events[7].subagent,
        Some(Subagent {
            id: Some("session-child-unknown".into()),
            kind: None,
            parent: None,
            parent_is_root: false,
            moment: None,
        })
    );
    assert_eq!(
        events[7].raw["subagent"],
        json!({"id": "session-child-unknown"})
    );

    // External subagent/end on parent -> post-hoc SubagentMoment::End, can_continue=false, no fake cwd.
    assert!(events[8].is_subagent_end());
    assert_eq!(events[8].raw["dsh_event"], "subagent/end");
    assert_eq!(events[8].cwd, None);
    assert!(events[8].raw.get("cwd").is_none());
    assert_eq!(
        events[8].subagent,
        Some(Subagent {
            id: Some("session-ext-1".into()),
            kind: None,
            parent: None,
            parent_is_root: true,
            moment: Some(SubagentMoment::End),
        })
    );
    assert!(!events[8].turn_end.as_ref().unwrap().can_continue);
}
