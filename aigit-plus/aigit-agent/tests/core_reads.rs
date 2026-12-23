//! What each session read and each change wrote, for whoever hands out
//! work later (`aigit agent status`: `read`, `wrote`, `--path`). Only
//! recorded; nothing is said to the agent because of it.

use crate::common;

use common::{Scene, post_tool};
use serde_json::{Value, json};
use std::fs;
use std::path::Path;
use std::time::Instant;

fn paths(value: &Value) -> Vec<String> {
    let mut out: Vec<String> = value
        .as_array()
        .unwrap_or_else(|| panic!("not a list: {value}"))
        .iter()
        .map(|p| p.as_str().unwrap().to_string())
        .collect();
    out.sort();
    out
}

fn ok(out: std::process::Output) {
    assert!(out.status.success(), "{out:?}");
}

fn claude(scene: &Scene, dir: &Path) {
    // Read a file, search a directory, search without a path (not
    // recorded), read outside the work directory (not recorded).
    let calls = [
        ("Read", json!({"file_path": dir.join("f.txt")})),
        ("Grep", json!({"pattern": "fn", "path": dir.join("src")})),
        ("Glob", json!({"pattern": "**/*.rs"})),
        ("Read", json!({"file_path": "/etc/hostname"})),
    ];
    for (tool, input) in calls {
        scene.hook(&post_tool(dir, "s-claude", tool, input));
    }
}

fn codex(scene: &Scene, dir: &Path) {
    let calls = [
        ("read_file", json!({"file_path": dir.join("g.txt")})),
        ("grep_files", json!({"pattern": "fn", "path": "src"})),
    ];
    for (tool, input) in calls {
        let payload = json!({
            "session_id": "s-codex", "cwd": dir, "hook_event_name": "PostToolUse",
            "tool_name": tool, "tool_input": input, "tool_response": {"success": true},
        });
        ok(scene.host_hook("codex", "PostToolUse", &payload));
    }
}

fn agy(scene: &Scene, dir: &Path) {
    let calls = [
        ("view_file", json!({"AbsolutePath": dir.join("f.txt")})),
        (
            "grep_search",
            json!({"SearchPath": dir.join("src/lib.rs"), "Query": "fn"}),
        ),
    ];
    for (i, (tool, args)) in calls.into_iter().enumerate() {
        let payload = json!({
            "cwd": dir, "conversationId": "s-agy", "workspacePaths": [dir],
            "hookEventName": "PostToolUse",
            "toolCall": {"id": format!("t{i}"), "name": tool, "args": args},
        });
        ok(scene.host_hook("agy", "PostToolUse", &payload));
    }
}

fn dsh(scene: &Scene, dir: &Path) {
    let calls = [
        ("read", json!({"file_path": dir.join("g.txt")})),
        ("grep", json!({"pattern": "fn", "path": dir.join("src")})),
    ];
    for (i, (tool, input)) in calls.into_iter().enumerate() {
        let payload = json!({
            "hook": "tools/post-execute", "session_id": "s-dsh", "cwd": dir,
            "tool_name": tool, "call_id": format!("c{i}"), "tool_input": input,
            "tool_result": {"is_error": false},
        });
        ok(scene.host_hook("dsh", "tools/post-execute", &payload));
    }
}

#[test]
fn every_host_records_what_its_tools_read_and_searched() {
    let scene = Scene::new("reads-hosts", &["a", "b", "c", "d"]);
    claude(&scene, &scene.dir("a"));
    codex(&scene, &scene.dir("b"));
    agy(&scene, &scene.dir("c"));
    dsh(&scene, &scene.dir("d"));
    let read = |dir| paths(&scene.agent_status(dir)["read"]);
    assert_eq!(read("a"), ["f.txt", "src"]);
    assert_eq!(read("b"), ["g.txt", "src"]);
    assert_eq!(read("c"), ["f.txt", "src/lib.rs"]);
    assert_eq!(read("d"), ["g.txt", "src"]);
    // Read again: listed once.
    scene.read_file("a", "s-claude", "f.txt");
    assert_eq!(read("a"), ["f.txt", "src"]);
    // Nothing read nothing said: no words came of it.
    assert_eq!(scene.agent_status("a")["held"], json!([]));
}

#[test]
fn a_new_session_starts_its_own_record() {
    let scene = Scene::new("reads-session", &["a"]);
    scene.read_file("a", "s1", "f.txt");
    scene.session_start("a", "s2");
    scene.read_file("a", "s2", "g.txt");
    assert_eq!(paths(&scene.agent_status("a")["read"]), ["g.txt"]);
}

#[test]
fn wrote_is_what_the_change_in_progress_touched() {
    let scene = Scene::new("reads-wrote", &["a", "b"]);
    scene.read_file("b", "s2", "f.txt");
    assert_eq!(scene.agent_status("b")["wrote"], json!([]));
    scene.edit("a", "s1", "g.txt", "g changed\n");
    scene.edit("a", "s1", "src/new.rs", "pub fn y() {}\n");
    let status = scene.agent_status("a");
    let wrote = paths(&status["wrote"]);
    assert_eq!(wrote, ["g.txt", "src/new.rs"]);
    assert_eq!(status["wrote_error"], Value::Null);
    // The same as aigit's change: its newest version against its base.
    let shown = scene.aigit(&scene.dir("a"), &["show", &change(&scene, "a")]);
    let (base, newest) = (&shown["version"]["base"], &shown["version"]["commit"]);
    let args = [
        "diff",
        "--name-only",
        base.as_str().unwrap(),
        newest.as_str().unwrap(),
    ];
    let diff = scene.git(&scene.dir("a"), &args);
    let mut of_change: Vec<&str> = diff.lines().collect();
    of_change.sort();
    assert_eq!(wrote, of_change);
}

fn change(scene: &Scene, dir: &str) -> String {
    let dirs = scene.aigit(&scene.repo, &["dirs"]);
    let root = scene.git(&scene.dir(dir), &["rev-parse", "--show-toplevel"]);
    dirs["dirs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["dir"] == root.as_str())
        .and_then(|d| d["change"].as_str())
        .unwrap_or_else(|| panic!("no change for {dir}: {dirs}"))
        .to_string()
}

#[test]
fn path_keeps_the_directories_that_read_or_wrote_it() {
    let scene = Scene::new("reads-path", &["a", "b", "c"]);
    claude(&scene, &scene.dir("a")); // f.txt, src
    scene.read_file("b", "s-b", "g.txt");
    scene.edit("c", "s-c", "f.txt", "changed\n");
    let names = |args: &[&str]| -> Vec<String> {
        let mut full = vec!["status", "--json"];
        full.extend_from_slice(args);
        let out = scene.agent(&scene.dir("a"), &full);
        assert_eq!(out["ok"], true, "{out}");
        let mut dirs: Vec<String> = out["dirs"]
            .as_array()
            .unwrap()
            .iter()
            .map(|d| {
                let dir = d["dir"].as_str().unwrap();
                Path::new(dir).file_name().unwrap().to_string_lossy().into()
            })
            .collect();
        dirs.sort();
        dirs
    };
    assert_eq!(names(&[]), ["a", "b", "c"]);
    // Read by a, written by c.
    assert_eq!(names(&["--path", "f.txt"]), ["a", "c"]);
    // Under a directory a searched.
    assert_eq!(names(&["--path", "src/lib.rs"]), ["a"]);
    assert_eq!(names(&["--path", "g.txt", "--path", "src"]), ["a", "b"]);
    assert_eq!(names(&["--path=g.txt"]), ["b"]);
    assert!(names(&["--path", "nothing.txt"]).is_empty());
    // Relative to where the command runs.
    let out = scene.agent(
        &scene.dir("a").join("src"),
        &["status", "--json", "--path", "lib.rs"],
    );
    assert_eq!(out["dirs"].as_array().unwrap().len(), 1, "{out}");
    // A path outside the work directory is refused, not taken as nothing.
    let out = scene.agent(&scene.dir("a"), &["status", "--json", "--path", "/etc"]);
    assert_eq!(out["ok"], false, "{out}");
    assert_eq!(out["error"], "usage");
}

/// A session that reads thousands of files: each step appends what it
/// read; the record is rewritten only now and then, not at every step.
#[test]
fn reading_many_files_appends_and_rarely_rewrites() {
    let scene = Scene::new("reads-many", &["a"]);
    let dir = scene.dir("a");
    let time = |file: &str| {
        let started = Instant::now();
        let input = json!({"file_path": dir.join(file)});
        scene.hook(&post_tool(&dir, "s1", "Read", input));
        started.elapsed()
    };
    // With little read so far.
    let mut small = std::time::Duration::ZERO;
    for i in 0..10 {
        small = small.max(time(&format!("small{i}.txt")));
    }
    let key = scene.state_file("a");
    let log = scene
        .data()
        .join("agent/reads")
        .join(key.file_stem().unwrap())
        .with_extension("log");
    assert!(log.is_file(), "{}", log.display());
    // As if 20000 files had been read in this session.
    let mut text = fs::read_to_string(&log).unwrap();
    for i in 0..20_000 {
        text.push_str(&format!("src/m{}/file{i}.rs\n", i % 50));
    }
    fs::write(&log, &text).unwrap();
    // The first step after the record grew past twice its size drops
    // repeats once.
    time("first.txt");
    let after_first = scene.state("a")["session"]["look_log"].as_u64().unwrap();
    assert!(after_first > 300_000, "rewritten once: {after_first}");
    let mut slowest = std::time::Duration::ZERO;
    for i in 0..30 {
        slowest = slowest.max(time(&format!("more{i}.txt")));
    }
    assert_eq!(
        scene.state("a")["session"]["look_log"].as_u64().unwrap(),
        after_first,
        "no step rewrote the record"
    );
    let size = fs::metadata(&log).unwrap().len();
    assert!(size > after_first, "steps appended");
    let read = scene.agent_status("a")["read"].as_array().unwrap().len();
    assert_eq!(read, 10 + 20_000 + 1 + 30);
    // An append costs about what a step costs anyway; generous bounds for
    // a loaded machine.
    println!("slowest step: {small:?} with 10 files read, {slowest:?} with 20000");
    assert!(
        slowest < small * 5 + std::time::Duration::from_secs(1),
        "{slowest:?} vs {small:?}"
    );
}
