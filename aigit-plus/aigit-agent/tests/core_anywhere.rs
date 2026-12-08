//! Commands about the whole repository run anywhere in it, also in its git
//! directory (where aigit runs `on-event`); output into a pipe whose reader
//! went away ends quietly, as git does.

mod common;

use common::Scene;
use serde_json::json;
use std::io::Write;
use std::process::{Command, Stdio};

#[test]
fn status_and_wake_token_run_in_the_git_directory() {
    let scene = Scene::new("in-git-dir", &["a"]);
    scene.edit("a", "sa", "f.txt", "a\n");
    let gitdir = scene.repo.join(".git");
    let status = scene.agent(&gitdir, &["status", "--json"]);
    assert_eq!(status["ok"], true, "{status}");
    let dir = scene.dir("a").canonicalize().unwrap();
    let dirs: Vec<&str> = status["dirs"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|d| d["dir"].as_str())
        .collect();
    assert!(dirs.iter().any(|d| *d == dir.to_str().unwrap()), "{status}");
    let token = scene.agent(&gitdir, &["wake-token", "--json"]);
    assert_eq!(token["ok"], true, "{token}");
    // Telling is about one work directory: not the git directory.
    let told = scene.agent(&gitdir, &["tell", "--key", "k", "--todo", "--text", "x"]);
    assert_eq!(told["error"], "not_aigit", "{told}");
}

#[test]
fn on_event_in_the_git_directory_marks_the_directories() {
    let scene = Scene::new("on-event-git-dir", &["a"]);
    scene.edit("a", "sa", "f.txt", "a\n");
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_aigit-agent"));
    cmd.arg("on-event")
        .current_dir(scene.repo.join(".git"))
        .env_remove("AIGIT_DIR")
        .stdin(Stdio::piped());
    scene.env(&mut cmd);
    let mut child = cmd.spawn().unwrap();
    let event = json!({"seq": 1, "kind": "main_advanced", "change": null});
    let mut stdin = child.stdin.take().unwrap();
    writeln!(stdin, "{event}").unwrap();
    drop(stdin);
    assert!(child.wait().unwrap().success());
    assert!(scene.state("a")["inbox"]["stirred"].is_u64());
}

/// Run the program with its standard output a pipe nobody reads any more.
fn into_closed_pipe(scene: &Scene, args: &[&str]) -> std::process::Output {
    let (reader, writer) = std::io::pipe().unwrap();
    drop(reader);
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_aigit-agent"));
    cmd.args(args)
        .current_dir(scene.dir("a"))
        .stdin(Stdio::null())
        .stdout(writer)
        .stderr(Stdio::piped());
    scene.env(&mut cmd);
    cmd.output().unwrap()
}

#[test]
fn output_into_a_closed_pipe_ends_quietly() {
    let scene = Scene::new("closed-pipe", &["a"]);
    scene.edit("a", "sa", "f.txt", "a\n");
    for args in [
        &["status"][..],
        &["status", "--json"],
        &["hosts"],
        &["status", "--help"],
    ] {
        let out = into_closed_pipe(&scene, args);
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(!err.contains("panicked"), "{args:?}: {err}");
        assert!(err.is_empty(), "{args:?}: {err}");
        assert_eq!(out.status.code(), Some(141), "{args:?}");
    }
}
