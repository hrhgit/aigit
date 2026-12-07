//! The end of a session (docs/plus/agent/README.md, "送话" and "一直不解决
//! 就报警"): notes are dropped, nobody would read them; interrupts wait for
//! the next session, with an alarm meanwhile.

mod common;

use common::{Scene, wait_for};
use serde_json::Value;

fn tell(scene: &Scene, dir: &str, args: &[&str]) -> Value {
    let dir = scene.dir(dir);
    let mut all = vec!["tell", "--dir", dir.to_str().unwrap()];
    all.extend_from_slice(args);
    scene.agent(&scene.repo, &all)
}

fn alarm_kinds(status: &Value) -> Vec<String> {
    status["alarms"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| a["kind"].as_str().unwrap().to_string())
        .collect()
}

fn pending(status: &Value) -> Vec<Value> {
    status["pending"].as_array().unwrap().clone()
}

#[test]
fn session_ended_with_only_notes_left_raises_no_alarm() {
    let scene = Scene::new("end-notes", &["a"]);
    // Anything waiting would be an alarm at once.
    scene.config("aigit-agent.alarmAfter", "0");
    scene.session_start("a", "s1");
    scene.edit("a", "s1", "src/lib.rs", "pub fn x() { 1; }\n");
    scene.git(&scene.dir("a"), &["commit", "-qam", "x one"]);
    scene.bash("a", "s1", "git commit -am 'x one'");
    tell(
        &scene,
        "a",
        &["--key", "k", "--text", "aigit-bigfile：知道就行"],
    );
    // The turn ends, the commit lands; the notes cannot be said there.
    assert!(scene.stop("a", "s1", Some(0), false).is_null());
    assert_eq!(scene.on_main("src/lib.rs").unwrap(), "pub fn x() { 1; }\n");
    // "Landed", the plugin's note, and maybe "main brought in": all notes.
    let before = pending(&scene.agent_status("a"));
    assert!(before.len() >= 2, "{before:?}");
    assert!(before.iter().all(|p| p["interrupt"] == false), "{before:?}");
    scene.session_end("a", "s1");
    let status = scene.agent_status("a");
    assert!(pending(&status).is_empty(), "{status}");
    assert!(alarm_kinds(&status).is_empty(), "{status}");
    // The next session hears only the reminder.
    let said = Scene::said(&scene.session_start("a", "s2"));
    assert!(said.contains("git commit"), "{said}");
    assert!(!said.contains("进了主干"), "{said}");
    assert!(!said.contains("知道就行"), "{said}");
}

#[test]
fn session_ended_with_an_interrupt_alarms_and_hands_it_over_next_session() {
    let scene = Scene::new("end-interrupt", &["a"]);
    scene.session_start("a", "s1");
    tell(
        &scene,
        "a",
        &[
            "--key",
            "t",
            "--interrupt",
            "--text",
            "aigit-test：主干坏了",
        ],
    );
    tell(
        &scene,
        "a",
        &["--key", "n", "--text", "aigit-bigfile：知道就行"],
    );
    scene.session_end("a", "s1");
    let status = scene.agent_status("a");
    assert_eq!(alarm_kinds(&status), ["session_ended"], "{status}");
    let text = status["alarms"][0]["text"].as_str().unwrap();
    assert!(text.contains("打断"), "{text}");
    let left = pending(&status);
    assert_eq!(left.len(), 1, "{status}");
    assert_eq!(left[0]["interrupt"], true);
    let said = Scene::said(&scene.session_start("a", "s2"));
    assert!(said.contains("aigit 转交：aigit-test：主干坏了"), "{said}");
    assert!(!said.contains("知道就行"), "{said}");
    assert!(alarm_kinds(&scene.agent_status("a")).is_empty());
}

#[test]
fn notes_after_the_session_ended_are_not_kept() {
    let scene = Scene::new("end-later", &["a"]);
    scene.agent(&scene.repo, &["install"]);
    scene.session_start("a", "s1");
    scene.edit("a", "s1", "src/lib.rs", "pub fn x() { 2; }\n");
    scene.git(&scene.dir("a"), &["commit", "-qam", "x two"]);
    scene.bash("a", "s1", "git commit -am 'x two'");
    scene.session_end("a", "s1");
    // A note from another plugin: not kept.
    let told = tell(
        &scene,
        "a",
        &["--key", "n", "--text", "aigit-bigfile：知道就行"],
    );
    assert_eq!(told["waiting"], false, "{told}");
    // The landing's result comes in through the event reader: "landed" is
    // a note, not kept either.
    scene.settle();
    scene.aigit(&scene.repo, &["plugin", "run"]);
    wait_for("a marked", || scene.state("a")["stirred"].is_u64());
    let status = scene.agent_status("a");
    assert!(pending(&status).is_empty(), "{status}");
    assert!(status["landing"].as_array().unwrap().is_empty(), "{status}");
    assert!(alarm_kinds(&status).is_empty(), "{status}");
    // An interrupt is kept.
    let told = tell(
        &scene,
        "a",
        &[
            "--key",
            "t",
            "--interrupt",
            "--text",
            "aigit-test：主干坏了",
        ],
    );
    assert_eq!(told["waiting"], true, "{told}");
    // A new session: handed over, and notes are kept again.
    let said = Scene::said(&scene.session_start("a", "s2"));
    assert!(said.contains("aigit-test：主干坏了"), "{said}");
    assert!(
        !said.contains("进了主干") && !said.contains("知道就行"),
        "{said}"
    );
    let told = tell(
        &scene,
        "a",
        &["--key", "m", "--text", "aigit-bigfile：又一条"],
    );
    assert_eq!(told["waiting"], true, "{told}");
    assert!(Scene::said(&scene.read("a", "s2")).contains("又一条"));
}
