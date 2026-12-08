//! A command left running in the background keeps main out of its work
//! directory (docs/plus/agent/README.md, "主干会并进正在干活的目录"): until
//! the main agent's turn ends with nothing left running, or the session
//! ends, or `aigit-agent.backgroundHold` runs out.

mod common;

use common::{Scene, post_tool, wait_for};
use serde_json::json;
use std::fs::OpenOptions;
use std::time::{Duration, Instant};

/// The agent of `dir` started `command` in the background.
fn background(scene: &Scene, dir: &str, session: &str, command: &str) {
    let input = json!({"command": command, "run_in_background": true});
    let mut payload = post_tool(&scene.dir(dir), session, "Bash", input);
    payload["tool_response"] = json!({"backgroundTaskId": "bg1"});
    scene.hook(&payload);
}

/// Whether someone holds the wait lock in `dir`'s git directory.
fn held(scene: &Scene, dir: &str) -> bool {
    let gitdir = scene.git(&scene.dir(dir), &["rev-parse", "--absolute-git-dir"]);
    let path = std::path::Path::new(gitdir.trim()).join("aigit-wait.lock");
    let Ok(file) = OpenOptions::new().write(true).open(path) else {
        return false;
    };
    file.try_lock().is_err()
}

/// b lands a new `g.txt`; whether it then came into a. Looked at once
/// main has come into c (nobody works there) and the pass over the
/// directories is over.
fn b_lands_and_a_follows(scene: &Scene, text: &str) -> bool {
    scene.edit("b", "sb", "g.txt", text);
    assert!(scene.stop("b", "sb", Some(0), false).is_null());
    assert_eq!(scene.on_main("g.txt").unwrap(), text);
    let read = |dir: &str| std::fs::read_to_string(scene.dir(dir).join("g.txt")).unwrap();
    wait_for("main came into c", || read("c") == text);
    let spread = scene.data().join("spread.lock");
    wait_for("the pass is over", || {
        OpenOptions::new()
            .write(true)
            .open(&spread)
            .is_ok_and(|f| f.try_lock().is_ok())
    });
    read("a") == text
}

#[test]
fn main_stays_out_while_a_background_command_runs() {
    let scene = Scene::new("bg-hold", &["a", "b", "c"]);
    scene.session_start("a", "sa");
    background(&scene, "a", "sa", "cargo bench");
    assert!(scene.state("a")["background"].is_u64());
    assert!(held(&scene, "a"), "held as soon as the hook returns");
    assert!(!b_lands_and_a_follows(&scene, "b1\n"));
    // The turn ends with the command still running: still held.
    assert!(scene.stop("a", "sa", Some(1), false).is_null());
    assert!(held(&scene, "a"));
    assert!(!b_lands_and_a_follows(&scene, "b2\n"));
    // Nothing runs any more at the next end: let go; main comes in again.
    assert!(scene.stop("a", "sa", Some(0), false).is_null());
    assert!(scene.state("a")["background"].is_null());
    wait_for("let go", || !held(&scene, "a"));
    assert!(b_lands_and_a_follows(&scene, "b3\n"));
}

#[test]
fn a_turn_end_that_cannot_tell_or_the_session_end_lets_go() {
    let scene = Scene::new("bg-unsure", &["a"]);
    scene.session_start("a", "sa");
    background(&scene, "a", "sa", "sleep 100");
    assert!(held(&scene, "a"));
    assert!(scene.stop("a", "sa", None, false).is_null());
    wait_for("let go at an unsure end", || !held(&scene, "a"));
    background(&scene, "a", "sa", "sleep 100");
    assert!(held(&scene, "a"));
    // A second background command: still one holder.
    background(&scene, "a", "sa", "sleep 200");
    scene.session_end("a", "sa");
    wait_for("let go at the session's end", || !held(&scene, "a"));
}

#[test]
fn held_at_most_background_hold_seconds() {
    let scene = Scene::new("bg-limit", &["a"]);
    scene.config("aigit-agent.backgroundHold", "1");
    scene.session_start("a", "sa");
    let started = Instant::now();
    background(&scene, "a", "sa", "sleep 100");
    assert!(held(&scene, "a"));
    wait_for("let go after the limit", || !held(&scene, "a"));
    assert!(started.elapsed() < Duration::from_secs(10));
}

#[test]
fn a_foreground_command_holds_nothing() {
    let scene = Scene::new("bg-none", &["a"]);
    scene.session_start("a", "sa");
    scene.bash("a", "sa", "cargo test");
    assert!(scene.state("a")["background"].is_null());
    assert!(!held(&scene, "a"));
}
