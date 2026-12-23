//! `BeforeTool` single-table rules, `hosts --emit-matchers` parity, unified
//! hook-name conflict checks, and single parse-path verification.

use crate::common;

use aigit_agent::contract::Host;
use aigit_host_agy::Agy;
use aigit_host_claude::Claude;
use aigit_host_codex::Codex;
use aigit_host_dsh::Dsh;
use common::{Scene, base, kernel_holds};
use serde_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

fn manifest_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

#[test]
fn host_bundle_matchers_match_rust_table() {
    let adapters = common::adapters();
    let bin = env!("CARGO_BIN_EXE_aigit-agent");
    let out = Command::new(bin)
        .args(["hosts", "--emit-matchers", "--json"])
        .output()
        .expect("run aigit-agent hosts --emit-matchers --json");
    assert!(
        out.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&out.stderr)
    );
    let emitted: Value = serde_json::from_slice(&out.stdout).expect("emitted JSON");
    assert_eq!(emitted["ok"], true, "{emitted}");

    for (id, program) in adapters {
        let metadata = Command::new(program).arg("metadata").output().unwrap();
        assert!(metadata.status.success(), "{id}: {metadata:?}");
        let entry: Value = serde_json::from_slice(&metadata.stdout).unwrap();
        assert_eq!(entry["version"], 1, "{id}: {entry}");
        assert_eq!(entry["id"], id);
        assert_eq!(emitted["matchers"][id], entry["matchers"], "{id}");
    }

    // 1. The bundled matcher listing must agree with the standalone adapter crates.
    let agy_hooks_path = manifest_dir().join("hosts/agy/hooks.json");
    let agy_hooks: Value = serde_json::from_str(
        &fs::read_to_string(&agy_hooks_path).expect("read hosts/agy/hooks.json"),
    )
    .expect("parse hosts/agy/hooks.json");
    let actual_agy_matcher = agy_hooks["aigit"]["PreToolUse"][0]["matcher"]
        .as_str()
        .expect("agy PreToolUse matcher string");
    let expected_agy_matcher = aigit_host_agy::pre_tool_matcher();
    assert_eq!(actual_agy_matcher, expected_agy_matcher);
    assert_eq!(
        emitted["matchers"]["agy"]["hooks_json_matcher"], expected_agy_matcher,
        "hosts --emit-matchers must read the packaged agy matcher"
    );

    // 2. hosts/dsh/src/index.ts declarations must equal the Rust table and drop legacy subagent* rule.
    let dsh_index_path = manifest_dir().join("hosts/dsh/src/index.ts");
    let dsh_index = fs::read_to_string(&dsh_index_path).expect("read hosts/dsh/src/index.ts");
    for key in [
        "foreground_hold_tools_ts",
        "background_hold_tools_ts",
        "background_bool_keys_ts",
        "whole_file_write_tools_ts",
    ] {
        let expected_line = emitted["matchers"]["dsh"][key]
            .as_str()
            .expect("emitted dsh TS line");
        assert!(
            dsh_index.lines().any(|line| line.trim() == expected_line),
            "hosts/dsh/src/index.ts missing exact line from `hosts --emit-matchers`: {expected_line}"
        );
    }
    assert!(
        !dsh_index.contains("toolName.startsWith('subagent_')"),
        "hosts/dsh/src/index.ts must not keep legacy subagent_* rule outside ToolHoldSpec"
    );

    // Plain-text mode also emits the matchers supplied by the bundled adapters.
    let text_out = Command::new(bin)
        .args(["hosts", "--emit-matchers"])
        .output()
        .expect("run aigit-agent hosts --emit-matchers");
    assert!(text_out.status.success());
    let text = String::from_utf8_lossy(&text_out.stdout);
    assert!(text.contains(&expected_agy_matcher), "{text}");
    assert!(
        text.contains(
            emitted["matchers"]["dsh"]["foreground_hold_tools_ts"]
                .as_str()
                .unwrap()
        ),
        "{text}"
    );
}

#[test]
fn hook_name_conflict_fails_with_usage_error_across_all_hosts() {
    let cases = [
        (
            "claude",
            "PreToolUse",
            json!({"hook_event_name": "PostToolUse", "tool_name": "Read", "tool_input": {}}),
        ),
        (
            "codex",
            "PreToolUse",
            json!({"hook_event_name": "SessionStart", "tool_name": "Read", "tool_input": {}}),
        ),
        (
            "agy",
            "PreToolUse",
            json!({"hookEventName": "Stop", "toolCall": {"name": "read_file", "args": {}}}),
        ),
        (
            "dsh",
            "tools/pre-execute",
            json!({"hook": "agent/turn-stopping", "tool_name": "read", "tool_input": {}}),
        ),
    ];

    for (host_name, cli_hook, payload) in cases {
        let host = common::native_hosts()
            .find(|host| host.name() == host_name)
            .unwrap();
        let err = host
            .parse(Some(cli_hook), &payload)
            .expect_err("conflicting hook names must fail parse");
        assert!(
            err.starts_with(aigit_host_kit::fields::USAGE_ERR_PREFIX),
            "{host_name}: expected usage prefix, got {err:?}"
        );

        // CLI invocation (both without and with AIGIT_AGENT_LOG) must exit 2 with usage error.
        for with_log in [false, true] {
            let mut cmd = common::hook_command(host_name, cli_hook);
            cmd.env_remove("AIGIT_AGENT_REPLY")
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());
            if with_log {
                cmd.env(
                    "AIGIT_AGENT_LOG",
                    std::env::temp_dir().join("aigit-agent-conflict-unused.jsonl"),
                );
            } else {
                cmd.env_remove("AIGIT_AGENT_LOG");
            }
            let mut child = cmd.spawn().expect("spawn aigit-agent");
            common::write_stdin(&mut child, &serde_json::to_vec(&payload).unwrap(), true);
            let out = child.wait_with_output().expect("wait aigit-agent");
            assert_eq!(
                out.status.code(),
                Some(2),
                "{host_name} (with_log={with_log}): expected exit 2, got {:?}, stderr={}",
                out.status,
                String::from_utf8_lossy(&out.stderr)
            );
            assert!(
                String::from_utf8_lossy(&out.stderr).contains("usage:"),
                "{host_name}: stderr={}",
                String::from_utf8_lossy(&out.stderr)
            );
        }
    }
}

#[test]
fn single_hook_name_from_either_cli_or_payload_succeeds_for_all_hosts() {
    assert!(
        Claude
            .parse(Some("SessionStart"), &json!({"session_id": "s1"}))
            .unwrap()
            .is_some()
    );
    assert!(
        Claude
            .parse(
                None,
                &json!({"hook_event_name": "SessionStart", "session_id": "s1"})
            )
            .unwrap()
            .is_some()
    );
    assert!(
        Codex
            .parse(Some("SessionStart"), &json!({"session_id": "s1"}))
            .unwrap()
            .is_some()
    );
    assert!(
        Codex
            .parse(
                None,
                &json!({"hook_event_name": "SessionStart", "session_id": "s1"})
            )
            .unwrap()
            .is_some()
    );
    assert!(
        Agy.parse(Some("SessionStart"), &json!({"conversationId": "c1"}))
            .unwrap()
            .is_some()
    );
    assert!(
        Agy.parse(
            None,
            &json!({"hookEventName": "SessionStart", "conversationId": "c1"})
        )
        .unwrap()
        .is_some()
    );
    assert!(
        Dsh.parse(Some("session-start"), &json!({"session_id": "s1"}))
            .unwrap()
            .is_some()
    );
    assert!(
        Dsh.parse(None, &json!({"hook": "session-start", "session_id": "s1"}))
            .unwrap()
            .is_some()
    );
}

#[test]
fn parse_and_parse_owned_share_single_path_without_eager_disk_lineage() {
    let tmp = std::env::temp_dir().join(format!("aigit-single-parse-{}", std::process::id()));
    let _ = fs::remove_dir_all(&tmp);
    let session_dir = tmp.join("sess-1");
    let sub_dir = session_dir.join("subagents");
    fs::create_dir_all(&sub_dir).unwrap();
    fs::write(
        sub_dir.join("agent-sub1.meta.json"),
        r#"{"parentAgentId":"","spawnDepth":1}"#,
    )
    .unwrap();
    let transcript = tmp.join("sess-1.jsonl");
    fs::write(&transcript, "").unwrap();

    let payload = json!({
        "hook_event_name": "PostToolUse",
        "session_id": "sess-1",
        "transcript_path": transcript,
        "agent_id": "sub1",
        "tool_name": "Read",
        "tool_input": {"file_path": "a.rs"}
    });
    let borrowed = Claude
        .parse(Some("PostToolUse"), &payload)
        .unwrap()
        .unwrap();
    let owned = Claude
        .parse_owned(Some("PostToolUse"), payload)
        .unwrap()
        .unwrap();
    assert_eq!(borrowed, owned);
    assert!(!borrowed.subagent.as_ref().unwrap().parent_is_root);
    assert_eq!(borrowed.subagent.as_ref().unwrap().parent, None);
    // Lineage resolves lazily via Host::resolve_lineage.
    assert_eq!(Claude.resolve_lineage(&borrowed), Some((None, true)));
    let _ = fs::remove_dir_all(&tmp);
}

#[test]
fn pre_tool_use_short_circuits_without_parsing_payload() {
    for (host, payload, expected_stdout) in [
        (
            "claude",
            br#"{"hook_event_name":"PreToolUse","tool_name":"Read","tool_input":{"content":"Bash run_command IsDaemon"}}"#.as_slice(),
            "",
        ),
        (
            "codex",
            br#"{"hook_event_name":"PreToolUse","tool_name":"Read","tool_input":{"content":"Bash run_command IsDaemon"}}"#.as_slice(),
            "",
        ),
        (
            "agy",
            br#"{"hookEventName":"PreToolUse","toolCall":{"name":"read_file","args":{"Path":"Bash run_command IsDaemon"}}}"#.as_slice(),
            "{\"decision\":\"allow\"}\n",
        ),
    ] {
        let mut child = common::hook_command(host, "PreToolUse")
            .env_remove("AIGIT_AGENT_LOG")
            .env_remove("AIGIT_AGENT_REPLY")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        common::write_stdin(&mut child, payload, true);
        let out = child.wait_with_output().unwrap();
        assert!(out.status.success(), "{host}: {out:?}");
        assert_eq!(String::from_utf8_lossy(&out.stdout), expected_stdout);
        assert!(out.stderr.is_empty());
    }
}

#[test]
fn agy_pre_tool_matcher_narrows_and_big_write_short_circuits() {
    let hooks_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("hosts/agy/hooks.json");
    let hooks_json: Value =
        serde_json::from_str(&fs::read_to_string(&hooks_path).unwrap()).unwrap();
    let matcher = hooks_json["aigit"]["PreToolUse"][0]["matcher"]
        .as_str()
        .unwrap();
    assert_ne!(matcher, "*");
    for tool in [
        "run_command",
        "schedule",
        "invoke_subagent",
        "run_workflow",
        "swarm",
        "multi_edit_file",
        "multi_replace_file_content",
        "write_file",
        "write_to_file",
    ] {
        assert!(
            matcher.split('|').any(|m| m == tool),
            "missing {tool}: {matcher}"
        );
    }

    let scene = Scene::new("big-write-short", &["a"]);
    let dir_a = scene.dir("a");
    let big_content = format!(
        "{} \"Bash\" \"run_in_background\": true {}",
        "x".repeat(100_000),
        "y".repeat(100_000)
    );
    let mut big_write = base(&dir_a, "s1", "PreToolUse");
    big_write["tool_name"] = json!("Write");
    big_write["tool_use_id"] = json!("t-big");
    big_write["tool_input"] = json!({"file_path": dir_a.join("f.txt"), "content": big_content});
    let out_big = scene.hook_raw(&big_write);
    assert!(out_big.status.success(), "{out_big:?}");
    assert!(!kernel_holds(&scene, "a"));
}
