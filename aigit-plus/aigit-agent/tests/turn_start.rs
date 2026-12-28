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
