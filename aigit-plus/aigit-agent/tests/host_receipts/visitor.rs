//! The visitor may read a target note, but only the origin owns its main-checkout warning.
use crate::common::{Scene, undelivered};
use serde_json::{Value, json};

fn start(scene: &Scene) {
    let payload = json!({"hook": "agent/created", "dsh_event": "agent/created",
        "session_id": "sa", "cwd": scene.dir("a"), "source": "startup"});
    let out = scene.host_hook("dsh", "agent/created", &payload);
    assert!(out.status.success(), "{out:?}");
}

fn write_across_dirs(scene: &Scene, session: &str) -> Value {
    let b = scene.write("b", "f.txt", "visitor\n");
    let main = scene.repo.join("oops-main.txt");
    std::fs::write(&main, "oops\n").unwrap();
    let patch = format!(
        "*** Update File: {}\n@@\n-one\n+visitor\n*** Update File: {}\n@@\n-one\n+oops\n",
        b.display(),
        main.display()
    );
    json!({"hook":"tools/post-execute", "session_id":session, "cwd":scene.dir("a"),
        "tool_name":"apply_patch", "tool_input":{"input":patch}, "tool_result":{"is_error":false}})
}

fn next_turn(scene: &Scene) -> String {
    let payload = json!({"hook":"agent/pre-step","dsh_event":"agent/pre-step", "session_id":"sa",
        "cwd":scene.dir("a"),"turn":1,"step":1});
    let out = scene.host_hook("dsh", "agent/pre-step", &payload);
    assert!(out.status.success(), "{out:?}");
    String::from_utf8(out.stdout).unwrap()
}

fn pending(scene: &Scene, dir: &str) -> bool {
    undelivered(scene, dir).iter().any(|n| {
        n["text"]
            .as_str()
            .is_some_and(|s| s.contains("oops-main.txt"))
    })
}

#[test]
fn visitor_delivers_warning_inline_in_origin_without_polluting_target() {
    let scene = Scene::new("visitor-receipt", &["a", "b"]);
    start(&scene);
    let payload = write_across_dirs(&scene, "sa");
    let out = scene.host_hook("dsh", "tools/post-execute", &payload);
    assert!(out.status.success(), "{out:?}");
    let reply = String::from_utf8(out.stdout).unwrap();
    assert!(reply.contains("oops-main.txt"), "{reply}");
    // Non-todo informational warning settles immediately in 1 lock and never leaks to target `b`.
    assert!(!pending(&scene, "a"));
    assert!(!pending(&scene, "b"));
    let before = scene.status("b")["status"]["version"]["commit"].clone();
    assert!(before.is_string());
    assert!(!next_turn(&scene).contains("oops-main.txt"));
    assert_eq!(scene.status("b")["status"]["version"]["commit"], before);
}

#[test]
fn child_visits_use_the_proven_root_and_disposal_does_not_reopen_a_child() {
    let scene = Scene::new("visitor-child-root", &["a", "b"]);
    start(&scene);
    let child = |root: &str| json!({"id":"child", "parent_is_root":true, "root_session":root});
    let mut local = json!({"hook":"agent/created","session_id":"child","cwd":scene.dir("a"),
                           "subagent":child("other")});
    let before = scene.state("a")["session"].clone();
    let wrong = scene.host_hook("dsh", "agent/created", &local);
    // The adapter reports a rejected session to the bridge without a native reply.
    assert!(
        wrong.status.code() == Some(1) && wrong.stdout.is_empty(),
        "{wrong:?}"
    );
    assert!(
        String::from_utf8_lossy(&wrong.stderr).contains("会话号已变化"),
        "{wrong:?}"
    );
    assert_eq!(scene.state("a")["session"], before);

    local["hook"] = json!("session/disposed");
    local["subagent"] = child("sa");
    let end = scene.host_hook("dsh", "session/disposed", &local);
    assert!(end.status.success() && end.stderr.is_empty(), "{end:?}");
    assert_eq!(scene.state("a")["session"], before);

    let mut payload = write_across_dirs(&scene, "child");
    payload["subagent"] = child("sa");
    let out = scene.host_hook("dsh", "tools/post-execute", &payload);
    assert!(out.status.success(), "{out:?}");
    let reply = String::from_utf8(out.stdout).unwrap();
    assert!(reply.contains("oops-main.txt"), "{reply}");
    assert!(!pending(&scene, "a"));
    assert!(!pending(&scene, "b"));
}

#[test]
fn visitor_from_another_session_does_not_leave_warning_for_current_owner() {
    let scene = Scene::new("visitor-wrong-session", &["a", "b"]);
    start(&scene);
    let payload = write_across_dirs(&scene, "other");
    let out = scene.host_hook("dsh", "tools/post-execute", &payload);
    assert!(out.status.success(), "{out:?}");
    assert!(!pending(&scene, "a"));
    assert!(!pending(&scene, "b"));
    assert!(!next_turn(&scene).contains("oops-main.txt"));
}
