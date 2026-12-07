//! The state kept between hook calls: written by many processes at once,
//! and read back after a power cut lost its last writes.

mod common;

use common::Scene;
use std::fs;
use std::thread;

#[test]
fn many_processes_write_one_directory_state_at_once() {
    let scene = Scene::new("concurrent", &["a"]);
    let dir = scene.dir("a");
    thread::scope(|s| {
        for i in 0..12 {
            let (scene, dir) = (&scene, &dir);
            s.spawn(move || {
                let key = format!("k{i}");
                let text = format!("message {i}");
                let out = scene.agent(
                    &scene.repo,
                    &[
                        "tell",
                        "--dir",
                        dir.to_str().unwrap(),
                        "--key",
                        &key,
                        "--text",
                        &text,
                    ],
                );
                assert_eq!(out["ok"], true, "{out}");
            });
        }
        // Hooks in the same directory at the same time.
        for _ in 0..4 {
            let scene = &scene;
            s.spawn(move || {
                scene.read("a", "s1");
            });
        }
    });
    let state = scene.state("a");
    assert_eq!(state["notes"].as_object().unwrap().len(), 12, "{state}");
    assert!(
        !scene
            .data()
            .join("agent/dirs")
            .read_dir()
            .unwrap()
            .flatten()
            .any(|e| e.file_name().to_string_lossy().ends_with(".new")),
        "no half-written files left"
    );
}

#[test]
fn two_directories_and_two_sessions_at_once() {
    let scene = Scene::new("two-sessions", &["a", "b"]);
    thread::scope(|s| {
        for (dir, session, file) in [("a", "sa", "a.txt"), ("b", "sb", "b.txt")] {
            let scene = &scene;
            s.spawn(move || {
                scene.session_start(dir, session);
                scene.edit(dir, session, file, &format!("{dir}\n"));
                scene.read(dir, session);
                let answer = scene.stop(dir, session, Some(0), false);
                assert!(answer.is_null(), "{dir}: {answer}");
            });
        }
    });
    scene.settle();
    assert_eq!(scene.on_main("a.txt").unwrap(), "a\n");
    assert_eq!(scene.on_main("b.txt").unwrap(), "b\n");
    assert_eq!(scene.agent_status("a")["session"], "sa");
    assert_eq!(scene.agent_status("b")["session"], "sb");
}

#[test]
fn a_cut_short_state_file_is_recognized_and_started_again() {
    let scene = Scene::new("torn", &["a"]);
    scene.edit("a", "s1", "src/lib.rs", "pub fn x() { 1; }\n");
    fs::write(scene.state_file("a"), "{\"format\":1,\"dir\":").unwrap();
    // Works on, and says it started again.
    scene.edit("a", "s1", "src/lib.rs", "pub fn x() { 2; }\n");
    assert_eq!(scene.state("a")["recovered"], true);
    assert_eq!(scene.agent_status("a")["recovered"], true);
    let answer = scene.stop("a", "s1", Some(0), false);
    assert!(answer.is_null(), "{answer}");
    assert_eq!(scene.on_main("src/lib.rs").unwrap(), "pub fn x() { 2; }\n");
}

#[test]
fn a_state_file_missing_its_last_writes_never_lands_an_old_version() {
    let scene = Scene::new("stale", &["a"]);
    scene.edit("a", "s1", "src/lib.rs", "pub fn x() { 1; }\n");
    let old = fs::read(scene.state_file("a")).unwrap();
    scene.edit("a", "s1", "src/more.rs", "pub fn more() {}\n");
    // The power cut took the last write.
    fs::write(scene.state_file("a"), old).unwrap();
    // Moving to a new place would land "the version before": the file does
    // not know it, so nothing is landed rather than an older one.
    scene.edit("a", "s1", "docs/x.md", "# x\n");
    assert!(scene.queue().is_empty(), "{:?}", scene.queue());
    // The next landing moment lands the current version as usual.
    let answer = scene.stop("a", "s1", Some(0), false);
    assert!(answer.is_null(), "{answer}");
    assert_eq!(scene.on_main("src/more.rs").unwrap(), "pub fn more() {}\n");
}

#[test]
fn outside_a_repository_with_aigit_nothing_happens() {
    let scene = Scene::new("outside", &[]);
    let plain = scene.root.join("plain");
    fs::create_dir_all(&plain).unwrap();
    scene.git(&plain, &["init", "-q"]);
    let payload = common::post_tool(
        &plain,
        "s1",
        "Bash",
        serde_json::json!({"command": "cargo test"}),
    );
    let out = scene.hook_raw(&payload);
    assert!(out.status.success());
    assert!(out.stdout.is_empty() && out.stderr.is_empty(), "{out:?}");
    assert!(!plain.join(".git/aigit").exists());
}
