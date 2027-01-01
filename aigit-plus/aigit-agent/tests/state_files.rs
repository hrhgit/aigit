//! State files (`<key>.json`), single read path, corruption/format checks,
//! `0600` privacy, locking, symlink key normalization, and `prune_missing`.

use crate::common;

use common::{Scene, tell, wait_for};
use serde_json::{Value, json};
use std::fs;
#[cfg(unix)]
use std::io::Write;
use std::process::{Command, Stdio};

fn status_text(scene: &Scene) -> String {
    let mut cmd = Command::new(aigit_test_kit::cargo_bin!("aigit-agent"));
    cmd.args(["status"]).current_dir(&scene.repo);
    scene.env(&mut cmd);
    let out = cmd.output().unwrap();
    assert!(out.status.success(), "{out:?}");
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn run_on_event(scene: &Scene, jsonl: &str) {
    let mut cmd = Command::new(aigit_test_kit::cargo_bin!("aigit-agent"));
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
fn bad_json_and_invalid_fields_report_corrupt_and_rebuild() {
    let scene = Scene::new("bad-json-corrupt", &["a"]);
    scene.session_start("a", "sa");
    scene.edit("a", "sa", "f.txt", "edited by main\n");

    let state_path = scene.state_file("a");
    let sidecar_path = state_path.with_extension("seen.json");
    assert!(sidecar_path.is_file());
    let raw_state: Value = serde_json::from_slice(&fs::read(&state_path).unwrap()).unwrap();
    assert!(raw_state["session"].get("writers").is_none());

    let dirs_home = scene.data().join("agent/dirs");
    // Truncated JSON (power cut) counts as corrupt and rebuilds cleanly.
    fs::write(&state_path, br#"{"format":12,"dir":"#).unwrap();

    let st = scene.agent(&scene.repo, &["status", "--json"]);
    let alarm = st["alarms"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["kind"] == "corrupt_state")
        .expect("truncated JSON must raise corrupt_state alarm");
    assert!(alarm["since"].as_u64().is_some_and(|t| t > 0), "{alarm}");
    assert!(status_text(&scene).contains("警报：1 个状态文件损坏"));

    // Next lock/hook rebuilds the corrupt state file to current FORMAT with recovered=true.
    fs::remove_file(&sidecar_path).unwrap();
    let dir_a = scene.git(&scene.dir("a"), &["rev-parse", "--show-toplevel"]);
    {
        let mut locked = aigit_agent::core::state::lock_light(&scene.data(), &dir_a).unwrap();
        assert!(locked.state.recovered, "corrupt state must rebuild");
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
    let scene = Scene::new("corrupt-clear", &["a", "b"]);
    scene.session_start("a", "sa");
    scene.session_start("b", "sb");

    let state_b = scene.state_file("b");
    let dir_b = scene.git(&scene.dir("b"), &["rev-parse", "--show-toplevel"]);
    fs::write(
        &state_b,
        format!(
            r#"{{"format":{},"dir":"{dir_b}","session":"not-an-object"}}"#,
            aigit_agent::core::state::FORMAT
        ),
    )
    .unwrap();

    let st = scene.agent(&scene.repo, &["status", "--json"]);
    let corrupt_alarm = st["alarms"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["kind"] == "corrupt_state")
        .cloned()
        .expect("invalid current-format schema must raise corrupt_state alarm");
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
            "--todo", "--key", "t1", "--path", "f.txt", "--to", "s1", "--text", "fix b",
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
    let unsupported_orphan = dirs_home.join("0000000000000003.json");
    let unsupported_bytes = br#"{"format":3,"dir":"/deleted/old"}"#.to_vec();
    let corrupt_orphan = dirs_home.join("0000000000000bad.json");
    fs::write(&unsupported_orphan, &unsupported_bytes).unwrap();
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
    assert!(!corrupt_orphan.exists());
    assert_eq!(
        fs::read(&unsupported_orphan).unwrap(),
        unsupported_bytes,
        "prune must preserve unsupported-format state files untouched"
    );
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
    assert_eq!(
        fs::read(&unsupported_orphan).unwrap(),
        unsupported_bytes,
        "on-event prune must preserve unsupported-format state files untouched"
    );
}

#[test]
fn deleted_worktree_is_pruned_and_never_raises_phantom_waiting_alarm() {
    let scene = Scene::new("deleted-wt", &["a", "b", "c"]);
    scene.agent(&scene.repo, &["install", "--json"]);
    scene.config("aigit-agent.alarmAfter", "0");

    scene.session_start("a", "sa");
    scene.session_start("b", "sb");
    scene.session_start("c", "sc");
    tell(
        &scene,
        "c",
        &["--key", "fix-c", "--todo", "--to", "s1", "--text", "修 c"],
    );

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
        "hook": "agent/created",
        "dsh_event": "agent/created",
        "session_id": "sess-secret",
        "cwd": scene.dir("a"),
        "source": "startup",
        "aigit_wake": {"port": 45678, "token": "super-secret-token"}
    });
    assert!(
        scene
            .host_hook("dsh", "agent/created", &payload)
            .status
            .success()
    );

    let mode = fs::metadata(scene.state_file("a"))
        .unwrap()
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(mode, 0o600, "DirState file must be 0600, got {mode:o}");

    scene.session_start("a", "claude-read");
    scene.read_file("a", "claude-read", "f.txt");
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
        let mut cmd = Command::new(crate::common::claude_bin());
        cmd.args(["hook", "SessionStart"]);
        scene.env(&mut cmd);
        if force_ask_git {
            cmd.env("GIT_CONFIG_COUNT", "1")
                .env("GIT_CONFIG_KEY_0", "aigit.test")
                .env("GIT_CONFIG_VALUE_0", "yes");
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

fn write_legacy_format_fixture(path: &std::path::Path, format: u32) -> Vec<u8> {
    let mut st: Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
    st["format"] = json!(format);
    st["repo"]["recorded"] = json!("deadbeef");
    st["repo"]["main_conflict"] = json!({"paths": ["f.txt"], "count": 2, "since": 100});
    if format == 9 {
        st["inbox"]["reverted_seen"] = json!(["reverted:l1"]);
        st["inbox"]
            .as_object_mut()
            .unwrap()
            .remove("reverted_total");
        st["inbox"]["notes"] = json!([
            {
                "key": "catch-up-blocked", "from": "aigit-agent", "todo": false,
                "paths": ["f.txt"], "text": "legacy catch-up-blocked"
            },
            {
                "key": "reverted:l2", "from": "aigit-agent", "todo": true,
                "paths": ["f.txt"], "due": ["f.txt"], "text": "legacy reverted",
                "since": 100, "keep": true
            }
        ]);
    } else {
        st["inbox"]["notes"] = json!([
            {
                "key": "main-conflict", "from": "aigit-agent", "todo": true,
                "paths": ["f.txt"], "text": "主干冲突",
                "since": 100, "said": 120, "keep": true, "blocked": 3
            },
            {
                "key": "peer:abcd12345678", "from": "aigit-agent", "todo": false,
                "paths": ["g.txt"], "due": ["g.txt"], "text": "legacy peer",
                "since": 100, "keep": true
            }
        ]);
    }
    let bytes = serde_json::to_vec(&st).unwrap();
    fs::write(path, &bytes).unwrap();
    bytes
}

#[test]
fn unsupported_states_are_rejected_and_preserved_without_auto_clear() {
    let fmt_cur = aigit_agent::core::state::FORMAT;
    for legacy_fmt in [9u32, 10, fmt_cur - 1, fmt_cur + 1] {
        let scene = Scene::new(&format!("reject-fmt-{legacy_fmt}"), &["a", "b"]);
        let a = scene.dir("a");
        scene.session_start("a", "ag-old");
        scene.read_file("a", "ag-old", "f.txt");
        scene.edit("a", "ag-old", "f.txt", "edited before legacy fixture\n");
        scene.session_start("b", "sb");

        let state_path = scene.state_file("a");
        let sidecar_path = state_path.with_extension("seen.json");
        let root_a = scene.git(&a, &["rev-parse", "--show-toplevel"]);
        let key_a = aigit_agent::core::state::key(&root_a);
        let look_log = scene
            .data()
            .join("agent/reads")
            .join(format!("{key_a}.log"));
        assert!(sidecar_path.is_file());
        assert!(look_log.is_file());

        let orig_state = write_legacy_format_fixture(&state_path, legacy_fmt);
        let orig_sidecar = fs::read(&sidecar_path).unwrap();
        let orig_log = fs::read(&look_log).unwrap();

        // `status` raises `unsupported_format` (never `corrupt_state`), and mentions preservation.
        let status = scene.agent(&scene.repo, &["status", "--json"]);
        let alarms = status["alarms"].as_array().unwrap();
        assert!(
            !alarms.iter().any(|al| al["kind"] == "corrupt_state"),
            "format {legacy_fmt} must not be reported as corrupt_state: {status}"
        );
        let alarm = alarms
            .iter()
            .find(|al| al["kind"] == "unsupported_format")
            .expect("unsupported format must raise unsupported_format alarm");
        assert!(alarm["since"].as_u64().is_some_and(|t| t > 0), "{alarm}");
        let alarm_text = alarm["text"].as_str().unwrap_or("");
        assert_eq!(alarm["dirs"], json!([root_a]));
        assert_eq!(alarm["repair"], "install");
        assert!(alarm_text.contains("仍会尝试记版本") && alarm_text.contains("setup --repair"));
        assert!(
            alarm_text.contains(&legacy_fmt.to_string())
                && alarm_text.contains(&fmt_cur.to_string())
                && alarm_text.contains("已保留原文件"),
            "{alarm}"
        );
        let text_out = status_text(&scene);
        assert!(
            text_out.contains("格式不受支持") && text_out.contains("已保留原文件"),
            "{text_out}"
        );

        // `tell` fails explicitly and preserves state + sidecars untouched.
        let tell_out = scene.agent(
            &a,
            &[
                "tell",
                "--key",
                "k1",
                "--todo",
                "--to",
                "s1",
                "--text",
                "must fail",
            ],
        );
        assert_eq!(tell_out["ok"], false, "{tell_out}");
        let tell_msg = tell_out["message"].as_str().unwrap_or("");
        assert!(
            tell_msg.contains(&legacy_fmt.to_string())
                && tell_msg.contains(&fmt_cur.to_string())
                && tell_msg.contains("已保留原文件"),
            "{tell_out}"
        );

        // Hook on worktree `a` logs explicit error to stderr and emits no migrated delivery.
        let mut pre = common::base(&a, "ag-old", "UserPromptSubmit");
        pre["prompt"] = json!("continue");
        let out = scene.hook_raw(&pre);
        assert!(!out.status.success(), "{out:?}");
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            stderr.contains(&legacy_fmt.to_string())
                && stderr.contains(&fmt_cur.to_string())
                && stderr.contains("已保留原文件"),
            "hook stderr must explicitly reject format {legacy_fmt}: {stderr}"
        );
        assert!(
            !String::from_utf8_lossy(&out.stdout).contains("abcd1234"),
            "must not migrate legacy peer note: {:?}",
            String::from_utf8_lossy(&out.stdout)
        );

        // Sibling `SessionStart` prune and `on-event` must NOT delete or overwrite `a`'s files.
        scene.session_start("b", "sb2");
        run_on_event(
            &scene,
            &format!(
                "{}\n",
                json!({"seq": 1, "kind": "main_advanced", "to": "abc"})
            ),
        );
        assert_eq!(
            fs::read(&state_path).unwrap(),
            orig_state,
            "format {legacy_fmt} state file must be preserved byte-for-byte"
        );
        assert_eq!(
            fs::read(&sidecar_path).unwrap(),
            orig_sidecar,
            "sidecar for format {legacy_fmt} must be preserved byte-for-byte"
        );
        assert_eq!(
            fs::read(&look_log).unwrap(),
            orig_log,
            "looklog for format {legacy_fmt} must be preserved byte-for-byte"
        );

        // Alarm remains until user handles the unsupported-format file.
        let st_after = scene.agent(&scene.repo, &["status", "--json"]);
        assert!(
            st_after["alarms"]
                .as_array()
                .unwrap()
                .iter()
                .any(|al| al["kind"] == "unsupported_format"),
            "unsupported_format alarm must stay until resolved: {st_after}"
        );

        // Only explicit repair can retire these files. Recheck all three and the next real write.
        let sibling = fs::read(scene.state_file("b")).unwrap();
        let repaired = scene.agent(&a, &["install", "--repair", "--json"]);
        assert_eq!(repaired["ok"], true, "{repaired}");
        assert_eq!(repaired["changed"], true);
        let preserved = std::path::Path::new(repaired["preserved"][0].as_str().unwrap());
        for (path, original) in [
            (&state_path, orig_state),
            (&sidecar_path, orig_sidecar),
            (&look_log, orig_log),
        ] {
            assert!(!path.exists());
            assert_eq!(
                fs::read(preserved.join(path.file_name().unwrap())).unwrap(),
                original
            );
        }
        assert_eq!(fs::read(scene.state_file("b")).unwrap(), sibling);
        assert_eq!(
            scene.agent(&a, &["install", "--repair", "--json"])["preserved"],
            json!([])
        );
        scene.session_start("a", "new");
        scene.edit("a", "new", "f.txt", "after repair\n");
        assert_eq!(scene.state("a")["format"], fmt_cur);
        scene.stop("a", "new", None, false);
        wait_for("first landing after repair", || {
            scene.on_main("f.txt").as_deref() == Some("after repair\n")
        });
    }
}
