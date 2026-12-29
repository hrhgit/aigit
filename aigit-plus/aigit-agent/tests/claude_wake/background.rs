//! Background work and model work are separate: once the model stops, a task
//! still running in the background keeps its hold but never withholds todos.

use super::*;

fn tell(scene: &Scene, session: &str, key: &str, text: &str) {
    let args = ["--key", key, "--todo", "--to", session, "--text", text];
    let (code, told) = tell_cmd(scene, "a", &args);
    assert_eq!(code, 0, "{told}");
}

#[test]
fn stop_with_background_task_is_idle_and_wakes() {
    let scene = Scene::new("cw-bg-idle", &["a"]);
    let fake = FakeClaude::start();
    let sock = &fake.path;
    let messaging = Some((sock.as_path(), "tok-bg"));
    write_claude_session(&scene, 5008, "sess-bg", sock, "idle", &scene.dir("a"));
    claude_session_start(&scene, "a", "sess-bg", messaging);
    assert!(claude_stop(&scene, "a", "sess-bg", 1, messaging).is_null());

    let st = scene.agent_status("a");
    assert!(st["idle"].is_u64(), "{st}");
    assert_eq!(st["idle_confirmed"], false, "{st}");

    tell(&scene, "sess-bg", "card", "派工完成");
    let conns = fake.take();
    assert_eq!(conns.len(), 1, "{conns:?}");
    assert_eq!(conns[0][1]["message"]["content"], "aigit 转交：派工完成");
    assert_eq!(scene.agent_status("a")["held"], json!([]));
}

#[test]
fn todo_arriving_mid_turn_is_handed_over_at_stop_with_background_task() {
    let scene = Scene::new("cw-bg-stop", &["a"]);
    let fake = FakeClaude::start();
    let sock = &fake.path;
    let messaging = Some((sock.as_path(), "tok-bg2"));
    write_claude_session(&scene, 5009, "sess-bg2", sock, "busy", &scene.dir("a"));
    claude_session_start(&scene, "a", "sess-bg2", messaging);

    tell(&scene, "sess-bg2", "card", "派工完成");
    assert!(fake.take().is_empty(), "the model is still working");

    let reply = claude_stop(&scene, "a", "sess-bg2", 1, messaging);
    assert_eq!(reply["decision"], "block", "{reply}");
    assert!(reply["reason"].as_str().unwrap().contains("派工完成"));
    assert_eq!(scene.agent_status("a")["held"], json!([]));
}
