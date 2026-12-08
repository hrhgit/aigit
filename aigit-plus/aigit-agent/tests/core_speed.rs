//! How many gits a hook starts: the hook runs at every step of the agent.

mod common;

use common::{Scene, post_tool};
use serde_json::{Value, json};
use std::fs;
use std::io::Write;
use std::process::{Command, Stdio};

/// Run the Claude hook with `payload`, tracing git; the git commands (the
/// word after git's own options) started meanwhile, by the hook or by the
/// aigit it ran.
fn gits_of(scene: &Scene, name: &str, payload: &Value) -> Vec<String> {
    let trace = scene.dir(name);
    fs::create_dir_all(&trace).unwrap();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_aigit-agent"));
    cmd.args(["hook", "claude", "PostToolUse"])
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
// 配置只在要用的时候读。剩下的两个是 aigit 读写索引的。
#[test]
fn a_hook_starts_no_git_of_its_own() {
    if std::env::var_os("AIGIT_NO_LIB").is_some() {
        return; // without its git library aigit asks git everything
    }
    let scene = Scene::new("speed", &["a"]);
    scene.edit("a", "s1", "src/lib.rs", "pub fn x() { 1; }\n");
    let path = scene.write("a", "src/lib.rs", "pub fn x() { 2; }\n");
    let edit = post_tool(&scene.dir("a"), "s1", "Edit", json!({"file_path": path}));
    assert_eq!(gits_of(&scene, "trace-edit", &edit), ["add", "write-tree"]);
    // A tool that only reads: at most the settings, for the idle-steps rule.
    let path = scene.dir("a").join("f.txt");
    let read = post_tool(&scene.dir("a"), "s1", "Read", json!({"file_path": path}));
    let gits = gits_of(&scene, "trace-read", &read);
    assert!(gits.iter().all(|git| git == "config"), "{gits:?}");
}
