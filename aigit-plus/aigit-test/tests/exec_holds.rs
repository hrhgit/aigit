//! The other cases are in `aigit-run`. This one goes through the old command,
//! which the agent plugin still writes.

use crate::common::{Lab, agent_bin};
use serde_json::json;
use std::fs;
use std::process::Stdio;

#[test]
fn background_exec_keeps_the_running_tree_stable_and_leaves_the_session_free() {
    let lab = Lab::new("exec-other-dir");
    lab.link_bin(agent_bin(), "aigit-agent");
    let session = lab.repo();
    let target = lab.connect("target-work");
    let peer = lab.connect("peer");
    let adapter = lab.start_session(&session, "claude", "session-a");
    let before = lab.main();
    let command = r#"cd "$HOME/target-work/a" && aigit test exec -- sh -c 'touch "$HOME/running"; while test -f "$HOME/running"; do sleep 0.05; done; cat file.txt'"#;
    let hook = |name: &str| {
        let mut payload = json!({
            "hook_event_name": name, "session_id": "session-a", "cwd": session,
            "tool_name": "Bash", "tool_use_id": "build-in-b",
            "tool_input": {"command": command, "run_in_background": true},
        });
        if name == "PostToolUse" {
            payload["tool_response"] = json!({"backgroundTaskId": "build-task"});
        }
        if name == "Stop" {
            payload = json!({"hook_event_name": name, "session_id": "session-a", "cwd": session,
                "background_tasks": [{"id":"build-task", "type":"shell", "command":command}]});
        }
        let result = lab.run_program(
            &adapter,
            &session,
            &["hook", name],
            &[],
            Some(&payload.to_string()),
        );
        assert_eq!(result.code, 0, "{result:?}");
    };
    hook("PreToolUse");
    assert_eq!(lab.aigit_ok(&session, &["hold"])["held"], false);
    let mut child = lab
        .command("sh", &session)
        .env("AIGIT_AGENT", "claude/session-a")
        .args(["-c", command])
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let running = lab.root.join("running");
    lab.wait_until("command in target directory", || {
        assert!(child.try_wait().unwrap().is_none());
        running.exists()
    });
    hook("PostToolUse");
    let after_launch = lab.aigit_ok(&session, &["hold"]);
    hook("Stop");
    let main = lab.land_file(&peer, "a/file.txt", "from peer\n");
    let during = lab.git(&target, &["rev-parse", "HEAD"]);
    let active = lab.aigit_ok(&target, &["hold", "--list"]);
    let session_holds = lab.aigit_ok(&session, &["hold", "--list"]);
    fs::remove_file(running).unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success(), "{output:?}");
    assert_eq!(during, before, "test sources changed during exec");
    assert_eq!(output.stdout, b"ok\n");
    assert_eq!(active["held"], true, "{active}");
    assert_eq!(after_launch["held"], false, "{after_launch}");
    assert_eq!(session_holds["held"], false, "{session_holds}");
    assert_eq!(lab.git(&session, &["rev-parse", "HEAD"]), main);
    assert_eq!(lab.aigit_ok(&target, &["hold"])["held"], false);
    // The next ordinary landing must bring in the missed file as well.
    let next = lab.land_file(&peer, "next.txt", "after exec\n");
    assert_ne!(next, main);
    assert_eq!(lab.git(&target, &["rev-parse", "HEAD"]), next);
    assert_eq!(
        fs::read_to_string(target.join("a/file.txt")).unwrap(),
        "from peer\n"
    );
}
