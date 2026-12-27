//! How many gits a hook starts: the hook runs at every step of the agent.

use crate::common;

#[cfg(unix)]
use common::bin_dir;
use common::{Scene, hook_git_trace, post_tool};
use serde_json::{Value, json};
#[cfg(unix)]
use std::fs;
#[cfg(unix)]
use std::io::Write;
#[cfg(unix)]
use std::path::Path;
#[cfg(unix)]
use std::process::{Command, Stdio};

fn gits_of_hook(scene: &Scene, name: &str, hook_name: &str, payload: &Value) -> Vec<String> {
    let mut gits = hook_git_trace(scene, name, hook_name, payload).0;
    gits.sort();
    gits
}

#[cfg(unix)]
fn make_aigit_logger(dir: &Path, log_file: &Path) -> std::path::PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let real_aigit = bin_dir().join("aigit");
    let wrapper = dir.join("aigit-log-wrap");
    let script = format!(
        "#!/bin/sh\n\
         if [ \"$1\" = \"request\" ]; then\n\
           body=$(cat)\n\
           printf 'request %s\\n' \"$body\" >> '{}'\n\
           printf '%s' \"$body\" | exec '{}' \"$@\"\n\
         else\n\
           printf '%s\\n' \"$*\" >> '{}'\n\
           exec '{}' \"$@\"\n\
         fi\n",
        log_file.display(),
        real_aigit.display(),
        log_file.display(),
        real_aigit.display(),
    );
    fs::write(&wrapper, script).unwrap();
    let mut perms = fs::metadata(&wrapper).unwrap().permissions();
    perms.set_mode(0o755);
    fs::set_permissions(&wrapper, perms).unwrap();
    wrapper
}

// 除宿主登记核对外，写文件之后插件自己和有库模式下的 `aigit publish --path` 都不起 git：
// 仓库在哪里插件自己找，HEAD 读 aigit 的回答，配置只在要用时读，
// `publish --path` 直接在进程里沿路径写 blob 与树（不再调 `git add`）。
#[test]
fn post_edit_only_queries_the_host_registry() {
    if std::env::var_os("AIGIT_NO_LIB").is_some() {
        return; // without its git library aigit asks git everything
    }
    let scene = Scene::new("speed", &["a"]);
    scene.edit("a", "s1", "src/lib.rs", "pub fn x() { 1; }\n");
    let path = scene.write("a", "src/lib.rs", "pub fn x() { 2; }\n");
    let edit = post_tool(&scene.dir("a"), "s1", "Edit", json!({"file_path": path}));
    let edit_gits = gits_of_hook(&scene, "trace-edit", "PostToolUse", &edit);
    assert!(
        edit_gits.is_empty(),
        "PostToolUse Edit with in-process publish --path must start zero additional git: {edit_gits:?}"
    );
    // A tool that only reads: at most the settings, for the idle-steps rule.
    let path = scene.dir("a").join("f.txt");
    let read = post_tool(&scene.dir("a"), "s1", "Read", json!({"file_path": path}));
    let gits = gits_of_hook(&scene, "trace-read", "PostToolUse", &read);
    assert!(gits.iter().all(|git| git == "config"), "{gits:?}");
}

// 普通 PreToolUse（单文件 Edit/Read）走原始字节快速短路：不解析 JSON、不碰锁、不起 git/aigit；
// 前台 Bash PreToolUse 经 `config-cache.json` 缓存在热路径上额外起 0 个 git 进程（仅冷缓存时跑 1 次 `git config`）。
#[test]
fn ordinary_pre_tool_use_short_circuits_with_zero_git() {
    let scene = Scene::new("speed-pre", &["a"]);
    let path = scene.dir("a").join("src/lib.rs");
    let pre_edit = json!({
        "session_id": "s1",
        "cwd": scene.dir("a"),
        "hook_event_name": "PreToolUse",
        "tool_name": "Edit",
        "tool_input": {"file_path": path},
    });
    assert!(
        gits_of_hook(&scene, "trace-pre-edit", "PreToolUse", &pre_edit).is_empty(),
        "ordinary PreToolUse Edit must not start git"
    );
    if std::env::var_os("AIGIT_NO_LIB").is_some() {
        return; // without its git library, `aigit hold` asks git where the repo is
    }
    let pre_bash = json!({
        "session_id": "s1",
        "cwd": scene.dir("a"),
        "hook_event_name": "PreToolUse",
        "tool_name": "Bash",
        "tool_input": {"command": "cargo test"},
    });
    let cold = gits_of_hook(&scene, "trace-pre-bash-cold", "PreToolUse", &pre_bash);
    // First admission reads status. Its record check samples a temporary index.
    let mut cold = cold.iter().map(String::as_str).collect::<Vec<_>>();
    cold.sort_unstable();
    assert_eq!(
        cold,
        [
            "add",
            "config",
            "diff-index",
            "ls-files",
            "ls-files",
            "ls-files"
        ],
        "cold PreToolUse Bash must warm both caches in one git config call and sample status once"
    );
    assert!(
        gits_of_hook(&scene, "trace-pre-bash-warm", "PreToolUse", &pre_bash).is_empty(),
        "warm PreToolUse Bash must hit config-cache.json with zero git (including host-registry)"
    );
}

#[cfg(unix)]
#[test]
fn turn_end_uses_queue_wait_and_skips_redundant_entry_queries() {
    let scene = Scene::new("turn-queue-wait", &["a"]);
    // Without a required check, enqueue itself can return `landed`. Exercise
    // the queue-wait path with a real outstanding check.
    scene.pre_land("exit 0");
    scene.session_start("a", "s1");
    scene.edit("a", "s1", "src/lib.rs", "pub fn x() { 22; }\n");

    let log_file = scene.root.join("turn-aigit.log");
    let wrapper = make_aigit_logger(&scene.root, &log_file);
    let stop = json!({
        "session_id": "s1",
        "cwd": scene.dir("a"),
        "hook_event_name": "Stop",
        "stop_hook_active": false,
        "background_tasks": [],
    });
    let mut cmd = Command::new(crate::common::claude_bin());
    cmd.args(["hook", "Stop"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    scene.env(&mut cmd);
    cmd.env("AIGIT_EXE", &wrapper);
    let mut child = cmd.spawn().unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(stop.to_string().as_bytes())
        .unwrap();
    assert!(child.wait_with_output().unwrap().status.success());
    assert_eq!(
        scene.on_main("src/lib.rs").as_deref(),
        Some("pub fn x() { 22; }\n")
    );

    let logged = fs::read_to_string(&log_file).unwrap_or_default();
    let lines: Vec<&str> = logged.lines().collect();
    assert!(
        lines.iter().any(|l| l.starts_with("queue wait ")),
        "TurnEnd must use `aigit queue wait`, got:\n{logged}"
    );
    let entry_queries = lines
        .iter()
        .filter(|l| l.contains("\"op\":\"entry\"") || l.contains("\"op\":\"events\""))
        .count();
    assert_eq!(entry_queries, 0, "got:\n{logged}");
}

#[cfg(unix)]
#[test]
fn bundled_hook_runs_in_process_and_honors_explicit_base_override() {
    use std::os::unix::fs::PermissionsExt;

    let scene = Scene::new("inproc-fastpath", &["a"]);
    let isolated = scene.root.join("solo-bin");
    fs::create_dir_all(&isolated).unwrap();
    let solo_claude = isolated.join("aigit-agent-claude");
    aigit_plugin_kit::testing::copy_bin(crate::common::claude_bin(), &solo_claude);
    // Register the standalone copy in a directory containing NO `aigit-agent`
    // sibling binary: hooks still succeed completely in-process (0 child base).
    scene.config(
        "aigit-agent.host.claude.path",
        solo_claude.to_str().unwrap(),
    );

    let run_hook = |event: &str, payload: &Value, base_override: Option<&Path>| {
        let mut cmd = Command::new(&solo_claude);
        cmd.args(["hook", event])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        scene.env(&mut cmd);
        cmd.env_remove("AIGIT_AGENT_BIN");
        if let Some(base) = base_override {
            cmd.env("AIGIT_AGENT_BIN", base);
        }
        let mut child = cmd.spawn().unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(payload.to_string().as_bytes())
            .unwrap();
        child.wait_with_output().unwrap()
    };

    let start = json!({
        "session_id": "s1",
        "cwd": scene.dir("a"),
        "hook_event_name": "SessionStart",
        "source": "startup",
    });
    let out = run_hook("SessionStart", &start, None);
    assert!(out.status.success(), "{out:?}");
    let reply: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert!(
        !reply["hookSpecificOutput"]["additionalContext"]
            .as_str()
            .unwrap_or("")
            .is_empty(),
        "expected opening context from in-process bundled hook: {reply}"
    );

    let file = scene.write("a", "src/lib.rs", "pub fn inproc() -> u32 { 7 }\n");
    let edit = post_tool(&scene.dir("a"), "s1", "Edit", json!({"file_path": file}));
    let out = run_hook("PostToolUse", &edit, None);
    assert!(out.status.success(), "{out:?}");
    let status = scene.agent(&scene.dir("a"), &["status", "--json"]);
    assert_eq!(status["dirs"][0]["session"], "s1", "{status}");

    // Setting AIGIT_AGENT_BIN to a non-sibling binary still falls back to v1 wire.
    let marker = scene.root.join("wire-called");
    let wrapper = scene.root.join("custom-base");
    let real_agent = bin_dir().join("aigit-agent");
    let script = format!(
        "#!/bin/sh\necho \"$*\" >> '{}'\nexec '{}' \"$@\"\n",
        marker.display(),
        real_agent.display(),
    );
    fs::write(&wrapper, script).unwrap();
    let mut perms = fs::metadata(&wrapper).unwrap().permissions();
    perms.set_mode(0o755);
    fs::set_permissions(&wrapper, perms).unwrap();

    let read = post_tool(&scene.dir("a"), "s1", "Read", json!({"file_path": file}));
    let out = run_hook("PostToolUse", &read, Some(&wrapper));
    assert!(out.status.success(), "{out:?}");
    let logged = fs::read_to_string(&marker).unwrap_or_default();
    assert!(
        logged.contains("host hook claude "),
        "non-sibling AIGIT_AGENT_BIN must route over v1 wire: {logged:?}"
    );
}
