use crate::common::{Scene, base, write_exec};
use aigit_agent::contract::{HookInput, NoResolvers};
use serde_json::{Value, json};
use std::fs;

fn plugin(scene: &Scene, name: &str, body: &str) {
    let program = scene.root.join(format!("aigit-{name}"));
    write_exec(
        &program,
        &format!(
            "#!/bin/sh\nset -eu\ntest \"$1 $2\" = 'agent-turn-start --json'\ncat > '{0}'\n{body}\n",
            scene.root.join(name).display()
        ),
    );
    scene.config(&format!("aigit.{name}.program"), program.to_str().unwrap());
}

#[test]
fn turn_start_is_gated_by_registration_capability_and_caller() {
    let scene = Scene::new("turn-start-gates", &["a", "b"]);
    plugin(&scene, "probe", "exit 1");
    let payload = base(&scene.dir("a"), "sa", "UserPromptSubmit");
    scene.host_reply("codex", &payload);
    assert!(!scene.root.join("probe").exists());
    scene.config("aigit-agent.turnStart.probe", "v1");
    let replay = scene.dir("b");
    let mut input: HookInput = serde_json::from_value(json!({
        "event":{"host":"codex","cwd":replay,"session":"sa","moment":"turn_start","raw":null}
    }))
    .unwrap();
    crate::common::replay::input(&input, &NoResolvers);
    input.replies.context = true;
    input.event.subagent = Some(serde_json::from_value(json!({"id":"child"})).unwrap());
    crate::common::replay::input(&input, &NoResolvers);
    assert!(!scene.root.join("probe").exists());
    scene.host_reply("codex", &payload);
    assert!(scene.root.join("probe").exists());
}

#[test]
fn turn_start_failures_preserve_reply_and_recording() {
    let scene = Scene::new("turn-start-failures", &["a"]);
    for (name, body) in [
        ("slow", "while :; do :; done"),
        ("error", "exit 7"),
        ("wrong", r#"echo '{"ok":true,"protocol":2,"text":"wrong"}'"#),
        ("empty", r#"echo '{"ok":true,"protocol":1,"text":null}'"#),
        (
            "long",
            r#"printf '{"ok":true,"protocol":1,"text":"%01001d"}\n' 1"#,
        ),
        ("good", r#"echo '{"ok":true,"protocol":1,"text":"hello"}'"#),
    ] {
        plugin(&scene, name, body);
        scene.config(&format!("aigit-agent.turnStart.{name}"), "v1");
    }
    let payload = base(&scene.dir("a"), "sa", "UserPromptSubmit");
    let output = scene.host_hook("codex", "UserPromptSubmit", &payload);
    assert!(output.status.success(), "{output:?}");
    let reply: Value = serde_json::from_slice(&output.stdout).unwrap();
    let text = Scene::said(&reply);
    assert!(
        text.contains("hello") && text.contains("截断") && !text.contains("wrong"),
        "{text}"
    );
    let errors = String::from_utf8_lossy(&output.stderr);
    for name in ["slow", "error", "wrong"] {
        assert!(errors.contains(name), "{errors}")
    }
    let input: Value = serde_json::from_slice(&fs::read(scene.root.join("good")).unwrap()).unwrap();
    let turns = scene.agent(&scene.repo, &["turns", "--json"]);
    let dir = aigit_plugin_kit::git::normalize_repo_path(scene.dir("a"));
    assert_eq!(
        input,
        json!({"protocol":1,"agent":"codex","session":"sa","dir":dir,"start":turns["turns"][0]["start"]})
    );
    let path = scene.write("a", "f.txt", "changed\n");
    scene.host_reply(
        "codex",
        &crate::common::post_tool(&scene.dir("a"), "sa", "Edit", json!({"file_path":path})),
    );
    assert_eq!(
        scene.aigit(&scene.dir("a"), &["ls"])["changes"][0]["versions"],
        1
    );
}

#[test]
fn on_write_runs_before_file_edit_once_and_falls_back_after_shell_write() {
    let scene = Scene::new("on-write", &["a"]);
    let log = scene.root.join("on-write.log");
    let program = scene.root.join("aigit-probe");
    write_exec(
        &program,
        &format!(
            "#!/bin/sh\nset -eu\ntest \"$1 $2\" = 'agent-on-write --json'\ncat >> '{0}'\nprintf '\\n' >> '{0}'\necho '{{\"ok\":true,\"protocol\":1,\"text\":\"auto-card-ready\"}}'\n",
            log.display()
        ),
    );
    scene.config("aigit.probe.program", program.to_str().unwrap());
    scene.config("aigit-agent.onWrite.probe", "v1");

    let dir = scene.dir("a");
    let f = dir.join("f.txt");
    let before = json!({
        "cwd": dir,
        "hook_event_name": "PreToolUse",
        "session_id": "sa",
        "tool_name": "Edit",
        "tool_use_id": "t1",
        "tool_input": {"file_path": f}
    });
    let out = scene.host_hook("codex", "PreToolUse", &before);
    assert!(out.status.success(), "{out:?}");
    let reply: Value = serde_json::from_slice(&out.stdout).unwrap_or_else(|e| {
        panic!(
            "stdout not JSON ({e}): stdout={:?} stderr={:?}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        )
    });
    assert!(
        Scene::said(&reply).contains("auto-card-ready"),
        "写前扩展的话应带回上下文：{reply} stderr={}",
        String::from_utf8_lossy(&out.stderr)
    );
    scene.write("a", "f.txt", "edited\n");
    let after = json!({
        "cwd": dir,
        "hook_event_name": "PostToolUse",
        "session_id": "sa",
        "tool_name": "Edit",
        "tool_use_id": "t1",
        "tool_input": {"file_path": f}
    });
    scene.host_reply("codex", &after);

    let first_lines: Vec<Value> = fs::read_to_string(&log)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(
        first_lines.len(),
        1,
        "同一次写工具调用不重复触发：{first_lines:?}"
    );
    assert_eq!(first_lines[0]["phase"], "before");
    assert_eq!(first_lines[0]["paths"], json!(["f.txt"]));

    // 通过 shell 改文件（BeforeTool 没有声明写路径），AfterTool 记版本后补触发 after。
    scene.write("a", "g.txt", "from-shell\n");
    let shell_after = json!({
        "cwd": dir,
        "hook_event_name": "PostToolUse",
        "session_id": "sa",
        "tool_name": "Bash",
        "tool_use_id": "t2",
        "tool_input": {"command": "echo hi > g.txt"}
    });
    scene.host_reply("codex", &shell_after);

    let all_lines: Vec<Value> = fs::read_to_string(&log)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(all_lines.len(), 2, "{all_lines:?}");
    assert_eq!(all_lines[1]["phase"], "after");
    assert_eq!(all_lines[1]["paths"], json!(["g.txt"]));
}

#[test]
fn turn_end_calls_registered_plugin_without_a_version() {
    let scene = Scene::new("turn-end-plugin", &["a"]);
    let program = scene.root.join("aigit-probe");
    write_exec(
        &program,
        &format!(
            r#"#!/bin/sh
set -eu
test "$1 $2" = 'agent-turn-end --json'
cat > '{}'
echo '{{"ok":true,"protocol":1,"text":null}}'
"#,
            scene.root.join("probe").display()
        ),
    );
    scene.config("aigit.probe.program", program.to_str().unwrap());
    scene.config("aigit-agent.turnEnd.probe", "v1");
    let dir = scene.dir("a");
    scene.host_reply("codex", &base(&dir, "sa", "UserPromptSubmit"));
    assert!(!scene.root.join("probe").exists());
    scene.host_reply("codex", &base(&dir, "sa", "Stop"));
    let input: Value =
        serde_json::from_slice(&fs::read(scene.root.join("probe")).unwrap()).unwrap();
    assert_eq!(input["session"], "sa");
    assert_eq!(input["protocol"], 1);
}

#[test]
fn keep_saves_a_turn_with_only_ignored_changes() {
    let scene = Scene::new("keep-turn", &["a"]);
    let dir = scene.dir("a");
    let bin = aigit_test_kit::cargo_bin!("aigit-keep");
    scene.config("aigit.keep.program", bin);
    scene.aigit(&dir, &["keep", "add", "/notes/"]);
    let session = "one";
    scene.host_reply("codex", &base(&dir, session, "SessionStart"));
    for _ in 0..2 {
        scene.host_reply("codex", &base(&dir, session, "UserPromptSubmit"));
        scene.write("a", "notes/item", "sample");
        scene.host_reply("codex", &base(&dir, session, "Stop"));
        let history = scene.aigit(&dir, &["keep", "log", "/notes/"]);
        assert_eq!(
            history["versions"].as_array().unwrap().len(),
            1,
            "{history}"
        );
    }
    assert_eq!(
        scene.aigit(&dir, &["ls"])["changes"]
            .as_array()
            .unwrap()
            .len(),
        0
    );
}
