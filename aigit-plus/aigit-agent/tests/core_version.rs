//! `agent tell --version`: words that hold only for the version they were
//! worked out from (docs/plus/agent/premise.md).

mod common;

use common::Scene;
use serde_json::Value;
use std::fs;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::Duration;

/// What `compose` appends to words said after waiting for a confirmation in vain.
const MAYBE_STALE: &str = "可能已经过时";

fn tell_raw(scene: &Scene, dir: &Path, args: &[&str]) -> (i32, Value) {
    let mut cmd = Command::new(common::bin_dir().join("aigit"));
    cmd.arg("-C")
        .arg(dir)
        .args(["agent", "tell"])
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    scene.env(&mut cmd);
    let out = cmd.output().expect("run aigit agent tell");
    let value = serde_json::from_slice(&out.stdout).unwrap_or_else(|_| {
        panic!(
            "agent tell {args:?}: {}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        )
    });
    (out.status.code().unwrap_or(-1), value)
}

fn tell(scene: &Scene, args: &[&str]) -> Value {
    let (code, out) = tell_raw(scene, &scene.dir("a"), args);
    assert_eq!(code, 0, "{out}");
    out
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

fn held(scene: &Scene) -> Vec<Value> {
    scene.agent_status("a")["held"]
        .as_array()
        .cloned()
        .unwrap_or_default()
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
    let h = held(&scene);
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
    assert!(held(&scene).is_empty());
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
    assert!(held(&scene).is_empty());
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
    scene.config("aigit-agent.confirmWait", "1");
    note(&scene, &v1);
    assert!(Scene::said(&scene.edit("a", "s1", "f.txt", "fixed\n")).is_empty());
    std::thread::sleep(Duration::from_millis(2100));
    let h = held(&scene);
    assert_eq!(h[0]["reason"], "waiting", "the wait is over: {h:?}");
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
    // Whether the confirmation comes before the end of the turn starts to
    // wait or while it waits, the todo is handed over as confirmed: not
    // marked as maybe stale (the wait, a minute here, is not over).
    let answer = std::thread::scope(|s| {
        let stop = s.spawn(|| scene.stop("a", "s1", None, false));
        std::thread::sleep(Duration::from_millis(500));
        tell(
            &scene,
            &[
                "--key",
                "t",
                "--todo",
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
    let answer = std::thread::scope(|s| {
        let stop = s.spawn(|| scene.stop("a", "s1", None, false));
        std::thread::sleep(Duration::from_millis(500));
        tell(&scene, &["--key", "t", "--clear"]);
        stop.join().unwrap()
    });
    assert!(Scene::said(&answer).is_empty(), "{answer}");
}

#[test]
fn tell_refuses_what_is_not_a_version() {
    let (scene, v1) = scene_with_version("version-bad");
    let dir = scene.dir("a");
    let base = ["--key", "k", "--path", "f.txt", "--text", "x", "--version"];
    let (code, out) = tell_raw(&scene, &dir, &[&base[..], &["zzz"]].concat());
    assert_eq!((code, out["error"].as_str()), (1, Some("usage")), "{out}");
    // A commit that is not a version aigit recorded (main's first commit).
    let init = scene.git(&scene.repo, &["rev-parse", "HEAD"]);
    let (code, out) = tell_raw(&scene, &dir, &[&base[..], &[init.as_str()]].concat());
    assert_eq!(code, 1, "{out}");
    assert_eq!(out["error"], "unknown_version", "{out}");
    let (code, out) = tell_raw(&scene, &dir, &["--key", "k", "--clear", "--version", &v1]);
    assert_eq!((code, out["error"].as_str()), (1, Some("usage")), "{out}");
    assert!(held(&scene).is_empty(), "nothing saved");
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
            "--text",
            "旧状态文件里的话",
        ],
    );
    // The same format, without the fields words have had since.
    let path = scene.state_file("a");
    let mut state: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    for w in state["words"].as_array_mut().unwrap() {
        let w = w.as_object_mut().unwrap();
        for field in ["version", "version_tree", "stale_since", "due_tree"] {
            assert!(w.remove(field).is_some(), "{field} is written");
        }
    }
    let dir = state.as_object_mut().unwrap();
    assert!(
        dir.remove("version_tree").is_some(),
        "version_tree is written"
    );
    fs::write(&path, serde_json::to_vec(&state).unwrap()).unwrap();
    let h = held(&scene);
    assert_eq!(h.len(), 1, "{h:?}");
    assert_eq!(h[0]["version"], Value::Null);
    assert_eq!(h[0]["reason"], "waiting");
    let said = Scene::said(&scene.edit("a", "s1", "f.txt", "changed\n"));
    assert_eq!(said, "（aigit 转交）旧状态文件里的话");
}
