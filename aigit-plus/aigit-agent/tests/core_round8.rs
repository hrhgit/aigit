//! Round 8 (`agentfix8`) integration tests: sidecar `writers`, `corrupt_state`
//! alarm, symlink `Place::locate` normalization (L-06), plugin interface
//! migrations, host bridging fixes, and foreground tool holds.

mod common;

use common::Scene;
use serde_json::{Value, json};
use std::fs;
use std::process::Command;

#[test]
fn writers_sidecar_migration_and_corrupt_state_alarm() {
    let scene = Scene::new("writers-sidecar-corrupt", &["a", "b"]);
    scene.session_start("a", "sa");
    scene.edit("a", "sa", "f.txt", "edited by main\n");

    let state_path = scene.state_file("a");
    let sidecar_path = state_path.with_extension("seen.json");
    assert!(
        sidecar_path.is_file(),
        "expected sidecar at {sidecar_path:?}"
    );
    let raw_state: Value = serde_json::from_slice(&fs::read(&state_path).unwrap()).unwrap();
    assert!(
        raw_state["session"].get("writers").is_none(),
        "state JSON must not inline writers: {raw_state}"
    );

    // Legacy migration: inject inline writers into <key>.json and delete sidecar,
    // then run `lock_light` (as `on-event` does) + save and verify writers survive.
    fs::remove_file(&sidecar_path).unwrap();
    let mut legacy = raw_state;
    legacy["session"]["writers"] = json!({"f.txt": "sub-1"});
    fs::write(&state_path, serde_json::to_vec(&legacy).unwrap()).unwrap();

    let dir_a = scene.git(&scene.dir("a"), &["rev-parse", "--show-toplevel"]);
    {
        let locked = aigit_agent::core::state::lock_light(&scene.data(), &dir_a).unwrap();
        locked.save(true).unwrap();
    }
    let migrated_state: Value = serde_json::from_slice(&fs::read(&state_path).unwrap()).unwrap();
    assert!(migrated_state["session"].get("writers").is_none());
    assert!(sidecar_path.is_file());
    let reloaded = aigit_agent::core::state::lock(&scene.data(), &dir_a).unwrap();
    assert_eq!(
        reloaded
            .state
            .session
            .writers
            .get("f.txt")
            .map(String::as_str),
        Some("sub-1"),
        "legacy inline writers must migrate losslessly into <key>.seen.json"
    );
    drop(reloaded);

    // L-11(2): corrupt state JSON surfaces a `corrupt_state` alarm in `aigit agent status`.
    let corrupt_file = scene.data().join("agent/dirs/deadbeef00000000.json");
    fs::write(&corrupt_file, b"{corrupt json").unwrap();
    let st = scene.agent(&scene.repo, &["status", "--json"]);
    assert!(
        st["alarms"]
            .as_array()
            .unwrap()
            .iter()
            .any(|a| a["kind"] == "corrupt_state"),
        "corrupt state file must surface corrupt_state alarm: {st}"
    );
}

#[cfg(unix)]
#[test]
fn l06_ask_git_symlink_normalizes_to_same_state_key() {
    use std::io::Write;
    use std::os::unix::fs::symlink;

    let scene = Scene::new("l06-symlink-key", &["a"]);
    let real_a = scene.dir("a");
    let link_a = scene.root.join("a-link");
    symlink(&real_a, &link_a).unwrap();

    let payload = json!({
        "hook_event_name": "SessionStart",
        "session_id": "s1",
        "cwd": link_a,
    });
    for force_ask_git in [false, true] {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_aigit-agent"));
        cmd.args(["hook", "claude", "SessionStart"]);
        scene.env(&mut cmd);
        if force_ask_git {
            cmd.env("GIT_CONFIG_COUNT", "0");
        }
        cmd.stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());
        let mut child = cmd.spawn().unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(payload.to_string().as_bytes())
            .unwrap();
        let out = child.wait_with_output().unwrap();
        assert!(
            out.status.success(),
            "{:?}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
    let state_files: Vec<_> = fs::read_dir(scene.data().join("agent/dirs"))
        .unwrap()
        .flatten()
        .filter(|e| {
            let n = e.file_name().to_string_lossy().into_owned();
            n.ends_with(".json") && !n.ends_with(".seen.json")
        })
        .collect();
    assert_eq!(
        state_files.len(),
        1,
        "Found::Here and Found::AskGit must map symlinked worktree to the same state file: {state_files:?}"
    );
}
