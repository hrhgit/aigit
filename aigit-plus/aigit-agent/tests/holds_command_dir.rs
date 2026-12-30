use crate::common::{Scene, assert_idle_unconfirmed, base, kernel_holds};
use serde_json::json;

#[test]
fn claude_background_directory_hint_releases_only_the_launching_tool() {
    let scene = Scene::new("claude-background-dir", &["a", "b"]);
    scene.session_start("a", "s");
    let mut event = base(&scene.dir("a"), "s", "PreToolUse");
    let command = "cd ../b && sleep 30";
    event["tool_name"] = json!("Bash");
    event["tool_use_id"] = json!("tool");
    event["tool_input"] = json!({"command": command, "run_in_background":true});
    scene.hook(&event);
    assert!(kernel_holds(&scene, "a"));
    assert!(!kernel_holds(&scene, "b"));
    event["hook_event_name"] = json!("PostToolUse");
    event["tool_response"] = json!({"backgroundTaskId":"task", "backgroundCwdHint":"opaque"});
    scene.hook(&event);
    assert!(!kernel_holds(&scene, "a"));
    let mut stop = base(&scene.dir("a"), "s", "Stop");
    stop["background_tasks"] = json!([{"id":"task","type":"shell","command":command}]);
    scene.hook(&stop);
    assert_idle_unconfirmed(&scene, "a");
    assert!(!kernel_holds(&scene, "a"));
    assert!(!kernel_holds(&scene, "b"));

    event["tool_use_id"] = json!("local");
    event["tool_input"]["command"] = json!("sleep 60");
    event["tool_response"] = json!({"backgroundTaskId":"here"});
    scene.hook(&event);
    stop["background_tasks"]
        .as_array_mut()
        .unwrap()
        .push(json!({
            "id":"here", "type":"shell", "command":"sleep 60"
        }));
    scene.hook(&stop);
    assert!(kernel_holds(&scene, "a"));
}

#[test]
fn codex_workdir_holds_the_command_directory_until_the_late_post() {
    for explicit_input in [false, true] {
        let scene = Scene::new("codex-command-dir", &["a", "b"]);
        scene.host_reply("codex", &base(&scene.dir("a"), "s", "SessionStart"));
        scene.session_start("b", "resident");
        let mut event = base(&scene.dir("b"), "s", "PreToolUse");
        event["tool_name"] = json!("Bash");
        event["tool_use_id"] = json!("call-shell");
        event["tool_input"] = json!({"command":"sleep 2 && pwd"});
        if explicit_input {
            event["cwd"] = json!(scene.dir("a"));
            event["tool_name"] = json!("exec_command");
            event["tool_input"] = json!({"cmd":"sleep 2 && pwd", "workdir":"../b"});
        } else {
            let transcript = scene.root.join("session.jsonl");
            let header = json!({"type":"session_meta", "payload":{"id":"s", "cwd":scene.dir("a")}});
            std::fs::write(&transcript, header.to_string()).unwrap();
            event["transcript_path"] = json!(transcript);
        }
        scene.host_reply("codex", &event);
        assert!(!kernel_holds(&scene, "a"), "{event}");
        assert!(kernel_holds(&scene, "b"), "{event}");
        event["hook_event_name"] = json!("PostToolUse");
        event["tool_response"] = json!("done");
        scene.host_reply("codex", &event);
        assert!(!kernel_holds(&scene, "b"));
        assert_eq!(scene.state("b")["session"]["id"], "resident");
    }
}
