//! `agent tell --main` and `--checking`: words that hold only for the main
//! they were worked out from, and words their teller is checking again
//! (docs/plus/agent/premise.md).

mod common;

use common::{Scene, wait_for};
use serde_json::Value;
use std::fs;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::Duration;

/// What `compose` appends to words said after waiting in vain, for main
/// and for a check that never finished.
const STALE_MAIN: &str = "主干又有了新的提交";
const STALE_CHECKING: &str = "在重新核对这句话";
const TODO: &str = "aigit-test：这次落地让 unit 的测试失败了，请修。";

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

fn main_now(scene: &Scene) -> String {
    scene.git(&scene.repo, &["rev-parse", "refs/aigit/main"])
}

/// Directory `b` lands a new file: main moves on. The new main.
fn advance_main(scene: &Scene, file: &str) -> String {
    let before = main_now(scene);
    scene.edit("b", "sb", file, "from b\n");
    assert!(scene.stop("b", "sb", Some(0), false).is_null());
    wait_for("b landed", || main_now(scene) != before);
    main_now(scene)
}

/// A scene with `a` and `b`, words waiting a minute for confirmation
/// (tests about the end of a wait set it to a second), and a todo for `a`
/// worked out from main as it is. That main.
fn scene_with_todo(label: &str) -> (Scene, String) {
    let scene = Scene::new(label, &["a", "b"]);
    scene.config("aigit-agent.confirmWait", "60");
    let m1 = main_now(&scene);
    let told = tell(
        &scene,
        &["--key", "t", "--todo", "--text", TODO, "--main", &m1[..10]],
    );
    assert_eq!(told["main"], m1.as_str(), "the full commit: {told}");
    (scene, m1)
}

/// What waits in `a` from `tell` (not the notes on main brought in).
fn held(scene: &Scene) -> Vec<Value> {
    let all = scene.agent_status("a")["held"].clone();
    let all = all.as_array().into_iter().flatten();
    all.filter(|w| w["from"] == "tell").cloned().collect()
}

#[test]
fn a_todo_for_an_older_main_waits_until_its_teller_confirms_the_new_one() {
    let (scene, m1) = scene_with_todo("main-held");
    let m2 = advance_main(&scene, "h.txt");
    // A step in `a` learns of the new main.
    scene.edit("a", "s1", "src/lib.rs", "pub fn x() { 1; }\n");
    let h = held(&scene);
    assert_eq!(h.len(), 1, "{h:?}");
    assert_eq!(h[0]["reason"], "unconfirmed", "{h:?}");
    assert_eq!(h[0]["main"], m1.as_str());
    // Confirmed for the new main, without saying it again: handed over at
    // the end of the turn as it was, nothing added.
    let confirmed = tell(&scene, &["--key", "t", "--main", &m2]);
    assert_eq!(confirmed["confirmed"], true, "{confirmed}");
    assert_eq!(confirmed["todo"], true, "{confirmed}");
    assert_eq!(confirmed["waiting"], true, "{confirmed}");
    assert_eq!(held(&scene)[0]["reason"], "waiting");
    let answer = scene.stop("a", "s1", None, false);
    assert_eq!(answer["decision"], "block", "{answer}");
    assert_eq!(answer["reason"], format!("aigit 转交：{TODO}"));
}

#[test]
fn a_note_for_an_older_main_is_said_at_its_file_only_once_confirmed() {
    let scene = Scene::new("main-note", &["a", "b"]);
    scene.config("aigit-agent.confirmWait", "60");
    let m1 = main_now(&scene);
    let text = "aigit-test：f.txt 这样改测试会失败";
    tell(
        &scene,
        &[
            "--key", "n", "--path", "f.txt", "--text", text, "--main", &m1,
        ],
    );
    let m2 = advance_main(&scene, "h.txt");
    let said = Scene::said(&scene.edit("a", "s1", "f.txt", "fixed\n"));
    assert!(said.is_empty(), "{said}");
    // Said again with the same words for the new main: a confirmation too.
    let again = tell(
        &scene,
        &[
            "--key", "n", "--path", "f.txt", "--text", text, "--main", &m2,
        ],
    );
    assert_eq!(again["waiting"], true, "{again}");
    let said = Scene::said(&scene.read("a", "s1"));
    assert_eq!(said, format!("（aigit 转交）{text}"));
}

#[test]
fn a_todo_taken_back_while_waiting_is_never_handed_over() {
    let (scene, _) = scene_with_todo("main-cleared");
    advance_main(&scene, "h.txt");
    scene.edit("a", "s1", "src/lib.rs", "pub fn x() { 1; }\n");
    let cleared = tell(&scene, &["--key", "t", "--clear"]);
    assert_eq!(cleared["cleared"], true, "{cleared}");
    assert!(Scene::said(&scene.stop("a", "s1", None, false)).is_empty());
    assert!(held(&scene).is_empty());
}

#[test]
fn never_confirmed_it_is_handed_over_after_the_wait_marked_as_maybe_stale() {
    let (scene, _) = scene_with_todo("main-never");
    scene.config("aigit-agent.confirmWait", "1");
    advance_main(&scene, "h.txt");
    scene.edit("a", "s1", "src/lib.rs", "pub fn x() { 1; }\n");
    let answer = scene.stop("a", "s1", None, false);
    assert_eq!(answer["decision"], "block", "{answer}");
    let reason = answer["reason"].as_str().unwrap();
    assert!(
        reason.starts_with(&format!("aigit 转交：{TODO}")),
        "{reason}"
    );
    assert!(reason.contains(STALE_MAIN), "{reason}");
}

#[test]
fn the_end_of_a_turn_waits_for_the_confirmation() {
    let (scene, _) = scene_with_todo("main-turn-confirmed");
    let m2 = advance_main(&scene, "h.txt");
    scene.edit("a", "s1", "src/lib.rs", "pub fn x() { 1; }\n");
    let answer = std::thread::scope(|s| {
        let stop = s.spawn(|| scene.stop("a", "s1", None, false));
        std::thread::sleep(Duration::from_millis(500));
        tell(&scene, &["--key", "t", "--main", &m2]);
        stop.join().unwrap()
    });
    assert_eq!(answer["decision"], "block", "{answer}");
    assert_eq!(answer["reason"], format!("aigit 转交：{TODO}"));
}

#[test]
fn main_moved_by_the_turns_own_landing_is_noticed_at_its_end() {
    let (scene, _) = scene_with_todo("main-own-landing");
    scene.config("aigit-agent.confirmWait", "1");
    let m1 = main_now(&scene);
    scene.edit("a", "s1", "src/lib.rs", "pub fn x() { 1; }\n");
    // The turn ends and lands: main moves while the turn end waits.
    let answer = scene.stop("a", "s1", Some(0), false);
    assert_ne!(main_now(&scene), m1, "a landed");
    assert_eq!(answer["decision"], "block", "{answer}");
    let reason = answer["reason"].as_str().unwrap();
    assert!(
        reason.starts_with(&format!("aigit 转交：{TODO}")),
        "{reason}"
    );
    assert!(reason.contains(STALE_MAIN), "{reason}");
}

#[test]
fn a_todo_being_checked_again_waits_past_the_confirmation_wait() {
    let (scene, _) = scene_with_todo("main-checking");
    scene.config("aigit-agent.confirmWait", "1");
    scene.config("aigit-agent.checkWait", "60");
    let m2 = advance_main(&scene, "h.txt");
    scene.edit("a", "s1", "src/lib.rs", "pub fn x() { 1; }\n");
    let checking = tell(&scene, &["--key", "t", "--checking"]);
    assert_eq!(checking["checking"], true, "{checking}");
    assert_eq!(checking["waiting"], true, "{checking}");
    std::thread::sleep(Duration::from_millis(2100));
    let h = held(&scene);
    assert_eq!(h[0]["reason"], "unconfirmed", "{h:?}");
    assert!(h[0]["checking"].is_u64(), "{h:?}");
    // The end of the turn does not hand over what is still being checked.
    assert!(Scene::said(&scene.stop("a", "s1", None, false)).is_empty());
    assert_eq!(held(&scene).len(), 1);
    // Confirmed: handed over at the next end of a turn, nothing added.
    tell(&scene, &["--key", "t", "--main", &m2]);
    let answer = scene.stop("a", "s1", None, false);
    assert_eq!(answer["reason"], format!("aigit 转交：{TODO}"));
}

#[test]
fn a_checking_todo_does_not_starve_a_second_unconfirmed_todo_at_turn_end() {
    let (scene, m1) = scene_with_todo("main-two-todos");
    scene.config("aigit-agent.confirmWait", "1");
    scene.config("aigit-agent.checkWait", "60");
    let second = "aigit-test：另一条未确认待办，请修。";
    tell(
        &scene,
        &["--key", "t2", "--todo", "--text", second, "--main", &m1],
    );
    advance_main(&scene, "h.txt");
    scene.edit("a", "s1", "src/lib.rs", "pub fn x() { 1; }\n");
    // First todo stays in `--checking`, while the second only waits for confirmWait.
    tell(&scene, &["--key", "t", "--checking"]);

    let answer = scene.stop("a", "s1", None, false);
    assert_eq!(
        answer["decision"], "block",
        "second unconfirmed todo must be handed over once confirmWait elapses: {answer}"
    );
    let reason = answer["reason"].as_str().unwrap();
    assert!(reason.contains(second), "{reason}");
    assert!(reason.contains(STALE_MAIN), "{reason}");
    assert!(!reason.contains(TODO), "checking todo stays held: {reason}");
    let remaining = held(&scene);
    assert_eq!(remaining.len(), 1, "{remaining:?}");
    assert_eq!(remaining[0]["key"], "t");
}

#[test]
fn a_check_that_never_finishes_ends_at_its_limit() {
    let (scene, _) = scene_with_todo("main-checking-limit");
    scene.config("aigit-agent.confirmWait", "1");
    // Main has not moved: the check alone holds the todo.
    tell(&scene, &["--key", "t", "--checking"]);
    assert_eq!(held(&scene)[0]["reason"], "unconfirmed");
    // The limit is read when asked: a second from the start of the check.
    scene.config("aigit-agent.checkWait", "1");
    std::thread::sleep(Duration::from_millis(2100));
    assert_eq!(held(&scene)[0]["reason"], "waiting");
    let answer = scene.stop("a", "s1", None, false);
    let reason = answer["reason"].as_str().unwrap();
    assert!(
        reason.starts_with(&format!("aigit 转交：{TODO}")),
        "{reason}"
    );
    assert!(reason.contains(STALE_CHECKING), "{reason}");
}

#[test]
fn a_main_event_makes_the_next_step_know_the_new_main() {
    let (scene, _) = scene_with_todo("main-event");
    scene.agent(&scene.repo, &["install", "--json"]);
    let m2 = advance_main(&scene, "h.txt");
    wait_for("the event read", || {
        scene.state("a")["inbox"]["stirred"].is_u64()
    });
    // A step that changes nothing asks aigit because of the event.
    scene.read("a", "s1");
    assert_eq!(scene.state("a")["repo"]["main"], m2.as_str());
    assert_eq!(held(&scene)[0]["reason"], "unconfirmed");
}

#[test]
fn words_without_a_main_are_not_held_when_main_moves() {
    let scene = Scene::new("main-plain", &["a", "b"]);
    scene.config("aigit-agent.confirmWait", "60");
    let text = "不带前提的话";
    tell(&scene, &["--key", "p", "--path", "f.txt", "--text", text]);
    tell(&scene, &["--key", "q", "--todo", "--text", "不带前提的事"]);
    advance_main(&scene, "h.txt");
    let said = Scene::said(&scene.edit("a", "s1", "f.txt", "fixed\n"));
    assert_eq!(said, format!("（aigit 转交）{text}"));
    let answer = scene.stop("a", "s1", None, false);
    assert_eq!(answer["reason"], "aigit 转交：不带前提的事");
}

#[test]
fn tell_refuses_what_is_not_on_main_and_forms_that_do_not_fit() {
    let scene = Scene::new("main-bad", &["a"]);
    let dir = scene.dir("a");
    scene.edit("a", "s1", "src/lib.rs", "pub fn x() { 1; }\n");
    let version = scene.version("a");
    let m1 = main_now(&scene);
    let say = ["--key", "k", "--todo", "--text", "x", "--main"];
    let refused = |args: &[&str], error: &str| {
        let (code, out) = tell_raw(&scene, &dir, args);
        assert_eq!(
            (code, out["error"].as_str()),
            (1, Some(error)),
            "{args:?}: {out}"
        );
    };
    refused(&[&say[..], &["zzz"]].concat(), "usage");
    // A commit that is not on main: a version of a's change.
    refused(&[&say[..], &[version.as_str()]].concat(), "unknown_main");
    refused(&["--key", "k", "--clear", "--main", &m1], "usage");
    refused(&["--key", "k", "--checking", "--text", "x"], "usage");
    refused(&["--key", "k", "--checking", "--main", &m1], "usage");
    refused(&["--key", "k", "--todo", "--main", &m1], "usage");
    refused(&["--key", "k"], "usage");
    assert!(held(&scene).is_empty(), "nothing saved");
    // Nothing under the key: nothing confirmed, nothing checked.
    let out = tell(&scene, &["--key", "k", "--main", &m1]);
    assert_eq!(out["confirmed"], false, "{out}");
    let out = tell(&scene, &["--key", "k", "--checking"]);
    assert_eq!(out["checking"], false, "{out}");
}

#[test]
fn a_state_file_written_before_main_words_is_read_as_it_was() {
    let (scene, _) = scene_with_todo("main-old-state");
    let path = scene.state_file("a");
    let mut state: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    for w in state["inbox"]["words"].as_array_mut().unwrap() {
        let w = w.as_object_mut().unwrap();
        assert!(w.remove("premise").is_some(), "premise is written");
    }
    let repo = state["repo"].as_object_mut().unwrap();
    assert!(repo.remove("main").is_some(), "repo.main is written");
    fs::write(&path, serde_json::to_vec(&state).unwrap()).unwrap();
    let h = held(&scene);
    assert_eq!(h.len(), 1, "{h:?}");
    assert_eq!(h[0]["main"], Value::Null);
    assert_eq!(h[0]["reason"], "waiting");
    let answer = scene.stop("a", "s1", None, false);
    assert_eq!(answer["reason"], format!("aigit 转交：{TODO}"));
}
