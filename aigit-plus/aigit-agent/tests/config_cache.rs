//! Disk-backed `config-cache.json`, strict integer `turnEndWait`,
//! orphan `config.worktree` handling, lock-free wake refresh, and
//! lightweight `turn_wait` polling.

mod common;

use common::Scene;
use serde_json::{Value, json};
use std::fs;
use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

fn collect_trace_git_cmds(trace_dir: &Path) -> Vec<String> {
    let mut gits = Vec::new();
    for entry in fs::read_dir(trace_dir).unwrap().flatten() {
        for line in fs::read_to_string(entry.path()).unwrap_or_default().lines() {
            let Ok(event) = serde_json::from_str::<Value>(line) else {
                continue;
            };
            if event["event"] != "start" {
                continue;
            }
            let Some(argv) = event["argv"].as_array() else {
                continue;
            };
            let mut words = argv.iter().skip(1).filter_map(Value::as_str);
            while let Some(word) = words.next() {
                if word == "-C" || word == "-c" {
                    words.next();
                } else if !word.starts_with('-') {
                    gits.push(word.to_string());
                    break;
                }
            }
        }
    }
    gits
}

fn run_hook_traced(
    scene: &Scene,
    trace_name: &str,
    hook: &str,
    payload: &Value,
) -> (Vec<String>, String) {
    let trace = scene.root.join(trace_name);
    fs::create_dir_all(&trace).unwrap();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_aigit-agent"));
    cmd.args(["hook", "claude", hook])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    scene.env(&mut cmd);
    cmd.env("GIT_TRACE2_EVENT", &trace);
    let mut child = cmd.spawn().unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(payload.to_string().as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success(), "{out:?}");
    (
        collect_trace_git_cmds(&trace),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

/// Regression for #11 item 4: `config-cache.json` is written on cold miss, warm
/// hooks spawn 0 `git config`, and editing `.git/config`, an included file, or a
/// newly-created `~/.gitconfig` invalidates the cache immediately.
#[test]
fn config_cache_hits_warm_and_invalidates_on_config_include_and_global_edits() {
    if std::env::var_os("AIGIT_NO_LIB").is_some() {
        return;
    }
    let scene = Scene::new("cfg-cache", &["a"]);
    let cache_file = scene.data().join("agent/config-cache.json");
    assert!(
        !cache_file.exists(),
        "config-cache.json must not exist before first hook"
    );
    let pre_bash = json!({
        "session_id": "sa",
        "cwd": scene.dir("a"),
        "hook_event_name": "PreToolUse",
        "tool_name": "Bash",
        "tool_input": {"command": "cargo test"},
    });

    // 1. Cold call populates `.git/aigit/agent/config-cache.json`.
    let (cold_gits, _) = run_hook_traced(&scene, "tr-cold", "PreToolUse", &pre_bash);
    assert_eq!(
        cold_gits.iter().filter(|g| g.as_str() == "config").count(),
        1,
        "cold hook should run 1 git config: {cold_gits:?}"
    );
    assert!(cache_file.is_file(), "config-cache.json must be created");

    // 2. Warm call hits cache with 0 `git config`.
    let (warm_gits, _) = run_hook_traced(&scene, "tr-warm", "PreToolUse", &pre_bash);
    assert_eq!(
        warm_gits.iter().filter(|g| g.as_str() == "config").count(),
        0,
        "warm hook must hit config-cache.json with 0 git config: {warm_gits:?}"
    );

    // 3. Adding an `[include]` invalidates cache, and editing the included file invalidates again.
    let extra = scene.root.join("extra.cfg");
    fs::write(&extra, "[aigit-agent]\n\tcheck = ./inc-check\n").unwrap();
    scene.config("include.path", extra.to_str().unwrap());
    let (after_inc, _) = run_hook_traced(&scene, "tr-inc1", "PreToolUse", &pre_bash);
    assert_eq!(
        after_inc.iter().filter(|g| g.as_str() == "config").count(),
        1,
        "adding include.path must invalidate cache: {after_inc:?}"
    );
    let (warm_inc, _) = run_hook_traced(&scene, "tr-inc-warm", "PreToolUse", &pre_bash);
    assert_eq!(
        warm_inc.iter().filter(|g| g.as_str() == "config").count(),
        0,
        "warm hook with include must hit cache: {warm_inc:?}"
    );
    fs::write(&extra, "[aigit-agent]\n\tcheck = ./inc-check-v2\n").unwrap();
    let (after_inc_edit, _) = run_hook_traced(&scene, "tr-inc2", "PreToolUse", &pre_bash);
    assert_eq!(
        after_inc_edit
            .iter()
            .filter(|g| g.as_str() == "config")
            .count(),
        1,
        "editing included file must invalidate cache: {after_inc_edit:?}"
    );

    // 4. Creating a brand-new `~/.gitconfig` invalidates cache.
    fs::write(
        scene.home.join(".gitconfig"),
        "[aigit-agent]\n\twake = false\n",
    )
    .unwrap();
    let (after_global, _) = run_hook_traced(&scene, "tr-global", "PreToolUse", &pre_bash);
    assert_eq!(
        after_global
            .iter()
            .filter(|g| g.as_str() == "config")
            .count(),
        1,
        "creating ~/.gitconfig must invalidate cache: {after_global:?}"
    );
}

/// Regression for #11 inconsistency #2: orphan `<gitdir>/config.worktree` without
/// `extensions.worktreeConfig = true` is ignored by git and must NOT be read.
#[test]
fn orphan_worktree_config_without_extension_is_ignored() {
    let scene = Scene::new("orphan-wt-cfg", &["a"]);
    scene.session_start("a", "sa");
    let wt_gitdir = scene.repo.join(".git/worktrees/a");
    fs::write(
        wt_gitdir.join("config.worktree"),
        "[aigit-agent]\n\talarmAfter = 0\n",
    )
    .unwrap();
    let told = scene.agent(
        &scene.dir("a"),
        &["tell", "--key", "k", "--todo", "--text", "please check"],
    );
    assert_eq!(told["ok"], true, "{told}");

    let status = scene.agent(&scene.dir("a"), &["status", "--json"]);
    let alarms = status["dirs"][0]["alarms"].as_array().unwrap();
    assert!(
        !alarms.iter().any(|a| a["kind"] == "waiting"),
        "orphan config.worktree (without extensions.worktreeConfig) must not lower alarmAfter to 0: {status}"
    );
}

/// Regression for #11 inconsistency #4 / Table C #5: fractional `turnEndWait`
/// is rejected with a clear error when loading configuration.
#[test]
fn fractional_turn_end_wait_reports_config_error() {
    let scene = Scene::new("decimal-wait", &["a"]);
    scene.config("aigit-agent.turnEndWait", "0.2");
    scene.session_start("a", "sa");
    let pre_bash = json!({
        "session_id": "sa",
        "cwd": scene.dir("a"),
        "hook_event_name": "PreToolUse",
        "tool_name": "Bash",
        "tool_input": {"command": "ls"},
    });
    let (_, stderr) = run_hook_traced(&scene, "tr-dec", "PreToolUse", &pre_bash);
    assert!(
        stderr.contains("turnEndWait") && stderr.contains("0.2"),
        "fractional turnEndWait must report error on stderr: {stderr}"
    );
}
