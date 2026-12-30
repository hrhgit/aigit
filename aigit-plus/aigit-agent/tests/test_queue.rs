//! Replay real adapter entry points. A registered stub is enough: the hook
//! should return a decision to the host, never start the test itself.

use crate::common::{Scene, base, hook_command, kernel_holds, write_exec, write_stdin};
use serde_json::{Value, json};
use std::process::Stdio;

fn register(scene: &Scene) {
    let program = scene.root.join("aigit-test");
    write_exec(&program, "#!/bin/sh\nexit 0\n");
    scene.config("aigit.test.registered", program.to_str().unwrap());
    scene.config("aigit.onEvent", "test");
    scene.config("aigit.status", "test");
}

fn pre(scene: &Scene, host: &str, payload: &Value, nested: bool) -> Value {
    let hook = if host == "dsh" {
        "before-tool"
    } else {
        "PreToolUse"
    };
    let mut cmd = hook_command(host, hook);
    scene.env(&mut cmd);
    if nested {
        cmd.env("AIGIT_TEST_PARENT_JOB", "outer");
    } else {
        cmd.env_remove("AIGIT_TEST_PARENT_JOB");
    }
    let mut child = cmd
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    write_stdin(&mut child, payload.to_string().as_bytes(), true);
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success() && out.stderr.is_empty(), "{out:?}");
    if out.stdout.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&out.stdout).unwrap()
    }
}

fn bash(scene: &Scene, command: &str) -> Value {
    let mut event = base(&scene.dir("a"), "s", "PreToolUse");
    event["tool_name"] = json!("Bash");
    event["tool_use_id"] = json!("call1");
    event["tool_input"] = json!({"command": command, "description": "build", "timeout": 12345});
    event
}

#[test]
fn claude_changes_only_the_command_and_tracks_the_same_check() {
    let scene = Scene::new("queue-rewrite", &["a"]);
    scene.session_start("a", "s");
    scene.edit("a", "s", "src/lib.rs", "pub fn f() {}\n");
    register(&scene);
    let mut event = bash(&scene, "cargo test -p demo");
    let reply = pre(&scene, "claude", &event, false);
    let queued = "aigit test exec -- cargo test -p demo";
    event["tool_input"]["command"] = json!(queued);
    assert_eq!(
        reply,
        json!({"hookSpecificOutput": {
            "hookEventName": "PreToolUse", "updatedInput": event["tool_input"]
        }})
    );
    // The rewritten command can still be waiting for a slot. Exec takes the hold.
    assert!(!kernel_holds(&scene, "a"));
    event["hook_event_name"] = json!("PostToolUseFailure");
    event["error"] = json!("exit status 1");
    scene.hook(&event);
    assert!(!kernel_holds(&scene, "a"));
    assert_eq!(
        scene.state("a")["landing"]["check_failed"],
        json!(["cargo test -p demo"])
    );
}

#[test]
fn retry_preserves_source_without_leaving_a_hold() {
    let scene = Scene::new("queue-retry", &["a"]);
    register(&scene);
    let source = "  FOO='x y' cargo test -p demo -- 'a | b' foo\\ ";
    let event = bash(&scene, source);
    let reply = pre(&scene, "codex", &event, false);
    let body = &reply["hookSpecificOutput"];
    assert_eq!(body["permissionDecision"], "deny");
    let reason = body["permissionDecisionReason"].as_str().unwrap();
    let (_, retry) = reason.split_once('\n').unwrap();
    assert_eq!(
        retry,
        "  FOO='x y' aigit test exec -- cargo test -p demo -- 'a | b' foo\\ "
    );
    assert!(!kernel_holds(&scene, "a"));
    let mut exec = event.clone();
    exec["tool_name"] = json!("exec_command");
    exec["tool_input"] = json!({"cmd": source, "workdir": scene.dir("a")});
    assert_eq!(pre(&scene, "codex", &exec, false), reply);
    for (host, payload, field) in [
        (
            "agy",
            json!({"cwd": scene.dir("a"), "conversationId": "s",
                "toolCall": {"name": "run_command", "args": {"CommandLine": source}}}),
            "decision",
        ),
        (
            "dsh",
            json!({"cwd": scene.dir("a"), "session_id": "s", "tool_name": "bash",
                "tool_input": {"command": source}}),
            "action",
        ),
    ] {
        let reply = pre(&scene, host, &payload, false);
        assert_eq!(reply[field], "deny");
        assert_eq!(reply["reason"], body["permissionDecisionReason"]);
        assert!(!kernel_holds(&scene, "a"));
    }
    assert!(pre(&scene, "codex", &bash(&scene, retry), false).is_null());
    assert!(!kernel_holds(&scene, "a"));
}

#[test]
fn codex_checks_in_a_different_workdir_still_use_its_queue() {
    let scene = Scene::new("queue-command-dir", &["a", "b"]);
    register(&scene);
    let mut event = bash(&scene, "cargo test");
    let transcript = scene.root.join("session.jsonl");
    let header = json!({"type":"session_meta", "payload":{"id":"s", "cwd":scene.dir("a")}});
    std::fs::write(&transcript, header.to_string()).unwrap();
    event["cwd"] = json!(scene.dir("b"));
    event["transcript_path"] = json!(transcript);
    let reply = pre(&scene, "codex", &event, false);
    assert_eq!(reply["hookSpecificOutput"]["permissionDecision"], "deny");
    assert!(!kernel_holds(&scene, "a"));
    assert!(!kernel_holds(&scene, "b"));
}

#[test]
fn exec_manages_its_own_hold_but_mentioning_it_does_not_opt_out() {
    let scene = Scene::new("queue-holds", &["a"]);
    for command in [
        "aigit -C ../b test exec -- cargo test",
        "aigit-test exec --json -- true",
        "aigit test exec -C ../b -- cargo test",
    ] {
        assert!(pre(&scene, "codex", &bash(&scene, command), false).is_null());
        assert!(!kernel_holds(&scene, "a"), "{command}");
    }
    let echo = bash(&scene, "echo 'aigit test exec -- cargo test'");
    assert!(pre(&scene, "codex", &echo, false).is_null());
    assert!(kernel_holds(&scene, "a"));
}

#[test]
fn unavailable_disabled_nested_and_ambiguous_calls_pass_through() {
    let scene = Scene::new("queue-off", &["a"]);
    let event = bash(&scene, "cargo build");
    let call = || pre(&scene, "codex", &event, false);
    assert!(call().is_null());
    register(&scene);
    assert_eq!(call()["hookSpecificOutput"]["permissionDecision"], "deny");
    for (key, off, on) in [
        ("aigit-agent.testQueue", "false", "true"),
        ("aigit-setup.test.enabled", "false", "true"),
        ("aigit-test.mode", "off", "part"),
    ] {
        scene.config(key, off);
        assert!(call().is_null(), "{key}");
        scene.config(key, on);
        assert_eq!(call()["hookSpecificOutput"]["permissionDecision"], "deny");
    }
    assert!(pre(&scene, "codex", &event, true).is_null());
    for input in [
        json!({"command": ["sh", "-c", "cargo test"]}),
        json!({"cmd": "cargo check", "workdir": "other"}),
        json!({"command": "cargo check", "shell": "pwsh"}),
        json!({"command": "cargo clippy", "run_in_background": true}),
        json!({"command": "cargo test | tee log"}),
    ] {
        let mut other = event.clone();
        other["tool_input"] = input;
        assert!(pre(&scene, "codex", &other, false).is_null());
    }
    std::fs::remove_file(scene.root.join("aigit-test")).unwrap();
    assert!(call().is_null());
}
