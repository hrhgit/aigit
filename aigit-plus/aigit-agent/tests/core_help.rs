//! `--help` after any command prints its usage and does nothing else.

mod common;

use common::Scene;
use std::process::{Command, Stdio};

#[test]
fn help_prints_usage_and_runs_nothing() {
    let scene = Scene::new("help", &["a"]);
    let dir = scene.dir("a");
    let commands = [
        "install",
        "uninstall",
        "status",
        "tell",
        "wake-token",
        "on-event",
        "hook",
        "hosts",
    ];
    for command in commands {
        for flag in ["--help", "-h"] {
            let mut cmd = Command::new(env!("CARGO_BIN_EXE_aigit-agent"));
            cmd.args([command, flag])
                .current_dir(&dir)
                .stdin(Stdio::null());
            scene.env(&mut cmd);
            let out = cmd.output().unwrap();
            let text = String::from_utf8_lossy(&out.stdout);
            assert!(out.status.success(), "{command} {flag}: {out:?}");
            assert!(text.contains(command), "{command} {flag}: {text}");
        }
    }
    // Through aigit, as people run it.
    let mut cmd = Command::new(common::bin_dir().join("aigit"));
    cmd.args(["agent", "install", "--help"]).current_dir(&dir);
    scene.env(&mut cmd);
    let out = cmd.output().unwrap();
    assert!(out.status.success(), "{out:?}");
    assert!(
        String::from_utf8_lossy(&out.stdout).contains("用法"),
        "{out:?}"
    );
    // Nothing was installed, written or made.
    let mut git = Command::new("git");
    git.arg("-C").arg(&scene.repo);
    git.args(["config", "--get-all", "aigit.onEvent"]);
    scene.env(&mut git);
    let on_event = git.output().unwrap();
    assert!(on_event.stdout.is_empty(), "{on_event:?}");
    assert!(!scene.data().join("agent").exists(), "no state, no token");
    // `--help` as the value of an option is a value.
    let out = scene.agent(
        &dir,
        &["tell", "--key", "k", "--todo", "--text", "--help", "--json"],
    );
    assert_eq!(out["ok"], true, "{out}");
}
