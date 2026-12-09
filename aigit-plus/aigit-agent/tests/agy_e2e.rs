//! End-to-end binary hook flow and offline validation of `hosts/agy/`.
mod common;

use aigit_agent::contract::{HookEvent, Moment, Reply};
use common::TempDirGuard;
use serde_json::{Value, json};
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

fn run_agy_cli(args: &[&str], log_path: &Path, reply: &Reply, input: &Value) -> Value {
    let mut child = Command::new(env!("CARGO_BIN_EXE_aigit-agent"))
        .args(args)
        .env("AIGIT_AGENT_LOG", log_path)
        .env("AIGIT_AGENT_REPLY", serde_json::to_string(reply).unwrap())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn aigit-agent");
    child
        .stdin
        .take()
        .unwrap()
        .write_all(&serde_json::to_vec(input).unwrap())
        .expect("write payload");
    let output = child.wait_with_output().expect("wait aigit-agent");
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(output.stderr.is_empty());
    serde_json::from_slice(&output.stdout).expect("valid stdout JSON")
}

#[test]
fn end_to_end_binary_logs_event_and_renders_reply() {
    let tmp = TempDirGuard::new("aigit-agent-agy-e2e");
    let log_path = tmp.path().join("events.jsonl");

    let input = json!({
        "hookEventName": "PreToolUse",
        "cwd": "/workspace/project",
        "conversationId": "ec33ebf9-0cba-4100-8142-c61503f6c587",
        "workspacePaths": ["/workspace/project"],
        "stepIdx": 2,
        "toolCall": {
            "id": "toolu_e2e_1",
            "name": "write_file",
            "args": {"Path": "src/main.rs", "Content": "fn main() {}\n"}
        }
    });
    let reply = Reply::Context {
        text: "src/main.rs conflicts with main; merge first.".into(),
    };
    let stdout_json = run_agy_cli(&["hook", "agy", "PreToolUse"], &log_path, &reply, &input);
    assert_eq!(stdout_json, json!({ "decision": "allow" }));

    let logged = fs::read_to_string(&log_path).expect("read AIGIT_AGENT_LOG");
    let lines: Vec<&str> = logged.lines().collect();
    assert_eq!(lines.len(), 1);
    let recorded: HookEvent = serde_json::from_str(lines[0]).unwrap();
    assert_eq!(recorded.host, "agy");
    assert_eq!(recorded.moment, Moment::BeforeTool);
    assert_eq!(
        recorded.session.as_deref(),
        Some("ec33ebf9-0cba-4100-8142-c61503f6c587")
    );
    assert_eq!(
        recorded.cwd.as_deref(),
        Some(Path::new("/workspace/project"))
    );
    assert_eq!(
        recorded.tool.as_ref().and_then(|t| t.writes.as_ref()),
        Some(&vec![PathBuf::from("src/main.rs")])
    );

    let pre_inv = json!({
        "hookEventName": "PreInvocation",
        "invocationNum": 0,
        "conversationId": "ec33ebf9-0cba-4100-8142-c61503f6c587",
        "cwd": "/workspace/project",
        "lastUserInput": "<USER_REQUEST>\nRun cargo test\n</USER_REQUEST>"
    });
    let ctx_reply = Reply::Context {
        text: "Commit once a runnable step is complete.".into(),
    };
    let stdout2 = run_agy_cli(&["hook", "agy"], &log_path, &ctx_reply, &pre_inv);
    assert_eq!(
        stdout2,
        json!({
            "injectSteps": [{
                "systemMessage": {"systemMessage": "Commit once a runnable step is complete."}
            }]
        })
    );

    let logged2 = fs::read_to_string(&log_path).unwrap();
    let lines2: Vec<&str> = logged2.lines().collect();
    assert_eq!(lines2.len(), 2);
    let recorded2: HookEvent = serde_json::from_str(lines2[1]).unwrap();
    assert_eq!(recorded2.moment, Moment::BeforeModel);
}

#[test]
fn noop_output_keeps_agy_hooks_valid_on_bad_or_unused_input() {
    let bin = env!("CARGO_BIN_EXE_aigit-agent");

    for (hook, input, expected) in [
        ("PreToolUse", "not json", json!({"decision": "allow"})),
        (
            "PostInvocation",
            r#"{"hookEventName":"PostInvocation"}"#,
            json!({}),
        ),
    ] {
        let mut child = Command::new(bin)
            .args(["hook", "agy", hook])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn aigit-agent");
        child
            .stdin
            .take()
            .unwrap()
            .write_all(input.as_bytes())
            .expect("write hook payload");
        let output = child.wait_with_output().expect("wait aigit-agent");
        assert!(output.status.success());
        assert_eq!(
            serde_json::from_slice::<Value>(&output.stdout).unwrap(),
            expected
        );
    }
}

#[test]
fn validate_and_smoke_install_plugin_package_with_agy_cli() {
    if !common::expensive() {
        return;
    }
    let tmp = TempDirGuard::new("aigit-agent-agy-home");
    let temp_home = tmp.path().join("home");
    fs::create_dir_all(&temp_home).expect("create isolated HOME");

    let pkg_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("hosts/agy");
    assert!(pkg_dir.join("plugin.json").is_file());
    assert!(pkg_dir.join("hooks.json").is_file());
    assert!(pkg_dir.join("README.md").is_file());

    let validate = match Command::new("agy")
        .args(["plugin", "validate", "--strict", "--json"])
        .arg(&pkg_dir)
        .env("HOME", &temp_home)
        .env("USERPROFILE", &temp_home)
        .output()
    {
        Ok(out) => out,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            eprintln!("skipping agy plugin validate: agy binary not on PATH");
            return;
        }
        Err(e) => panic!("failed to run agy plugin validate: {e}"),
    };

    assert!(
        validate.status.success(),
        "agy plugin validate failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&validate.stdout),
        String::from_utf8_lossy(&validate.stderr)
    );
    let report: Value =
        serde_json::from_slice(&validate.stdout).expect("parse validate --json output");
    assert_eq!(report["name"], json!("aigit-agent"));
    assert_eq!(report["components"]["hooks"], json!(1));
    assert_eq!(report["findings"], json!([]));

    // 在隔离的临时 HOME 中试装、确认、卸载
    let install = Command::new("agy")
        .args(["plugin", "install"])
        .arg(&pkg_dir)
        .env("HOME", &temp_home)
        .env("USERPROFILE", &temp_home)
        .output()
        .expect("run agy plugin install");
    assert!(
        install.status.success(),
        "agy plugin install failed: {}",
        String::from_utf8_lossy(&install.stderr)
    );

    let list = Command::new("agy")
        .args(["plugin", "list", "--json"])
        .env("HOME", &temp_home)
        .env("USERPROFILE", &temp_home)
        .output()
        .expect("run agy plugin list --json");
    assert!(list.status.success());
    let listed: Value = serde_json::from_slice(&list.stdout).expect("parse plugin list --json");
    assert_eq!(listed[0]["name"], json!("aigit-agent"));
    assert_eq!(listed[0]["enabled"], json!(true));
    assert_eq!(listed[0]["hooks"], json!(["aigit"]));

    let uninstall = Command::new("agy")
        .args(["plugin", "uninstall", "aigit-agent"])
        .env("HOME", &temp_home)
        .env("USERPROFILE", &temp_home)
        .output()
        .expect("run agy plugin uninstall");
    assert!(uninstall.status.success());
}
