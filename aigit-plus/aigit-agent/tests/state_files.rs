//! State files (`<key>.json`), single read path, corruption/format checks,
//! `0600` privacy, locking, symlink key normalization, and `prune_missing`.

mod common;

use common::{Scene, tell, wait_for};
use serde_json::{Value, json};
use std::fs;
#[cfg(unix)]
use std::io::Write;
use std::process::{Command, Stdio};

fn status_text(scene: &Scene) -> String {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_aigit-agent"));
    cmd.args(["status"]).current_dir(&scene.repo);
    scene.env(&mut cmd);
    let out = cmd.output().unwrap();
    assert!(out.status.success(), "{out:?}");
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn run_on_event(scene: &Scene, jsonl: &str) {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_aigit-agent"));
    cmd.arg("on-event")
        .current_dir(&scene.repo)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    scene.env(&mut cmd);
    let mut child = cmd.spawn().unwrap();
    common::write_stdin(&mut child, jsonl.as_bytes(), false);
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success(), "{out:?}");
}

#[test]
fn wrong_format_bad_json_and_invalid_fields_report_corrupt_and_rebuild() {
    let scene = Scene::new("wrong-fmt-corrupt", &["a"]);
    scene.session_start("a", "sa");
    scene.edit("a", "sa", "f.txt", "edited by main\n");

    let state_path = scene.state_file("a");
    let sidecar_path = state_path.with_extension("seen.json");
    assert!(sidecar_path.is_file());
    let raw_state: Value = serde_json::from_slice(&fs::read(&state_path).unwrap()).unwrap();
    assert!(raw_state["session"].get("writers").is_none());

    let dirs_home = scene.data().join("agent/dirs");
    let prev_fmt = aigit_agent::core::state::MIN_FORMAT - 1;
    let mut wrong_fmt = raw_state;
    wrong_fmt["format"] = json!(prev_fmt);
    fs::write(&state_path, serde_json::to_vec(&wrong_fmt).unwrap()).unwrap();

    // Any unmigrated non-current format counts as corrupt.
    let st = scene.agent(&scene.repo, &["status", "--json"]);
    let alarm = st["alarms"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["kind"] == "corrupt_state")
        .expect("wrong format must raise corrupt_state alarm");
    assert!(alarm["since"].as_u64().is_some_and(|t| t > 0), "{alarm}");
    assert!(status_text(&scene).contains("警报：1 个状态文件损坏"));

    // Next lock/hook rebuilds the state file to current FORMAT with recovered=true.
    fs::remove_file(&sidecar_path).unwrap();
    let dir_a = scene.git(&scene.dir("a"), &["rev-parse", "--show-toplevel"]);
    {
        let mut locked = aigit_agent::core::state::lock_light(&scene.data(), &dir_a).unwrap();
        assert!(locked.state.recovered, "wrong format state must rebuild");
        locked.save(true).unwrap();
    }
    let rebuilt: Value = serde_json::from_slice(&fs::read(&state_path).unwrap()).unwrap();
    assert_eq!(rebuilt["format"], aigit_agent::core::state::FORMAT);

    fs::write(dirs_home.join("deadbeef00000000.json"), b"{corrupt json").unwrap();
    fs::write(
        dirs_home.join("deadbeef00000001.json"),
        format!(
            r#"{{"format":{},"dir":"/nonexistent/bad","session":"not-an-object"}}"#,
            aigit_agent::core::state::FORMAT
        ),
    )
    .unwrap();
    let st = scene.agent(&scene.repo, &["status", "--json"]);
    let alarm2 = st["alarms"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["kind"] == "corrupt_state")
        .expect("corrupt files must surface corrupt_state alarm");
    assert!(alarm2["since"].as_u64().is_some_and(|t| t > 0), "{alarm2}");
    assert!(status_text(&scene).contains("警报：2 个状态文件损坏"));
}

#[test]
fn corrupt_state_has_since_and_clears_for_inactive_worktrees_on_next_hook() {
    let scene = Scene::new("corrupt-wrong-fmt-clear", &["a", "b"]);
    scene.session_start("a", "sa");
    scene.session_start("b", "sb");

    let state_b = scene.state_file("b");
    let dir_b = scene.git(&scene.dir("b"), &["rev-parse", "--show-toplevel"]);
    // Unsupported future format still counts as corrupt.
    let future = aigit_agent::core::state::FORMAT + 1;
    fs::write(
        &state_b,
        format!(r#"{{"format":{future},"dir":"{dir_b}"}}"#),
    )
    .unwrap();

    let st = scene.agent(&scene.repo, &["status", "--json"]);
    let corrupt_alarm = st["alarms"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["kind"] == "corrupt_state")
        .cloned()
        .expect("unsupported future format must raise corrupt_state alarm");
    assert!(corrupt_alarm["since"].as_u64().is_some_and(|t| t > 0));
    assert!(status_text(&scene).contains("警报：1 个状态文件损坏"));

    scene.session_start("a", "sa2");
    let st_after = scene.agent(&scene.repo, &["status", "--json"]);
    assert!(
        !st_after["alarms"]
            .as_array()
            .unwrap()
            .iter()
            .any(|a| a["kind"] == "corrupt_state"),
        "corrupt_state must clear after next hook: {st_after}"
    );

    fs::write(&state_b, b"{broken").unwrap();
    let st_bad = scene.agent(&scene.repo, &["status", "--json"]);
    assert!(
        st_bad["alarms"]
            .as_array()
            .unwrap()
            .iter()
            .any(|a| a["kind"] == "corrupt_state")
    );
    run_on_event(
        &scene,
        &format!(
            "{}\n",
            json!({"seq": 1, "kind": "main_advanced", "to": "abc"})
        ),
    );
    let st_after_ev = scene.agent(&scene.repo, &["status", "--json"]);
    assert!(
        !st_after_ev["alarms"]
            .as_array()
            .unwrap()
            .iter()
            .any(|a| a["kind"] == "corrupt_state"),
        "on-event must clear corrupt_state for inactive worktrees: {st_after_ev}"
    );
}

#[test]
fn deleted_dir_is_omitted_from_status_and_pruned_on_session_start_and_on_event() {
    let scene = Scene::new("prune-deleted-dir", &["a", "b"]);
    scene.session_start("a", "sa");
    scene.session_start("b", "sb");
    scene.read_file("b", "sb", "f.txt");
    scene.edit("b", "sb", "f.txt", "unlanded in b\n");
    tell(
        &scene,
        "b",
        &[
            "--todo", "--key", "t1", "--path", "f.txt", "--text", "fix b",
        ],
    );
    scene.session_end("b", "sb");

    let state_b = scene.state_file("b");
    let key_b = state_b.file_stem().unwrap().to_string_lossy().into_owned();
    let dirs_home = scene.data().join("agent/dirs");
    let reads_home = scene.data().join("agent/reads");
    let files_b = [
        state_b.clone(),
        dirs_home.join(format!("{key_b}.seen.json")),
        dirs_home.join(format!("{key_b}.lock")),
        dirs_home.join(format!("{key_b}.stale.tmp")),
        reads_home.join(format!("{key_b}.log")),
    ];
    for extra in &files_b[1..] {
        fs::create_dir_all(extra.parent().unwrap()).unwrap();
        fs::write(extra, b"residue").unwrap();
    }
    let wrong_fmt_orphan = dirs_home.join("0000000000000003.json");
    let corrupt_orphan = dirs_home.join("0000000000000bad.json");
    fs::write(&wrong_fmt_orphan, r#"{"format":3,"dir":"/deleted/old"}"#).unwrap();
    fs::write(&corrupt_orphan, b"{bad").unwrap();

    fs::remove_dir_all(scene.dir("b")).unwrap();

    let st = scene.agent(&scene.repo, &["status", "--json"]);
    let dir_b_str = scene.dir("b").to_string_lossy().into_owned();
    assert!(
        !st["dirs"]
            .as_array()
            .unwrap()
            .iter()
            .any(|d| d["dir"].as_str() == Some(&dir_b_str))
    );
    assert!(
        !st["alarms"]
            .as_array()
            .unwrap()
            .iter()
            .any(|a| a["kind"] == "session_ended")
    );

    scene.session_start("a", "sa2");
    for p in &files_b {
        assert!(!p.exists(), "SessionStart prune must remove {p:?}");
    }
    assert!(!wrong_fmt_orphan.exists() && !corrupt_orphan.exists());
    assert!(scene.state_file("a").is_file(), "live dir a must remain");

    fs::write(&corrupt_orphan, b"{bad2").unwrap();
    run_on_event(
        &scene,
        &format!(
            "{}\n",
            json!({"seq": 1, "kind": "main_advanced", "to": "abc"})
        ),
    );
    assert!(!corrupt_orphan.exists());
}

#[test]
fn deleted_worktree_is_pruned_and_never_raises_phantom_waiting_alarm() {
    let scene = Scene::new("deleted-wt", &["a", "b", "c"]);
    scene.agent(&scene.repo, &["install", "--json"]);
    scene.config("aigit-agent.alarmAfter", "0");

    scene.session_start("a", "sa");
    scene.session_start("b", "sb");
    scene.session_start("c", "sc");
    tell(&scene, "c", &["--key", "fix-c", "--todo", "--text", "修 c"]);

    let b_state_path = scene.state_file("b");
    let c_state_path = scene.state_file("c");
    let mut b_state: Value = serde_json::from_slice(&fs::read(&b_state_path).unwrap()).unwrap();
    b_state["inbox"]["stirred"] = json!(1);
    fs::write(&b_state_path, serde_json::to_vec(&b_state).unwrap()).unwrap();

    fs::remove_dir_all(scene.dir("b")).unwrap();
    fs::remove_dir_all(scene.dir("c")).unwrap();

    let before = scene.agent(&scene.repo, &["status", "--json"]);
    assert!(
        !before["dirs"]
            .as_array()
            .unwrap()
            .iter()
            .any(|d| d["dir"] == b_state["dir"])
    );
    assert!(before["alarms"].as_array().unwrap().is_empty());

    scene.edit("a", "sa", "f.txt", "one\nupdated\nthree\n");
    assert!(scene.stop("a", "sa", Some(0), false).is_null());
    scene.settle();
    scene.drain_plugins();
    wait_for("b and c pruned", || {
        !b_state_path.exists() && !c_state_path.exists()
    });
    assert!(!b_state_path.with_extension("lock").exists());
    assert!(!c_state_path.with_extension("lock").exists());
}

#[cfg(unix)]
#[test]
fn state_file_with_wake_secret_is_private_0600() {
    use std::os::unix::fs::PermissionsExt;

    let scene = Scene::new("state-0600", &["a"]);
    let payload = json!({
        "hook": "session-start",
        "dsh_event": "agent/created",
        "session_id": "sess-secret",
        "cwd": scene.dir("a"),
        "source": "startup",
        "aigit_wake": {"port": 45678, "token": "super-secret-token"}
    });
    assert!(
        scene
            .host_hook("dsh", "session-start", &payload)
            .status
            .success()
    );

    let mode = fs::metadata(scene.state_file("a"))
        .unwrap()
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(mode, 0o600, "DirState file must be 0600, got {mode:o}");

    scene.read_file("a", "sess-secret", "f.txt");
    let root = scene.git(&scene.dir("a"), &["rev-parse", "--show-toplevel"]);
    let key = aigit_agent::core::state::key(&root);
    let look_log = scene.data().join("agent/reads").join(format!("{key}.log"));
    let read_mode = fs::metadata(&look_log).unwrap().permissions().mode() & 0o777;
    assert_eq!(read_mode, 0o600, "looklog must be 0600, got {read_mode:o}");
}

#[test]
fn state_lock_refuses_non_notfound_io_error() {
    let scene = Scene::new("state-lock-io-err", &["a"]);
    let root = scene.git(&scene.dir("a"), &["rev-parse", "--show-toplevel"]);
    let path = scene.state_file("a");
    fs::create_dir_all(&path).unwrap();
    assert!(aigit_agent::core::state::lock(&scene.data(), &root).is_err());
    assert!(path.is_dir());
}

#[cfg(unix)]
#[test]
fn ask_git_symlink_normalizes_to_same_state_key() {
    use std::os::unix::fs::symlink;

    let scene = Scene::new("symlink-key", &["a"]);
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
        cmd.stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = cmd.spawn().unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(payload.to_string().as_bytes())
            .unwrap();
        let out = child.wait_with_output().unwrap();
        assert!(out.status.success(), "{out:?}");
    }
    let state_files: Vec<_> = fs::read_dir(scene.data().join("agent/dirs"))
        .unwrap()
        .flatten()
        .filter(|e| {
            let n = e.file_name().to_string_lossy().into_owned();
            n.ends_with(".json") && !n.ends_with(".seen.json")
        })
        .collect();
    assert_eq!(state_files.len(), 1, "{state_files:?}");
}

fn write_format10_fixture(path: &std::path::Path) {
    let mut st: Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
    st["format"] = json!(10);
    st["repo"]["recorded"] = json!("deadbeef");
    st["repo"]["main_conflict"] = json!({"paths": ["f.txt"], "count": 2, "since": 100});
    st["inbox"]["notes"] = json!([
        {
            "key": "main-conflict", "from": "aigit-agent", "todo": true,
            "paths": ["f.txt"], "owner": "", "text": "主干冲突",
            "since": 100, "said": 120, "keep": true, "blocked": 3
        },
        {
            "key": "peer:abcd12345678", "from": "aigit-agent", "todo": false,
            "paths": ["g.txt"], "due": ["g.txt"], "text": "legacy peer",
            "since": 100, "keep": true
        }
    ]);
    fs::write(path, serde_json::to_vec(&st).unwrap()).unwrap();
}

#[test]
fn format10_state_upgrades_to_current_preserving_conflict_alarm_and_legacy_peer() {
    let scene = Scene::new("fmt10-upgrade", &["a"]);
    let a = scene.dir("a");
    let start = json!({
        "hookEventName": "SessionStart", "conversationId": "ag-upg",
        "rootConversationId": "ag-upg", "cwd": a, "workspacePaths": [a],
    });
    assert!(
        scene
            .host_hook("agy", "SessionStart", &start)
            .status
            .success()
    );
    let state_path = scene.state_file("a");
    write_format10_fixture(&state_path);

    let status = scene.agent(&scene.repo, &["status", "--json"]);
    let alarms = status["alarms"].as_array().unwrap();
    assert!(
        !alarms.iter().any(|a| a["kind"] == "corrupt_state"),
        "{status}"
    );
    assert!(alarms.iter().any(|a| a["kind"] == "conflict"), "{status}");
    let dir_a = scene.agent_status("a");
    assert_eq!(dir_a["main_conflict"]["count"], 3, "{dir_a}");
    assert!(
        dir_a["held"]
            .as_array()
            .unwrap()
            .iter()
            .any(|h| h["key"] == "peer:abcd12345678"),
        "{dir_a}"
    );

    let pre = json!({
        "hookEventName": "PreInvocation", "conversationId": "ag-upg",
        "rootConversationId": "ag-upg", "cwd": a, "workspacePaths": [a], "invocationNum": 2,
    });
    let out = scene.host_hook("agy", "PreInvocation", &pre);
    assert!(out.status.success(), "{out:?}");
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stdout.contains("另一个工作目录（abcd1234）") && stdout.contains("`g.txt`"),
        "backfilled peer note must deliver cleanly: {stdout}"
    );
    let saved: Value = serde_json::from_slice(&fs::read(&state_path).unwrap()).unwrap();
    assert_eq!(saved["format"], aigit_agent::core::state::FORMAT);
    assert!(saved["repo"].get("recorded").is_none());
    assert_eq!(saved["repo"]["main_conflict"]["count"], 3);
    assert!(
        !saved["inbox"]["notes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|n| n["key"] == "main-conflict"),
        "{saved}"
    );
    let peer_note = saved["inbox"]["notes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|n| n["key"] == "peer:abcd12345678")
        .expect("kept peer note saved in format 11");
    assert_eq!(peer_note["peer"]["change"], "abcd12345678");
}
