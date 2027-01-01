//! Disk-backed `config-cache.json`, strict integer `turnEndWait`,
//! orphan `config.worktree` handling, lock-free wake refresh, and
//! lightweight `turn_wait` polling.

use crate::common;

use common::{Scene, hook_git_trace, post_tool};
use serde_json::json;
use std::fs;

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

    // 1. Cold call populates BOTH config & host registry in `.git/aigit/agent/config-cache.json`
    // in a single `git config` spawn (0 extra `host-registry` call).
    let (cold_gits, _) = hook_git_trace(&scene, "tr-cold", "PreToolUse", &pre_bash);
    assert_eq!(
        cold_gits
            .iter()
            .map(String::as_str)
            .filter(|g| matches!(*g, "config" | "host-registry"))
            .collect::<Vec<_>>(),
        vec!["config"],
        "cold hook must warm both config and hosts in 1 single git config: {cold_gits:?}"
    );
    assert!(cache_file.is_file(), "config-cache.json must be created");

    // 2. Warm call hits cache with 0 `git config` (including host-registry).
    let (warm_gits, _) = hook_git_trace(&scene, "tr-warm", "PreToolUse", &pre_bash);
    assert_eq!(
        warm_gits
            .iter()
            .filter(|g| matches!(g.as_str(), "config" | "host-registry"))
            .count(),
        0,
        "warm hook must hit config-cache.json with 0 git config total: {warm_gits:?}"
    );

    // 3. Adding an `[include]` invalidates cache, and editing the included file invalidates again.
    let extra = scene.root.join("extra.cfg");
    fs::write(&extra, "[aigit-agent]\n\tcheck = ./inc-check\n").unwrap();
    scene.config("include.path", extra.to_str().unwrap());
    let (after_inc, _) = hook_git_trace(&scene, "tr-inc1", "PreToolUse", &pre_bash);
    assert_eq!(
        after_inc.iter().filter(|g| g.as_str() == "config").count(),
        1,
        "adding include.path must invalidate cache: {after_inc:?}"
    );
    let (warm_inc, _) = hook_git_trace(&scene, "tr-inc-warm", "PreToolUse", &pre_bash);
    assert_eq!(
        warm_inc
            .iter()
            .filter(|g| matches!(g.as_str(), "config" | "host-registry"))
            .count(),
        0,
        "warm hook with include must hit cache with 0 git config total: {warm_inc:?}"
    );
    fs::write(&extra, "[aigit-agent]\n\tcheck = ./inc-check-v2\n").unwrap();
    let (after_inc_edit, _) = hook_git_trace(&scene, "tr-inc2", "PreToolUse", &pre_bash);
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
    let (after_global, _) = hook_git_trace(&scene, "tr-global", "PreToolUse", &pre_bash);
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
        &[
            "tell",
            "--key",
            "k",
            "--todo",
            "--to",
            "s1",
            "--text",
            "please check",
        ],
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
    let (_, stderr) = hook_git_trace(&scene, "tr-dec", "PreToolUse", &pre_bash);
    assert!(
        stderr.contains("turnEndWait") && stderr.contains("0.2"),
        "fractional turnEndWait must report error on stderr: {stderr}"
    );
}

#[test]
fn hot_path_spawns_zero_git_config_when_unconfigured() {
    if std::env::var_os("AIGIT_NO_LIB").is_some() {
        return;
    }
    let scene = Scene::new("zero-config-hot", &["a"]);
    scene.session_start("a", "s1");

    let ls = post_tool(&scene.dir("a"), "s1", "Bash", json!({"command": "ls"}));
    let (gits_ls_cold, _) = hook_git_trace(&scene, "trace-ls-cold", "PostToolUse", &ls);
    assert!(
        gits_ls_cold
            .iter()
            .filter(|g| g.as_str() == "config")
            .count()
            <= 1
    );
    let (gits_ls_warm, _) = hook_git_trace(&scene, "trace-ls-warm", "PostToolUse", &ls);
    assert!(
        !gits_ls_warm
            .iter()
            .any(|g| matches!(g.as_str(), "config" | "host-registry")),
        "{gits_ls_warm:?}"
    );

    scene.edit("a", "s1", "src/lib.rs", "pub fn x() { 21; }\n");
    let read = post_tool(
        &scene.dir("a"),
        "s1",
        "Read",
        json!({"file_path": scene.dir("a").join("f.txt")}),
    );
    let (gits_rd, _) = hook_git_trace(&scene, "trace-rd", "PostToolUse", &read);
    assert!(
        !gits_rd
            .iter()
            .any(|g| matches!(g.as_str(), "config" | "host-registry")),
        "{gits_rd:?}"
    );

    let ct = post_tool(
        &scene.dir("a"),
        "s1",
        "Bash",
        json!({"command": "cargo test"}),
    );
    let (gits_ct, _) = hook_git_trace(&scene, "trace-ct", "PostToolUse", &ct);
    assert!(
        !gits_ct
            .iter()
            .any(|g| matches!(g.as_str(), "config" | "host-registry")),
        "{gits_ct:?}"
    );

    // Unsetting local host registration still works via sibling bundled fallback.
    let _ = scene.git(
        &scene.repo,
        &[
            "config",
            "--local",
            "--unset",
            "aigit-agent.host.claude.path",
        ],
    );
    let (gits_fallback_cold, _) = hook_git_trace(&scene, "trace-fb-cold", "PostToolUse", &read);
    assert_eq!(
        gits_fallback_cold,
        vec!["config"],
        "cold fallback after local config edit must warm both caches in 1 git config: {gits_fallback_cold:?}"
    );
    let (gits_fallback_warm, _) = hook_git_trace(&scene, "trace-fb-warm", "PostToolUse", &read);
    assert!(
        !gits_fallback_warm
            .iter()
            .any(|g| matches!(g.as_str(), "config" | "host-registry")),
        "bundled fallback warm hook must run 0 git config total: {gits_fallback_warm:?}"
    );

    // Host registrations in ~/.gitconfig or [include]d files must NEVER override local-only scope.
    let inc_host = scene.root.join("inc-host.cfg");
    fs::write(
        &inc_host,
        "[aigit-agent \"host.claude\"]\n\tpath = /never/included/claude\n",
    )
    .unwrap();
    fs::write(
        scene.home.join(".gitconfig"),
        "[aigit-agent \"host.claude\"]\n\tpath = /never/global/claude\n",
    )
    .unwrap();
    scene.config("include.path", inc_host.to_str().unwrap());
    let (gits_isolated, stderr_isolated) =
        hook_git_trace(&scene, "trace-fb-isolated", "PostToolUse", &read);
    assert_eq!(gits_isolated, vec!["config"], "{gits_isolated:?}");
    assert!(
        stderr_isolated.is_empty(),
        "global/included host.claude.path must be ignored on local-only lookup: {stderr_isolated}"
    );

    scene.config("aigit-agent.check", "./custom-check");
    scene.checked_bash("a", "s1", "./custom-check --fast");
    assert!(scene.stop("a", "s1", None, false).is_null());
    assert!(!scene.queue().is_empty());
}

#[test]
fn temporary_alarm_setting_bypasses_warm_cache_without_overwriting_it() {
    let scene = Scene::new("cfg-ephemeral", &["a"]);
    scene.config("aigit-agent.alarmAfter", "1800");
    scene.session_start("a", "s1");
    let dir = scene.dir("a");
    let sent = scene.agent(
        &dir,
        &[
            "tell",
            "--key",
            "k",
            "--todo",
            "--to",
            "s1",
            "--text",
            "please check",
        ],
    );
    assert_eq!(sent["ok"], true, "{sent}");
    let waiting = |status: &serde_json::Value| {
        status["alarms"]
            .as_array()
            .unwrap()
            .iter()
            .any(|a| a["kind"] == "waiting")
    };
    assert!(!waiting(&scene.agent_status("a")));
    let cache_file = scene.data().join("agent/config-cache.json");
    let status_with = |key: &str, value: &str| -> serde_json::Value {
        let mut cmd = std::process::Command::new(aigit_test_kit::cargo_bin!("aigit-agent"));
        scene.env(&mut cmd);
        let out = cmd
            .current_dir(&dir)
            .args(["status", "--json"])
            .env("GIT_CONFIG_COUNT", "1")
            .env("GIT_CONFIG_KEY_0", key)
            .env("GIT_CONFIG_VALUE_0", value)
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        serde_json::from_slice(&out.stdout).unwrap()
    };

    // Transport settings allow warming the cache, but stay out of it.
    fs::remove_file(&cache_file).unwrap();
    let remote = status_with(
        "credential.https://example.test.helper",
        "private-test-marker",
    );
    assert!(!waiting(&remote["dirs"][0]));
    let before = fs::read(&cache_file).unwrap();
    let parsed: serde_json::Value = serde_json::from_slice(&before).unwrap();
    assert!(!parsed["entries"].as_object().unwrap().is_empty());
    assert!(!String::from_utf8_lossy(&before).contains("private-test-marker"));

    let status = status_with("aigit-agent.alarmAfter", "0");
    assert!(waiting(&status["dirs"][0]), "{status}");
    assert_eq!(fs::read(&cache_file).unwrap(), before);
    assert!(!waiting(&scene.agent_status("a")));
}
