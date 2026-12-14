//! Black-box Claude Code and Codex `Stop` receipt tests for broken native stdout writes.

use crate::common::{Scene, base, post_tool, tell};
use crate::held;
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
        &["--key", "t", "--todo", "--text", "retry-stop"],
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
