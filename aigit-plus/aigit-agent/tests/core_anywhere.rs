//! Output into a pipe whose reader went away ends quietly, as git does.
//! (Git-directory discovery tests now live in `tests/repo_discover.rs`.)

use crate::common;

use common::Scene;
use std::process::{Command, Stdio};

/// Run the program with its standard output a pipe nobody reads any more.
fn into_closed_pipe(scene: &Scene, args: &[&str]) -> std::process::Output {
    let (reader, writer) = std::io::pipe().unwrap();
    drop(reader);
    let mut cmd = Command::new(aigit_test_kit::cargo_bin!("aigit-agent"));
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
