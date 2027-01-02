//! `--help` after any command prints its usage and does nothing else.

use crate::common;

use common::{Scene, bin_dir};
use serde_json::Value;
use std::path::Path;
use std::process::{Command, Stdio};

fn run_aigit(scene: &Scene, cwd: &Path, args: &[&str]) -> std::process::Output {
    let mut cmd = Command::new(bin_dir().join("aigit"));
    cmd.args(args)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    scene.env(&mut cmd);
    cmd.output().expect("run aigit")
}

#[test]
fn help_prints_usage_and_runs_nothing() {
    let scene = Scene::new("help", &["a"]);
    let dir = scene.dir("a");
    let commands = [
        "install",
        "uninstall",
        "status",
        "note",
        "context",
        "wake-token",
        "turns",
        "quota",
        "stop-reason",
        "on-event",
        "hook",
        "hosts",
    ];
    for command in commands {
        for flag in ["--help", "-h"] {
            let mut cmd = Command::new(aigit_test_kit::cargo_bin!("aigit-agent"));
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
    // Top-level help prints Chinese summary, each subcommand on its own line, and --version.
    for args in [&["--help"][..], &["-h"][..], &["help"][..]] {
        let mut cmd = Command::new(aigit_test_kit::cargo_bin!("aigit-agent"));
        cmd.args(args).current_dir(&dir).stdin(Stdio::null());
        scene.env(&mut cmd);
        let out = cmd.output().unwrap();
        let text = String::from_utf8_lossy(&out.stdout);
        assert!(out.status.success(), "{args:?}: {out:?}");
        assert!(
            text.contains("用法：") && text.contains("子命令：") && text.contains("--version"),
            "{args:?}: {text}"
        );
        assert!(!text.contains("usage:"), "{args:?}: {text}");
        for sub in commands {
            assert!(
                text.lines().any(|l| l.trim_start().starts_with(sub)),
                "{args:?} missing line for {sub}: {text}"
            );
        }
    }
    let mut help_sub = Command::new(aigit_test_kit::cargo_bin!("aigit-agent"));
    help_sub
        .args(["help", "status"])
        .current_dir(&dir)
        .stdin(Stdio::null());
    scene.env(&mut help_sub);
    let out = help_sub.output().unwrap();
    assert!(out.status.success(), "{out:?}");
    assert!(
        String::from_utf8_lossy(&out.stdout).contains("aigit agent status"),
        "{out:?}"
    );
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
        &[
            "tell", "--key", "k", "--todo", "--to", "s1", "--text", "--help", "--json",
        ],
    );
    assert_eq!(out["ok"], true, "{out}");
}

#[test]
fn leading_json_and_human_error_contract() {
    let scene = Scene::new("cli-contract", &["a"]);
    let a = scene.dir("a");

    for args in [
        &["--json", "agent", "install"][..],
        &["--json", "agent", "status"],
        &["agent", "status", "--summary", "--json"],
        &["agent", "status", "--live", "--json"],
        &["--json", "agent", "wake-token"],
        &[
            "--json", "agent", "tell", "--key", "k1", "--todo", "--to", "s1", "--text", "fix",
        ],
        &["--json", "agent", "uninstall"],
    ] {
        let out = run_aigit(&scene, &a, args);
        assert!(out.status.success(), "{args:?}: {out:?}");
        let parsed: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(parsed["ok"], true, "{args:?}: {parsed}");
    }

    for args in [&["agent", "install"][..], &["agent", "uninstall"]] {
        let out = run_aigit(&scene, &a, args);
        assert!(out.status.success(), "{args:?}: {out:?}");
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(!stdout.trim_start().starts_with('{'), "{stdout}");
        assert!(stdout.contains("aigit-agent"), "{stdout}");
    }

    for args in [
        &["agent", "status"][..],
        &["agent", "wake-token"],
        &["agent", "status", "--unknown-flag"],
    ] {
        let cwd = if args.contains(&"--unknown-flag") {
            &a
        } else {
            &scene.home
        };
        let out = run_aigit(&scene, cwd, args);
        assert!(!out.status.success(), "{args:?} unexpectedly succeeded");
        assert!(out.stdout.is_empty());
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(!stderr.trim().is_empty() && !stderr.trim_start().starts_with('{'));
    }

    for args in [
        &["--json", "agent", "status", "--bogus"][..],
        &["agent", "status", "--path", "f.txt", "--summary", "--json"],
        &["agent", "status", "--live", "--summary", "--json"],
        &["agent", "status", "--path", "f.txt", "--live", "--json"],
    ] {
        let bad = run_aigit(&scene, &a, args);
        assert!(!bad.status.success(), "{args:?}");
        let val: Value = serde_json::from_slice(&bad.stdout).unwrap();
        assert_eq!(val["ok"], false, "{args:?}");
        assert_eq!(val["error"], "usage", "{args:?}");
    }
}

#[test]
fn help_matches_install_config() {
    fn agent_bin() -> &'static str {
        aigit_test_kit::cargo_bin!("aigit-agent")
    }
    let repo = aigit_test_kit::TestRepo::new("aigit-agent-it", "help-reg", agent_bin());
    repo.link_bin(agent_bin(), "aigit-agent");
    repo.write(&repo.repo, "README.md", "# demo\n");
    repo.git(&repo.repo, &["add", "-A"]);
    repo.git(&repo.repo, &["commit", "-q", "-m", "init"]);
    repo.init_aigit();
    let added = aigit_test_kit::assert_help_matches_install_config(
        &repo,
        agent_bin(),
        Some(aigit_agent::core::NAME),
        &["aigit."],
    );
    aigit_test_kit::assert_doc_matches_install_config(
        "docs/plus/agent/hooks.md",
        &["aigit agent install"],
        &added,
        &["aigit."],
    );
}
