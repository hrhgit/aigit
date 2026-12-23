//! The state kept between hook calls: written by many processes at once,
//! and read back after a power cut lost its last writes.

use crate::common;

use common::Scene;
use std::fs;
use std::thread;

#[test]
fn many_processes_write_one_directory_state_at_once() {
    let scene = Scene::new("concurrent", &["a"]);
    let dir = scene.dir("a");
    thread::scope(|s| {
        for i in 0..12 {
            let (scene, dir) = (&scene, &dir);
            s.spawn(move || {
                let key = format!("k{i}");
                let text = format!("message {i}");
                let out = scene.agent(
                    dir,
                    &[
                        "tell", "--key", &key, "--path", "f.txt", "--to", "s1", "--text", &text,
                    ],
                );
                assert_eq!(out["ok"], true, "{out}");
            });
        }
        // Concurrent hooks share the state file. Reading an unrelated file
        // keeps the twelve messages pending until we can check their keys.
        for _ in 0..4 {
            let scene = &scene;
            s.spawn(move || {
                assert!(Scene::said(&scene.read_file("a", "s1", "g.txt")).is_empty());
            });
        }
    });
    let held = scene.agent_status("a")["held"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    assert_eq!(held.len(), 12, "{held:?}");
    for i in 0..12 {
        let key = format!("k{i}");
        let want = format!("message {i}");
        let entry = held.iter().find(|w| w["key"] == key.as_str());
        assert!(
            entry.is_some_and(|w| w["text"] == want.as_str()),
            "missing or corrupted {key}: {held:?}"
        );
    }
    // A race between readers of the attached file must neither lose nor
    // duplicate any of the original messages.
    let replies = thread::scope(|s| {
        let readers: Vec<_> = (0..4)
            .map(|_| s.spawn(|| Scene::said(&scene.read("a", "s1"))))
            .collect();
        readers
            .into_iter()
            .map(|reader| reader.join().unwrap())
            .collect::<Vec<_>>()
    });
    let mut delivered: Vec<_> = replies.iter().flat_map(|reply| reply.lines()).collect();
    let mut expected: Vec<_> = (0..12)
        .map(|i| format!("（aigit 转交）message {i}"))
        .collect();
    delivered.sort();
    expected.sort();
    assert_eq!(delivered, expected);
    assert!(common::undelivered(&scene, "a").is_empty());
    assert!(
        !scene
            .data()
            .join("agent/dirs")
            .read_dir()
            .unwrap()
            .flatten()
            .any(|e| {
                let name = e.file_name();
                let name = name.to_string_lossy();
                name.ends_with(".new") || name.ends_with(".tmp")
            }),
        "no half-written files left"
    );
}

#[test]
fn two_directories_and_two_sessions_at_once() {
    let scene = Scene::new("two-sessions", &["a", "b"]);
    thread::scope(|s| {
        for (dir, session, file) in [("a", "sa", "a.txt"), ("b", "sb", "b.txt")] {
            let scene = &scene;
            s.spawn(move || {
                scene.session_start(dir, session);
                scene.edit(dir, session, file, &format!("{dir}\n"));
                scene.read(dir, session);
                let answer = scene.stop(dir, session, Some(0), false);
                assert!(answer.is_null(), "{dir}: {answer}");
            });
        }
    });
    scene.settle();
    assert_eq!(scene.on_main("a.txt").unwrap(), "a\n");
    assert_eq!(scene.on_main("b.txt").unwrap(), "b\n");
    assert_eq!(scene.agent_status("a")["session"], "sa");
    assert_eq!(scene.agent_status("b")["session"], "sb");
}

#[test]
fn a_cut_short_state_file_is_recognized_and_started_again() {
    let scene = Scene::new("torn", &["a"]);
    scene.edit("a", "s1", "src/lib.rs", "pub fn x() { 1; }\n");
    fs::write(scene.state_file("a"), "{\"format\":5,\"dir\":").unwrap();
    // Works on, and says it started again.
    scene.edit("a", "s1", "src/lib.rs", "pub fn x() { 2; }\n");
    assert_eq!(scene.state("a")["recovered"], true);
    assert_eq!(scene.agent_status("a")["recovered"], true);
    let answer = scene.stop("a", "s1", Some(0), false);
    assert!(answer.is_null(), "{answer}");
    assert_eq!(scene.on_main("src/lib.rs").unwrap(), "pub fn x() { 2; }\n");
}

#[test]
fn an_older_format_state_file_is_rejected_and_preserved() {
    let scene = Scene::new("old-format", &["a"]);
    scene.edit("a", "s1", "src/lib.rs", "pub fn x() { 1; }\n");
    let state_path = scene.state_file("a");
    let legacy = format!(
        "{{\"format\":3,\"dir\":{:?},\"session\":\"s1\",\"batch\":[\"src/lib.rs\"]}}",
        scene.dir("a")
    );
    fs::write(&state_path, &legacy).unwrap();

    let path = scene.write("a", "src/lib.rs", "pub fn x() { 2; }\n");
    let out = scene.hook_raw(&common::post_tool(
        &scene.dir("a"),
        "s1",
        "Edit",
        serde_json::json!({"file_path": path}),
    ));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("格式是 3")
            && stderr.contains(&format!("格式 {}", aigit_agent::core::state::FORMAT))
            && stderr.contains("已保留原文件"),
        "hook must reject older format explicitly: {stderr}"
    );
    assert_eq!(
        fs::read_to_string(&state_path).unwrap(),
        legacy,
        "older format state file must not be overwritten or cleared"
    );

    let tell_out = scene.agent(
        &scene.dir("a"),
        &[
            "tell", "--key", "k1", "--todo", "--to", "s1", "--text", "fix",
        ],
    );
    assert_eq!(tell_out["ok"], false, "{tell_out}");
    assert_eq!(fs::read_to_string(&state_path).unwrap(), legacy);

    let status = scene.agent(&scene.repo, &["status", "--json"]);
    assert!(
        status["alarms"]
            .as_array()
            .unwrap()
            .iter()
            .any(|a| a["kind"] == "unsupported_format"),
        "{status}"
    );
}

#[test]
fn a_state_file_missing_its_last_writes_never_lands_an_old_version() {
    let scene = Scene::new("stale", &["a"]);
    scene.edit("a", "s1", "src/lib.rs", "pub fn x() { 1; }\n");
    let old = fs::read(scene.state_file("a")).unwrap();
    scene.edit("a", "s1", "src/more.rs", "pub fn more() {}\n");
    // The power cut took the last write.
    fs::write(scene.state_file("a"), old).unwrap();
    // Moving to a new place would land "the version before": the file does
    // not know it, so nothing is landed rather than an older one.
    scene.edit("a", "s1", "docs/x.md", "# x\n");
    assert!(scene.queue().is_empty(), "{:?}", scene.queue());
    // The next landing moment lands the current version as usual.
    let answer = scene.stop("a", "s1", Some(0), false);
    assert!(answer.is_null(), "{answer}");
    assert_eq!(scene.on_main("src/more.rs").unwrap(), "pub fn more() {}\n");
}

#[test]
fn outside_a_repository_with_aigit_nothing_happens() {
    use std::io::Write;
    use std::process::{Command, Stdio};

    let root = std::env::temp_dir().join(format!("aigit-agent-outside-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    let home = root.join("home");
    let plain = root.join("plain");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&plain).unwrap();
    let mut init_cmd = Command::new("git");
    aigit_plugin_kit::aigit::clear_detached_env(&mut init_cmd);
    let init = init_cmd
        .current_dir(&plain)
        .env("HOME", &home)
        .env("XDG_CONFIG_HOME", home.join(".config"))
        .env("GIT_CONFIG_GLOBAL", home.join(".gitconfig"))
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .args(["init", "-q"])
        .status()
        .unwrap();
    assert!(init.success());

    let payload = common::post_tool(
        &plain,
        "s1",
        "Bash",
        serde_json::json!({"command": "cargo test"}),
    );
    let mut cmd = Command::new(crate::common::claude_bin());
    aigit_plugin_kit::aigit::clear_detached_env(&mut cmd);
    let mut child = cmd
        .args(["hook", "PostToolUse"])
        .env("PATH", common::test_path([common::bin_dir()]))
        .env("HOME", &home)
        .env("XDG_CONFIG_HOME", home.join(".config"))
        .env("GIT_CONFIG_GLOBAL", home.join(".gitconfig"))
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env_remove("AIGIT_EXE")
        .env_remove("AIGIT_AGENT_REPLY")
        .env_remove("AIGIT_AGENT_LOG")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(payload.to_string().as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success());
    assert!(out.stdout.is_empty() && out.stderr.is_empty(), "{out:?}");
    assert!(!plain.join(".git/aigit").exists());
    let _ = fs::remove_dir_all(&root);
}
