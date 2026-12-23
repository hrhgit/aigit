//! `agent tell --version`: words that hold only for the version they were
//! worked out from (docs/plus/agent/premise.md).

use crate::common;

use common::wake::tell_cmd;
use common::{Scene, tell as tell_dir, undelivered, wait_for_ok, wait_hook_seq_after};
use serde_json::Value;
use std::fs;

/// What `compose` appends to notes said after waiting for a confirmation in vain.
const MAYBE_STALE: &str = "可能已经过时";

fn tell(scene: &Scene, args: &[&str]) -> Value {
    tell_dir(scene, "a", args)
}

/// A note on f.txt worked out from `version`.
fn note(scene: &Scene, version: &str) -> Value {
    tell(
        scene,
        &[
            "--key",
            "k",
            "--path",
            "f.txt",
            "--to",
            "s1",
            "--text",
            "aigit-crosscheck：f.txt 和别人撞上了",
            "--version",
            version,
        ],
    )
}

/// A scene whose directory `a` has recorded a version; that version.
/// Words wait a minute for confirmation (tests about the end of the wait
/// set it to a second): a slow machine does not run past it.
fn scene_with_version(label: &str) -> (Scene, String) {
    let scene = Scene::new(label, &["a"]);
    scene.config("aigit-agent.confirmWait", "60");
    scene.edit("a", "s1", "src/lib.rs", "pub fn x() { 1; }\n");
    let v1 = scene.version("a");
    (scene, v1)
}

#[test]
fn an_old_version_waits_until_its_teller_confirms_the_new_one() {
    let (scene, v1) = scene_with_version("version-held");
    let told = note(&scene, &v1[..10]);
    assert_eq!(told["version"], v1.as_str(), "the full commit: {told}");

    // The change that touches f.txt records a newer version: not said yet.
    let answer = scene.edit("a", "s1", "f.txt", "fixed\n");
    assert!(Scene::said(&answer).is_empty(), "{answer}");
    let v2 = scene.version("a");
    assert_ne!(v1, v2);
    let h = undelivered(&scene, "a");
    assert_eq!(h.len(), 1, "{h:?}");
    assert_eq!(h[0]["reason"], "unconfirmed", "{h:?}");
    assert_eq!(h[0]["version"], v1.as_str());

    // Another step records yet another version: still waiting.
    assert!(Scene::said(&scene.edit("a", "s1", "g.txt", "g2\n")).is_empty());

    // The teller says it again for the version that triggered it: said at the
    // next step, as anything due, with nothing added.
    let confirmed = note(&scene, &v2);
    assert_eq!(confirmed["waiting"], true, "{confirmed}");
    let said = Scene::said(&scene.read("a", "s1"));
    assert_eq!(said, "（aigit 转交）aigit-crosscheck：f.txt 和别人撞上了");
    assert!(undelivered(&scene, "a").is_empty());
}

#[test]
fn a_word_taken_back_while_waiting_is_never_said() {
    let (scene, v1) = scene_with_version("version-cleared");
    note(&scene, &v1);
    assert!(Scene::said(&scene.edit("a", "s1", "f.txt", "fixed\n")).is_empty());
    // The teller looked at the new version: nothing to say any more.
    let cleared = tell(&scene, &["--key", "k", "--clear"]);
    assert_eq!(cleared["cleared"], true, "{cleared}");
    assert!(Scene::said(&scene.read("a", "s1")).is_empty());
    assert!(Scene::said(&scene.edit("a", "s1", "f.txt", "again\n")).is_empty());
    assert!(Scene::said(&scene.stop("a", "s1", None, false)).is_empty());
    assert!(undelivered(&scene, "a").is_empty());
}

#[test]
fn words_for_the_newest_version_and_without_one_are_said_at_once() {
    let (scene, v1) = scene_with_version("version-current");
    // Without a version: said when the file changes, as before.
    tell(
        &scene,
        &[
            "--key",
            "plain",
            "--path",
            "g.txt",
            "--to",
            "s1",
            "--text",
            "不带版本的话",
        ],
    );
    let said = Scene::said(&scene.edit("a", "s1", "g.txt", "g2\n"));
    assert_eq!(said, "（aigit 转交）不带版本的话");

    // For the newest version: when the step that changes f.txt has its
    // version confirmed by the time its hook runs, said in that result.
    let v2 = scene.version("a");
    assert_ne!(v1, v2);
    note(&scene, &v2);
    scene.write("a", "f.txt", "changed\n");
    scene.aigit(&scene.dir("a"), &["publish"]);
    let v3 = scene.version("a");
    note(&scene, &v3);
    let said = Scene::said(&scene.edit("a", "s1", "f.txt", "changed\n"));
    assert_eq!(said, "（aigit 转交）aigit-crosscheck：f.txt 和别人撞上了");
}

#[test]
fn a_version_recorded_with_the_same_files_needs_no_confirmation() {
    let (scene, v1) = scene_with_version("version-same-tree");
    note(&scene, &v1);
    // aigit records another version with the same files (as when the
    // directory catches up with main after its own landing).
    scene.write("a", "f.txt", "changed\n");
    scene.aigit(&scene.dir("a"), &["publish"]);
    scene.write("a", "f.txt", "one\ntwo\nthree\n");
    scene.aigit(&scene.dir("a"), &["publish"]);
    let v3 = scene.version("a");
    assert_ne!(v1, v3);
    // The agent's step touches f.txt without changing it: no newer files.
    let said = Scene::said(&scene.edit("a", "s1", "f.txt", "one\ntwo\nthree\n"));
    assert_eq!(said, "（aigit 转交）aigit-crosscheck：f.txt 和别人撞上了");
}

#[test]
fn never_confirmed_it_is_said_after_the_wait_marked_as_maybe_stale() {
    let (scene, v1) = scene_with_version("version-never");
    // Hold confirmWait wide across `edit` so heavy load / Unix second boundaries
    // cannot expire the wait before `edit` returns (Rule 3), then shorten to 1s.
    scene.config("aigit-agent.confirmWait", "60");
    note(&scene, &v1);
    assert!(Scene::said(&scene.edit("a", "s1", "f.txt", "fixed\n")).is_empty());
    scene.config("aigit-agent.confirmWait", "1");
    wait_for_ok("confirmWait expires", || {
        let held = undelivered(&scene, "a");
        if held.first().is_some_and(|h| h["reason"] == "waiting") {
            Ok(())
        } else {
            Err(format!("held={held:?}"))
        }
    });
    let said = Scene::said(&scene.read("a", "s1"));
    assert!(said.starts_with("（aigit 转交）aigit-crosscheck：f.txt 和别人撞上了"));
    assert!(said.contains(MAYBE_STALE), "{said}");
}

/// A todo worked out from v1; then the agent records a newer version.
fn todo_then_newer(label: &str) -> (Scene, String) {
    let (scene, v1) = scene_with_version(label);
    tell(
        &scene,
        &[
            "--key",
            "t",
            "--todo",
            "--to",
            "s1",
            "--text",
            "aigit-crosscheck：落地前把 g.txt 也改了",
            "--version",
            &v1,
        ],
    );
    scene.edit("a", "s1", "f.txt", "more\n");
    let v2 = scene.version("a");
    (scene, v2)
}

#[test]
fn the_end_of_a_turn_waits_for_the_confirmation() {
    let (scene, v2) = todo_then_newer("version-turn-confirmed");
    let seq_before = scene.state("a")["session"]["hook_seq"].as_u64().unwrap();
    let answer = std::thread::scope(|s| {
        let stop = s.spawn(|| scene.stop("a", "s1", None, false));
        wait_hook_seq_after(&scene, "a", seq_before);
        tell(
            &scene,
            &[
                "--key",
                "t",
                "--todo",
                "--to",
                "s1",
                "--text",
                "aigit-crosscheck：落地前把 g.txt 也改了",
                "--version",
                &v2,
            ],
        );
        stop.join().unwrap()
    });
    assert_eq!(answer["decision"], "block", "{answer}");
    assert_eq!(
        answer["reason"],
        "aigit 转交：aigit-crosscheck：落地前把 g.txt 也改了"
    );
}

#[test]
fn the_end_of_a_turn_hands_over_unconfirmed_todos_after_the_wait() {
    let (scene, _) = todo_then_newer("version-turn-never");
    scene.config("aigit-agent.confirmWait", "1");
    let answer = scene.stop("a", "s1", None, false);
    assert_eq!(answer["decision"], "block", "{answer}");
    let reason = answer["reason"].as_str().unwrap();
    assert!(reason.starts_with("aigit 转交：aigit-crosscheck：落地前把 g.txt 也改了"));
    assert!(reason.contains(MAYBE_STALE), "{reason}");
}

#[test]
fn the_end_of_a_turn_says_nothing_when_the_todo_is_taken_back() {
    let (scene, _) = todo_then_newer("version-turn-cleared");
    let seq_before = scene.state("a")["session"]["hook_seq"].as_u64().unwrap();
    let answer = std::thread::scope(|s| {
        let stop = s.spawn(|| scene.stop("a", "s1", None, false));
        wait_hook_seq_after(&scene, "a", seq_before);
        tell(&scene, &["--key", "t", "--clear"]);
        stop.join().unwrap()
    });
    assert!(Scene::said(&answer).is_empty(), "{answer}");
}

#[test]
fn tell_refuses_what_is_not_a_version() {
    let (scene, v1) = scene_with_version("version-bad");
    let base = [
        "--key",
        "k",
        "--path",
        "f.txt",
        "--to",
        "s1",
        "--text",
        "x",
        "--version",
    ];
    let (code, out) = tell_cmd(&scene, "a", &[&base[..], &["zzz"]].concat());
    assert_eq!((code, out["error"].as_str()), (1, Some("usage")), "{out}");
    let init = scene.git(&scene.repo, &["rev-parse", "HEAD"]);
    let (code, out) = tell_cmd(&scene, "a", &[&base[..], &[init.as_str()]].concat());
    assert_eq!(code, 1, "{out}");
    assert_eq!(out["error"], "unknown_version", "{out}");
    let (code, out) = tell_cmd(&scene, "a", &["--key", "k", "--clear", "--version", &v1]);
    assert_eq!((code, out["error"].as_str()), (1, Some("usage")), "{out}");
    assert!(undelivered(&scene, "a").is_empty(), "nothing saved");
}

#[test]
fn a_state_file_written_before_versions_is_read_as_it_was() {
    let (scene, _) = scene_with_version("version-old-state");
    tell(
        &scene,
        &[
            "--key",
            "old",
            "--path",
            "f.txt",
            "--to",
            "s1",
            "--text",
            "旧状态文件里的话",
        ],
    );
    // The same format, without optional version-premise fields.
    let path = scene.state_file("a");
    let mut state: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    for w in state["inbox"]["notes"].as_array_mut().unwrap() {
        let w = w.as_object_mut().unwrap();
        w.remove("premise");
    }
    let repo = state["repo"].as_object_mut().unwrap();
    assert!(
        repo.remove("version_tree").is_some(),
        "version_tree is written"
    );
    fs::write(&path, serde_json::to_vec(&state).unwrap()).unwrap();
    let h = undelivered(&scene, "a");
    assert_eq!(h.len(), 1, "{h:?}");
    assert_eq!(h[0]["version"], Value::Null);
    assert_eq!(h[0]["reason"], "waiting");
    assert_eq!(scene.state("a")["recovered"], false);
    let said = Scene::said(&scene.edit("a", "s1", "f.txt", "changed\n"));
    assert_eq!(said, "（aigit 转交）旧状态文件里的话");
}

#[test]
fn lazy_confirm_wait_loads_after_due_tree_update_in_same_second() {
    let scene = Scene::new("lazy-confirm-wait", &["a"]);
    scene.config("aigit-agent.confirmWait", "60");
    scene.session_start("a", "sa");
    scene.edit("a", "sa", "f.txt", "v1\n");
    let v1 = scene.version("a");
    tell(
        &scene,
        &[
            "--key",
            "check-v1",
            "--todo",
            "--version",
            &v1,
            "--path",
            "f.txt",
            "--path",
            "g.txt",
            "--to",
            "sa",
            "--text",
            "aigit-x：v1 需要核对",
        ],
    );

    let said = Scene::said(&scene.edit("a", "sa", "g.txt", "v2\n"));
    assert!(said.is_empty(), "{said}");
    let held = undelivered(&scene, "a");
    assert_eq!(held.len(), 1, "{held:?}");
    assert_eq!(held[0]["key"], "check-v1");
    assert_eq!(held[0]["reason"], "unconfirmed");
}

#[test]
fn reverting_files_clears_stale_since_and_drops_maybe_stale() {
    let scene = Scene::new("stale-reset", &["a"]);
    scene.config("aigit-agent.confirmWait", "60");
    scene.session_start("a", "sa");
    scene.edit("a", "sa", "f.txt", "v1\n");
    let v1 = scene.version("a");
    scene.read_file("a", "sa", "g.txt");
    tell(
        &scene,
        &[
            "--key",
            "v1-note",
            "--version",
            &v1,
            "--path",
            "f.txt",
            "--to",
            "sa",
            "--text",
            "aigit-x：v1 附注",
        ],
    );

    assert!(Scene::said(&scene.edit("a", "sa", "f.txt", "v2\n")).is_empty());
    assert_eq!(undelivered(&scene, "a")[0]["reason"], "unconfirmed");

    let said = Scene::said(&scene.edit("a", "sa", "f.txt", "v1\n"));
    assert!(said.contains("v1 附注"), "{said}");
    assert!(!said.contains(MAYBE_STALE), "{said}");
}
