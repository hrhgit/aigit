//! `aigit agent tell` and `aigit agent status` (docs/plus/agent/README.md,
//! "给别的插件用的命令").

mod common;

use common::Scene;

fn tell(scene: &Scene, dir: &str, args: &[&str]) -> serde_json::Value {
    let dir = scene.dir(dir);
    let mut all = vec!["tell", "--dir", dir.to_str().unwrap()];
    all.extend_from_slice(args);
    scene.agent(&scene.repo, &all)
}

#[test]
fn a_note_is_handed_over_once_and_replaced_by_the_same_key() {
    let scene = Scene::new("tell-note", &["a"]);
    let told = tell(
        &scene,
        "a",
        &[
            "--key",
            "big",
            "--text",
            "aigit-bigfile：src/lib.rs 快 1000 行了",
        ],
    );
    assert_eq!(told["ok"], true, "{told}");
    assert_eq!(told["waiting"], true);
    assert_eq!(told["interrupt"], false);
    // Said again before it was handed over: replaced, one message.
    tell(
        &scene,
        "a",
        &[
            "--key",
            "big",
            "--text",
            "aigit-bigfile：src/lib.rs 有 1200 行了",
        ],
    );
    let pending = &scene.agent_status("a")["pending"];
    assert_eq!(pending.as_array().unwrap().len(), 1, "{pending}");
    let said = Scene::said(&scene.pre_read("a", "s1"));
    assert_eq!(said, "（aigit 转交）aigit-bigfile：src/lib.rs 有 1200 行了");
    assert!(Scene::said(&scene.pre_read("a", "s1")).is_empty(), "once");
    // The same words again are not said again; new words are.
    let same = tell(
        &scene,
        "a",
        &[
            "--key",
            "big",
            "--text",
            "aigit-bigfile：src/lib.rs 有 1200 行了",
        ],
    );
    assert_eq!(same["waiting"], false);
    assert!(Scene::said(&scene.pre_read("a", "s1")).is_empty());
    tell(
        &scene,
        "a",
        &["--key", "big", "--text", "aigit-bigfile：拆好了"],
    );
    assert!(Scene::said(&scene.pre_read("a", "s1")).contains("拆好了"));
}

#[test]
fn clear_takes_back_what_was_not_handed_over() {
    let scene = Scene::new("tell-clear", &["a"]);
    tell(
        &scene,
        "a",
        &[
            "--key",
            "k",
            "--interrupt",
            "--text",
            "aigit-test：主干坏了",
        ],
    );
    let cleared = tell(&scene, "a", &["--key", "k", "--clear"]);
    assert_eq!(cleared["cleared"], true, "{cleared}");
    assert_eq!(cleared["waiting"], false);
    assert!(Scene::said(&scene.pre_read("a", "s1")).is_empty());
    assert!(
        scene.agent_status("a")["pending"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    let again = tell(&scene, "a", &["--key", "k", "--clear"]);
    assert_eq!(again["cleared"], false);
}

#[test]
fn an_interrupt_is_marked_as_aigit_and_keeps_the_turn_going() {
    let scene = Scene::new("tell-interrupt", &["a"]);
    tell(
        &scene,
        "a",
        &[
            "--key",
            "test",
            "--interrupt",
            "--text",
            "aigit-test：主干在 abc123 坏了，请修",
        ],
    );
    tell(
        &scene,
        "a",
        &["--key", "note", "--text", "aigit-bigfile：知道就行"],
    );
    // At the end of a turn only the interrupt can be said: it keeps the
    // turn going; the note waits.
    let answer = scene.stop("a", "s1", None, false);
    assert_eq!(answer["decision"], "block", "{answer}");
    let reason = answer["reason"].as_str().unwrap();
    assert_eq!(reason, "aigit 转交：aigit-test：主干在 abc123 坏了，请修");
    let said = Scene::said(&scene.prompt("a", "s1"));
    assert_eq!(said, "（aigit 转交）aigit-bigfile：知道就行");
}

#[test]
fn several_messages_at_once_become_one() {
    let scene = Scene::new("tell-merge", &["a"]);
    tell(&scene, "a", &["--key", "one", "--text", "第一条"]);
    tell(
        &scene,
        "a",
        &["--key", "two", "--interrupt", "--text", "第二条"],
    );
    let said = Scene::said(&scene.pre_read("a", "s1"));
    assert_eq!(said, "aigit 转交：第二条\n（aigit 转交）第一条");
}

#[test]
fn tell_refuses_what_it_cannot_do() {
    let scene = Scene::new("tell-bad", &["a"]);
    let out = scene.agent(
        &scene.repo,
        &[
            "tell",
            "--dir",
            scene.home.to_str().unwrap(),
            "--key",
            "k",
            "--text",
            "x",
        ],
    );
    assert_eq!(out["ok"], false);
    assert_eq!(out["error"], "not_aigit");
    let out = tell(&scene, "a", &["--key", "k"]);
    assert_eq!(out["error"], "usage");
    let out = tell(&scene, "a", &["--key", "k", "--text", "x", "--clear"]);
    assert_eq!(out["error"], "usage");
}

#[test]
fn status_has_fixed_fields_and_a_waiting_alarm() {
    let scene = Scene::new("status", &["a"]);
    scene.config("aigit-agent.alarmAfter", "0");
    tell(&scene, "a", &["--key", "k", "--text", "x"]);
    let status = scene.agent_status("a");
    for field in [
        "dir",
        "session",
        "session_ended",
        "last_hook",
        "pending",
        "alarms",
        "blocked",
        "main_conflict",
        "landing",
        "recovered",
    ] {
        assert!(status.get(field).is_some(), "{field} in {status}");
    }
    let kinds: Vec<&str> = status["alarms"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| a["kind"].as_str().unwrap())
        .collect();
    assert_eq!(kinds, ["waiting"], "{status}");
    // For people.
    let mut cmd = std::process::Command::new(common::bin_dir().join("aigit-agent"));
    cmd.arg("status").current_dir(&scene.repo);
    scene.env(&mut cmd);
    let text = cmd.output().unwrap();
    let text = String::from_utf8_lossy(&text.stdout);
    assert!(text.contains("1 条话没送"), "{text}");
}
