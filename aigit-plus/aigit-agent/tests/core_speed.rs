//! How many gits a hook starts: the hook runs at every step of the agent.

mod common;

use common::{Scene, post_tool};
use serde_json::{Value, json};
use std::fs;
use std::io::Write;
use std::process::{Command, Stdio};

/// Run the Claude `hook_name` hook with `payload`, tracing git; returns the
/// git commands (the word after git's own options) started meanwhile, by the
/// hook or by the aigit it ran.
fn gits_of_hook(scene: &Scene, name: &str, hook_name: &str, payload: &Value) -> Vec<String> {
    let trace = scene.dir(name);
    fs::create_dir_all(&trace).unwrap();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_aigit-agent"));
    cmd.args(["hook", "claude", hook_name])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    scene.env(&mut cmd);
    cmd.env("GIT_TRACE2_EVENT", &trace);
    let mut child = cmd.spawn().unwrap();
    let input = payload.to_string();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(input.as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success(), "{out:?}");
    let mut gits = vec![];
    for file in fs::read_dir(&trace).unwrap() {
        for line in fs::read_to_string(file.unwrap().path()).unwrap().lines() {
            let event: Value = serde_json::from_str(line).unwrap();
            if event["event"] != "start" {
                continue;
            }
            let argv = event["argv"].as_array().unwrap();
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
    gits.sort();
    gits
}

// 写文件之后，插件自己不起 git：仓库在哪里它自己找，HEAD 在哪个提交读 aigit 的回答，
// 配置只在要用的时候读。剩下的一个是 aigit 读文件、写索引的（索引的树在进程里写）。
#[test]
fn a_hook_starts_no_git_of_its_own() {
    if std::env::var_os("AIGIT_NO_LIB").is_some() {
        return; // without its git library aigit asks git everything
    }
    let scene = Scene::new("speed", &["a"]);
    scene.edit("a", "s1", "src/lib.rs", "pub fn x() { 1; }\n");
    let path = scene.write("a", "src/lib.rs", "pub fn x() { 2; }\n");
    let edit = post_tool(&scene.dir("a"), "s1", "Edit", json!({"file_path": path}));
    assert_eq!(
        gits_of_hook(&scene, "trace-edit", "PostToolUse", &edit),
        ["add"]
    );
    // A tool that only reads: at most the settings, for the idle-steps rule.
    let path = scene.dir("a").join("f.txt");
    let read = post_tool(&scene.dir("a"), "s1", "Read", json!({"file_path": path}));
    let gits = gits_of_hook(&scene, "trace-read", "PostToolUse", &read);
    assert!(gits.iter().all(|git| git == "config"), "{gits:?}");
}

// 普通 PreToolUse（单文件 Edit/Read）走原始字节快速短路：不解析 JSON、不碰锁、不起 git/aigit；
// 前台 Bash PreToolUse 经 `config-cache.json` 缓存在热路径上起 0 个 git 进程（仅冷缓存时跑 1 次 `git config`）。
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
    assert!(
        cold.len() <= 1 && cold.iter().all(|g| g == "config"),
        "cold PreToolUse Bash may run at most 1 git config to warm config-cache.json, got {cold:?}"
    );
    assert!(
        gits_of_hook(&scene, "trace-pre-bash-warm", "PreToolUse", &pre_bash).is_empty(),
        "warm PreToolUse Bash must hit config-cache.json with zero git"
    );
}
