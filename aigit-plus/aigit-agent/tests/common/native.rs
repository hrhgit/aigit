//! Run bundled adapters from the same Cargo build as the base under test.

use super::{Scene, base, write_stdin};
use aigit_agent::contract::{Host, Reply};
use aigit_host_agy::Agy;
use aigit_host_claude::Claude;
use aigit_host_codex::Codex;
use aigit_host_dsh::Dsh;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::OnceLock;

const AGENT: &str = env!("CARGO_BIN_EXE_aigit-agent");

/// Parsers shipped as standalone host adapters.
pub fn native_hosts() -> impl Iterator<Item = Box<dyn Host>> {
    let hosts: [Box<dyn Host>; 4] = [
        Box::new(Agy),
        Box::new(Claude),
        Box::new(Codex),
        Box::new(Dsh),
    ];
    hosts.into_iter()
}

pub fn agy_bin() -> &'static Path {
    static BIN: OnceLock<PathBuf> = OnceLock::new();
    BIN.get_or_init(|| {
        aigit_plugin_kit::testing::build_bin(Path::new(AGENT), "aigit-host-agy", "aigit-agent-agy")
    })
}

pub fn claude_bin() -> &'static Path {
    static BIN: OnceLock<PathBuf> = OnceLock::new();
    BIN.get_or_init(|| {
        aigit_plugin_kit::testing::build_bin(
            Path::new(AGENT),
            "aigit-host-claude",
            "aigit-agent-claude",
        )
    })
}

pub fn dsh_bin() -> &'static Path {
    static BIN: OnceLock<PathBuf> = OnceLock::new();
    BIN.get_or_init(|| {
        aigit_plugin_kit::testing::build_bin(Path::new(AGENT), "aigit-host-dsh", "aigit-agent-dsh")
    })
}

pub fn codex_bin() -> &'static Path {
    static BIN: OnceLock<PathBuf> = OnceLock::new();
    BIN.get_or_init(|| {
        aigit_plugin_kit::testing::build_bin(
            Path::new(AGENT),
            "aigit-host-codex",
            "aigit-agent-codex",
        )
    })
}

pub fn adapters() -> [(&'static str, &'static Path); 4] {
    [
        ("agy", agy_bin()),
        ("claude", claude_bin()),
        ("codex", codex_bin()),
        ("dsh", dsh_bin()),
    ]
}

pub fn hook_command(host: &str, name: &str) -> Command {
    let mut command = match host {
        "agy" => Command::new(agy_bin()),
        "claude" => Command::new(claude_bin()),
        "codex" => Command::new(codex_bin()),
        "dsh" => Command::new(dsh_bin()),
        _ => panic!("missing test adapter for {host}"),
    };
    command.args(["hook", name]);
    command
}

/// Test the removed base hook route, then send the same input to the host adapter.
pub fn assert_old_hook_rejected(host: &str) {
    let scene = Scene::new(&format!("retired-{host}"), &["a"]);
    let dir = scene.dir("a");
    let (start, payload) = match host {
        "dsh" => (
            "agent/created",
            json!({
                "hook": "agent/created", "dsh_event": "agent/created",
                "session_id": "retired", "cwd": dir, "source": "startup"
            }),
        ),
        "agy" => (
            "SessionStart",
            json!({
                "hookEventName": "SessionStart", "conversationId": "retired",
                "rootConversationId": "retired", "cwd": dir
            }),
        ),
        _ => ("SessionStart", base(&dir, "retired", "SessionStart")),
    };
    let reject = |event: Option<&str>| {
        let mut cmd = Command::new(AGENT);
        scene.env(&mut cmd);
        let mut child = cmd
            .current_dir(&dir)
            .args(["hook", host])
            .args(event)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        write_stdin(&mut child, &serde_json::to_vec(&payload).unwrap(), true);
        let out = child.wait_with_output().unwrap();
        assert!(out.stdout.is_empty(), "{host}: {out:?}");
        assert_eq!(out.status.code(), Some(2), "{host}: {out:?}");
        assert!(
            String::from_utf8_lossy(&out.stderr).contains("hook 已迁入各宿主适配器"),
            "{host}: {out:?}"
        );
    };
    let state = scene.state_file("a");
    for event in [Some(start), None] {
        reject(event);
        assert!(!state.exists(), "{host}: old hook created a session");
    }
    let out = scene.host_hook(host, start, &payload);
    assert!(out.status.success(), "{host}: {out:?}");
    let reply: Value = serde_json::from_slice(&out.stdout).unwrap();
    match host {
        "agy" => assert!(reply["injectSteps"].is_array(), "{reply}"),
        "dsh" => assert_eq!(reply["action"], "context", "{reply}"),
        _ => assert_eq!(reply["hookSpecificOutput"]["hookEventName"], "SessionStart"),
    }
    assert_eq!(scene.state("a")["session"]["host"], host);
    let before = std::fs::read(&state).unwrap();
    reject(Some(start));
    assert_eq!(
        std::fs::read(state).unwrap(),
        before,
        "{host}: old hook changed session state"
    );
}

/// Exercise the adapter's native parser and renderer with a recorded reply.
pub fn replay_hook(
    program: &Path,
    log_path: &Path,
    event: Option<&str>,
    payload: &Value,
    reply: &Reply,
) -> Output {
    let mut child = aigit_plugin_kit::testing::test_command(program)
        .arg("hook")
        .args(event)
        .env("AIGIT_AGENT_LOG", log_path)
        .env("AIGIT_AGENT_REPLY", serde_json::to_string(reply).unwrap())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    write_stdin(&mut child, &serde_json::to_vec(payload).unwrap(), false);
    let out = child.wait_with_output().unwrap();
    assert!(
        out.status.success() && out.stderr.is_empty(),
        "{program:?} {event:?}: {out:?}"
    );
    out
}

/// Check the shipped template even on machines without the host CLI.
pub fn assert_hook_commands<const N: usize>(host: &str, events: [&str; N]) {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("hosts")
        .join(host)
        .join("hooks/hooks.json");
    let manifest: Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    let hooks = manifest["hooks"].as_object().unwrap();
    assert_eq!(hooks.len(), events.len());
    for event in events {
        let groups = hooks[event].as_array().unwrap();
        assert_eq!(groups.len(), 1, "{event}: expected a single hook group");
        let commands = groups[0]["hooks"].as_array().unwrap();
        assert_eq!(commands.len(), 1, "{event}: expected a single command");
        assert_eq!(commands[0]["type"], "command");
        assert_eq!(
            commands[0]["command"],
            format!("aigit-agent-{host} hook {event}")
        );
    }
}
