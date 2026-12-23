//! Native adapter receipts for broken stdout writes and delayed confirmations.

use super::super::held;
use crate::common::{Scene, base, post_tool, tell};
use serde_json::{Value, json};

fn stop_payload(scene: &Scene, dir: &str, session: &str) -> Value {
    let mut payload = base(&scene.dir(dir), session, "Stop");
    payload["stop_hook_active"] = json!(false);
    payload["background_tasks"] = json!([]);
    payload
}

fn setup_broken_stop(host: &str, label: &str) -> (Scene, Value, usize) {
    let scene = Scene::new(&format!("{label}-{host}"), &["a"]);
    let dir = scene.dir("a");
    scene.host_reply(host, &base(&dir, "sa", "SessionStart"));
    let path = scene.write("a", "f.txt", "turn work\n");
    scene.host_reply(
        host,
        &post_tool(&dir, "sa", "Edit", json!({"file_path": path})),
    );
    assert!(scene.queue().is_empty(), "edit alone does not land");
    tell(
        &scene,
        "a",
        &[
            "--key",
            "t",
            "--todo",
            "--to-responsible",
            "--text",
            "retry-stop",
        ],
    );
    let payload = stop_payload(&scene, "a", "sa");

    super::broken_stdout(&scene, host, "Stop", &payload);
    let waiting = held(&scene, "t").expect("failed Stop stdout must keep the todo");
    assert_eq!(waiting["sent"], false, "{waiting}");
    scene.settle();
    assert_eq!(scene.on_main("f.txt").as_deref(), Some("turn work\n"));
    let landed = scene.queue().len();
    assert_eq!(landed, 1, "turn end landed the work once");
    (scene, payload, landed)
}

#[test]
fn broken_native_stop_stdout_retries_and_confirms_without_landing_twice() {
    for host in ["claude", "codex"] {
        let (scene, stop, landed) = setup_broken_stop(host, "native-stop-pipe");

        let retry = scene.host_reply(host, &stop);
        assert_eq!(retry["decision"], "block", "{retry}");
        assert!(Scene::said(&retry).contains("retry-stop"), "{retry}");
        assert!(held(&scene, "t").is_none(), "confirmed Stop consumes todo");
        scene.settle();
        assert_eq!(scene.queue().len(), landed, "no duplicate landing");

        assert!(
            scene.host_reply(host, &stop).is_null(),
            "no repeat on next Stop"
        );
        assert!(
            scene
                .host_reply(host, &base(&scene.dir("a"), "sa", "UserPromptSubmit"))
                .is_null(),
            "no repeat on next turn"
        );
        assert_eq!(scene.queue().len(), landed, "still no duplicate landing");
    }
}

#[test]
fn broken_native_stop_stdout_delivers_on_next_prompt_without_landing_twice() {
    for host in ["claude", "codex"] {
        let (scene, stop, landed) = setup_broken_stop(host, "native-stop-prompt");

        let prompt = scene.host_reply(host, &base(&scene.dir("a"), "sa", "UserPromptSubmit"));
        assert_eq!(
            prompt["hookSpecificOutput"]["hookEventName"], "UserPromptSubmit",
            "{prompt}"
        );
        assert!(Scene::said(&prompt).contains("retry-stop"), "{prompt}");
        assert!(
            held(&scene, "t").is_none(),
            "confirmed prompt consumes todo"
        );
        assert!(
            scene.host_reply(host, &stop).is_null(),
            "normal Stop stays quiet"
        );
        scene.settle();
        assert_eq!(scene.queue().len(), landed, "no duplicate landing");
    }
}

#[test]
fn broken_agy_stop_and_pre_invocation_stdout_retry_without_double_landing() {
    let scene = Scene::new("native-stop-agy", &["a"]);
    let dir = scene.dir("a");
    let start = json!({
        "hookEventName": "SessionStart",
        "conversationId": "sa",
        "rootConversationId": "sa",
        "cwd": dir
    });
    assert!(
        scene
            .host_hook("agy", "SessionStart", &start)
            .status
            .success()
    );
    let path = scene.write("a", "f.txt", "agy turn work\n");
    let post = json!({
        "hookEventName": "PostToolUse",
        "conversationId": "sa",
        "rootConversationId": "sa",
        "cwd": dir,
        "toolCall": {"id": "e1", "name": "edit_file", "args": {"Path": path}},
        "result": "ok",
        "error": ""
    });
    assert!(
        scene
            .host_hook("agy", "PostToolUse", &post)
            .status
            .success()
    );
    tell(
        &scene,
        "a",
        &[
            "--key",
            "t",
            "--todo",
            "--to-responsible",
            "--text",
            "retry-agy-stop",
        ],
    );
    let stop = json!({
        "hookEventName": "Stop",
        "conversationId": "sa",
        "rootConversationId": "sa",
        "cwd": dir,
        "terminationReason": "NO_TOOL_CALL",
        "fullyIdle": true,
        "error": "",
        "continuationActive": false
    });
    super::broken_stdout(&scene, "agy", "Stop", &stop);
    let waiting = held(&scene, "t").expect("failed agy Stop stdout must keep the todo");
    assert_eq!(waiting["sent"], false, "{waiting}");
    scene.settle();
    assert_eq!(scene.on_main("f.txt").as_deref(), Some("agy turn work\n"));
    let landed = scene.queue().len();
    assert_eq!(landed, 1, "turn end landed once");

    let pre = json!({
        "hookEventName": "PreInvocation",
        "conversationId": "sa",
        "rootConversationId": "sa",
        "cwd": dir,
        "invocationNum": 2
    });
    super::broken_stdout(&scene, "agy", "PreInvocation", &pre);
    assert!(
        held(&scene, "t").is_some(),
        "failed PreInvocation keeps todo"
    );

    let out = scene.host_hook("agy", "PreInvocation", &pre);
    assert!(out.status.success(), "{out:?}");
    let reply: Value = serde_json::from_slice(&out.stdout).unwrap();
    let text = reply["injectSteps"][0]["systemMessage"]["systemMessage"]
        .as_str()
        .unwrap_or("");
    assert!(text.contains("retry-agy-stop"), "{reply}");
    assert!(
        held(&scene, "t").is_none(),
        "confirmed PreInvocation consumes todo"
    );
    scene.settle();
    assert_eq!(scene.queue().len(), landed, "no duplicate landing");
}

#[test]
fn same_session_id_on_agy_and_dsh_keeps_late_receipts_in_their_directories() {
    use crate::common::{dsh_bin, wake};
    use crate::wire::{Host, WirePipe};
    use aigit_agent::contract::Host as _;
    use aigit_host_dsh::Dsh;
    use std::time::Duration;

    let scene = Scene::new("native-receipt-cross-host", &["a", "b"]);
    let session = "shared-session";
    let dsh = Host::with_program(&scene, "b", "dsh", dsh_bin().to_owned());
    wake::agy_session_start(&scene, "a", session);
    let start = json!({
        "hook": "agent/created", "dsh_event": "agent/created",
        "session_id": session, "cwd": scene.dir("b"), "source": "startup"
    });
    let out = scene.host_hook("dsh", "agent/created", &start);
    assert!(out.status.success(), "{out:?}");
    for (dir, host) in [("a", "agy"), ("b", "dsh")] {
        let state = scene.state(dir);
        assert_eq!(state["session"]["host"], host);
        assert_eq!(state["session"]["id"], session);
    }
    tell(
        &scene,
        "a",
        &[
            "--key",
            "shared",
            "--todo",
            "--to-responsible",
            "--text",
            "agy only",
        ],
    );
    dsh.send("shared", "dsh only");
    let stop = json!({
        "hook": "agent/turn-stopping", "dsh_event": "agent/turn-stopping",
        "session_id": session, "cwd": scene.dir("b"), "turn": 1,
        "stop_reason": "completed", "active_jobs": 0, "active_subagents": 0, "continued": false
    });
    // Hold the v1 receipt open after Dsh has parsed the real turn-end event.
    let event = Dsh
        .parse(Some("agent/turn-stopping"), &stop)
        .unwrap()
        .unwrap();
    let mut request = serde_json::to_value(Dsh.normalize(&event)).unwrap();
    request["wake"] = json!(Dsh.wake_capabilities());
    let mut pipe = WirePipe::start(&dsh, &request);
    let response = pipe.read();
    assert_eq!(response["ack"], true, "{response}");
    let reason = response["reply"]["reason"].as_str().unwrap();
    assert!(
        reason.contains("dsh only") && !reason.contains("agy only"),
        "{response}"
    );
    assert_eq!(dsh.pending("shared").unwrap()["sent"], true);

    let agy = wake::agy_stop(&scene, "a", session, true, false);
    let agy_reason = agy["reason"].as_str().unwrap();
    assert!(
        agy_reason.contains("agy only") && !agy_reason.contains("dsh only"),
        "{agy}"
    );
    assert!(held(&scene, "shared").is_none());
    assert_eq!(dsh.pending("shared").unwrap()["text"], "dsh only");

    dsh.send("shared", "dsh replacement");
    assert!(pipe.is_waiting());
    let late = pipe.confirm(true);
    assert_eq!(late["confirmed"], false, "{late}");
    assert!(pipe.wait_exit(Duration::from_secs(4)));
    assert_eq!(dsh.pending("shared").unwrap()["text"], "dsh replacement");

    // Only a real failed delivery makes a fresh todo due at the next pre-step.
    super::broken_stdout(&scene, "dsh", "agent/turn-stopping", &stop);
    assert_eq!(dsh.pending("shared").unwrap()["sent"], false);
    let pre = json!({
        "hook": "agent/pre-step", "dsh_event": "agent/pre-step",
        "session_id": session, "cwd": scene.dir("b"), "turn": 2, "step": 1
    });
    let out = scene.host_hook("dsh", "agent/pre-step", &pre);
    assert!(out.status.success(), "{out:?}");
    let reply: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(reply["action"], "context");
    let text = reply["text"].as_str().unwrap();
    assert!(
        text.contains("dsh replacement") && !text.contains("agy only"),
        "{reply}"
    );
    assert!(dsh.pending("shared").is_none());
    assert!(held(&scene, "shared").is_none());
}
