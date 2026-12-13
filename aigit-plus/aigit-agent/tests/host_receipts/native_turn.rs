//! Black-box Claude Code `Stop` receipt tests for broken native stdout writes.

use crate::common::{Scene, base, tell};
use crate::held;
use serde_json::{Value, json};
use std::io::Write;
use std::process::{Command, Stdio};

fn stop_payload(scene: &Scene, dir: &str, session: &str) -> Value {
    let mut payload = base(&scene.dir(dir), session, "Stop");
    payload["stop_hook_active"] = json!(false);
    payload["background_tasks"] = json!([]);
    payload
}

fn setup_broken_stop(label: &str) -> (Scene, Value, usize) {
    let scene = Scene::new(label, &["a"]);
    scene.session_start("a", "sa");
    scene.edit("a", "sa", "f.txt", "turn work\n");
    assert!(scene.queue().is_empty(), "edit alone does not land");
    tell(
        &scene,
        "a",
        &["--key", "t", "--todo", "--text", "retry-stop"],
    );
    let payload = stop_payload(&scene, "a", "sa");

    let mut cmd = Command::new(env!("CARGO_BIN_EXE_aigit-agent"));
    scene.env(&mut cmd);
    let mut child = cmd
        .args(["hook", "claude", "Stop"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    // Close stdout before writing stdin so the native Continue reply fails to flush.
    drop(child.stdout.take());
    writeln!(child.stdin.take().unwrap(), "{payload}").unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(!out.status.success(), "{out:?}");
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("stdout"),
        "{out:?}"
    );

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
    let (scene, stop, landed) = setup_broken_stop("native-stop-pipe");

    let retry = scene.hook(&stop);
    assert_eq!(retry["decision"], "block", "{retry}");
    assert!(Scene::said(&retry).contains("retry-stop"), "{retry}");
    assert!(held(&scene, "t").is_none(), "confirmed Stop consumes todo");
    scene.settle();
    assert_eq!(scene.queue().len(), landed, "no duplicate landing");

    assert!(scene.hook(&stop).is_null(), "no repeat on next Stop");
    assert!(scene.prompt("a", "sa").is_null(), "no repeat on next turn");
    assert_eq!(scene.queue().len(), landed, "still no duplicate landing");
}

#[test]
fn broken_native_stop_stdout_delivers_on_next_prompt_without_landing_twice() {
    let (scene, stop, landed) = setup_broken_stop("native-stop-prompt");

    let prompt = scene.prompt("a", "sa");
    assert_eq!(
        prompt["hookSpecificOutput"]["hookEventName"], "UserPromptSubmit",
        "{prompt}"
    );
    assert!(Scene::said(&prompt).contains("retry-stop"), "{prompt}");
    assert!(
        held(&scene, "t").is_none(),
        "confirmed prompt consumes todo"
    );
    assert!(scene.hook(&stop).is_null(), "normal Stop stays quiet");
    scene.settle();
    assert_eq!(scene.queue().len(), landed, "no duplicate landing");
}
