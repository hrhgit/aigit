//! Claude Code for Windows on a WSL share: the hook moves into the
//! distribution with Linux paths. A stand-in `wsl.exe` runs the rest here.
use crate::common::{Scene, hook_command, write_stdin};
use aigit_plugin_kit::testing::write_exec;
use serde_json::{Value, json};
use std::fs;
use std::path::Path;
use std::process::{Output, Stdio};

/// Accepts exactly what the adapter sends: `-d <distro> --cd <dir> --exec …`.
const WSL: &str = r#"#!/bin/sh
[ "$1 $2 $3 $5" = "-d Test-1 --cd --exec" ] || exit 99
echo "$4" >> "$0.log"
cd "$4" || exit 98
shift 5
exec "$@"
"#;

fn share(path: &Path) -> String {
    let path = path.canonicalize().unwrap();
    format!(
        r"\\wsl.localhost\Test-1{}",
        path.to_str().unwrap().replace('/', r"\")
    )
}

fn hook(scene: &Scene, cwd: &str, event: &str, fields: Value) -> Output {
    let bin = scene.root.join("win");
    if !bin.exists() {
        fs::create_dir(&bin).unwrap();
        write_exec(bin.join("wsl.exe"), WSL);
    }
    let mut payload = json!({
        "session_id": "win-1", "hook_event_name": event, "cwd": cwd,
        "transcript_path": r"C:\Users\u\.claude\projects\p\win-1.jsonl",
    });
    payload
        .as_object_mut()
        .unwrap()
        .extend(fields.as_object().unwrap().clone());
    let mut cmd = hook_command("claude", event);
    scene.env(&mut cmd);
    let path = std::env::join_paths(
        std::iter::once(bin).chain(std::env::split_paths(&std::env::var_os("PATH").unwrap())),
    )
    .unwrap();
    let mut child = cmd
        .env("PATH", path)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    write_stdin(&mut child, payload.to_string().as_bytes(), true);
    child.wait_with_output().unwrap()
}

fn calls(scene: &Scene) -> usize {
    fs::read_to_string(scene.root.join("win/wsl.exe.log"))
        .unwrap_or_default()
        .lines()
        .count()
}

#[test]
fn a_session_on_the_share_is_recorded_and_landed_in_the_distribution() {
    let scene = Scene::new("claude-wsl", &["a"]);
    let dir = scene.dir("a");
    let cwd = share(&dir);
    let run = |event, fields| {
        let out = hook(&scene, &cwd, event, fields);
        assert!(out.status.success(), "{event}: {out:?}");
        out.stdout
    };
    let stamp = || aigit_host_kit::wsl::last_forwarded(&scene.data(), "claude");
    assert_eq!(stamp(), None);
    let started = run("SessionStart", json!({"source": "startup"}));
    let started: Value = serde_json::from_slice(&started).unwrap();
    assert_eq!(
        started["hookSpecificOutput"]["hookEventName"],
        "SessionStart"
    );
    run(
        "UserPromptSubmit",
        json!({"prompt": r"改 \\wsl.localhost\Test-1\x"}),
    );
    assert!(stamp().is_some());
    // Nothing to say before a read, so it never pays for a trip into WSL.
    let before = calls(&scene);
    let file = format!(r"{cwd}\src\lib.rs");
    run(
        "PreToolUse",
        json!({"tool_name": "Read", "tool_input": {"file_path": file}}),
    );
    assert_eq!(calls(&scene), before);

    scene.write("a", "src/lib.rs", "pub fn windows() {}\n");
    run(
        "PostToolUse",
        json!({"tool_name": "Edit", "tool_use_id": "t1",
               "tool_input": {"file_path": file}, "tool_response": {"filePath": file}}),
    );
    run(
        "Stop",
        json!({"stop_hook_active": false, "background_tasks": [], "last_assistant_message": "好了"}),
    );
    assert_eq!(calls(&scene), before + 2);

    let rows = scene.agent(&scene.repo, &["turns", "--json"])["turns"].clone();
    assert_eq!(rows.as_array().unwrap().len(), 1, "{rows}");
    assert_eq!(rows[0]["session"], "win-1");
    assert_eq!(rows[0]["dir"], json!(dir.canonicalize().unwrap()));
    assert_eq!(rows[0]["text"], r"改 \\wsl.localhost\Test-1\x");
    assert_eq!(rows[0]["state"], "done");
    scene.aigit(&scene.repo, &["queue", "run"]);
    let trunk = scene.git(&dir, &["show", "refs/aigit/main:src/lib.rs"]);
    assert_eq!(trunk, "pub fn windows() {}");
}

#[test]
fn a_share_without_a_center_is_silent_and_a_missing_registration_is_named() {
    let scene = Scene::new("claude-wsl-off", &["a"]);
    let plain = scene.root.join("plain");
    fs::create_dir(&plain).unwrap();
    let start = json!({"source": "startup"});
    let out = hook(&scene, &share(&plain), "SessionStart", start.clone());
    assert!(
        out.status.success() && out.stdout.is_empty() && out.stderr.is_empty(),
        "{out:?}"
    );

    let key = "aigit-agent.host.claude.path";
    scene.git(&scene.repo, &["config", "--local", "--unset-all", key]);
    let out = hook(&scene, &share(&scene.dir("a")), "SessionStart", start);
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    assert!(String::from_utf8_lossy(&out.stderr).contains("aigit setup --host claude"));
}

#[test]
fn a_local_directory_never_goes_through_wsl() {
    let scene = Scene::new("claude-wsl-local", &["a"]);
    let dir = scene.dir("a");
    let out = hook(
        &scene,
        dir.to_str().unwrap(),
        "SessionStart",
        json!({"source": "startup"}),
    );
    assert!(out.status.success(), "{out:?}");
    assert_eq!(scene.state("a")["session"]["id"], "win-1");
    assert_eq!(calls(&scene), 0);
    assert_eq!(
        aigit_host_kit::wsl::last_forwarded(&scene.data(), "claude"),
        None
    );
}
