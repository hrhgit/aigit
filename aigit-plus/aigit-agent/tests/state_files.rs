//! State files, sidecar `<key>.seen.json`, readlog `reads/<key>.log`, single
//! read path, corruption rules, `prune_missing` cleanup, and `is_attach` error
//! propagation (consolidating migrated Round 8/9 state & sidecar tests).

mod common;

use common::{Scene, Sub};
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
fn wrong_format_and_bad_json_both_report_corrupt_and_rebuild_on_lock() {
    let scene = Scene::new("wrong-fmt-corrupt", &["a"]);
    scene.session_start("a", "sa");
    scene.edit("a", "sa", "f.txt", "edited by main\n");

    let state_path = scene.state_file("a");
    let sidecar_path = state_path.with_extension("seen.json");
    assert!(
        sidecar_path.is_file(),
        "sidecar expected at {sidecar_path:?}"
    );
    let raw_state: Value = serde_json::from_slice(&fs::read(&state_path).unwrap()).unwrap();
    assert!(raw_state["session"].get("writers").is_none());

    // Wrong formats 3/4/5/6 count as corrupt in `status` JSON (with `since`) and text.
    let dirs_home = scene.data().join("agent/dirs");
    for fmt in [3u32, 4, 5, 6] {
        let p = dirs_home.join(format!("legacy000000000{fmt}.json"));
        fs::write(
            &p,
            format!(r#"{{"format":{fmt},"dir":"/nonexistent/{fmt}"}}"#),
        )
        .unwrap();
    }
    let st = scene.agent(&scene.repo, &["status", "--json"]);
    let alarm = st["alarms"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["kind"] == "corrupt_state")
        .expect("wrong formats must trigger corrupt_state alarm");
    assert!(alarm["since"].as_u64().is_some_and(|t| t > 0), "{alarm}");
    assert!(
        status_text(&scene).contains("警报：4 个状态文件损坏"),
        "wrong formats must print corrupt alarm in status text: {}",
        status_text(&scene)
    );

    // Format 5 on a live directory rebuilds cleanly on next lock/hook.
    fs::remove_file(&sidecar_path).unwrap();
    let mut legacy = raw_state;
    legacy["format"] = json!(5);
    fs::write(&state_path, serde_json::to_vec(&legacy).unwrap()).unwrap();
    let dir_a = scene.git(&scene.dir("a"), &["rev-parse", "--show-toplevel"]);
    {
        let mut locked = aigit_agent::core::state::lock_light(&scene.data(), &dir_a).unwrap();
        assert!(locked.state.recovered, "legacy format 5 must rebuild");
        locked.save(true).unwrap();
    }
    let rebuilt: Value = serde_json::from_slice(&fs::read(&state_path).unwrap()).unwrap();
    assert_eq!(rebuilt["format"], aigit_agent::core::state::FORMAT);

    // Unparseable JSON also increments `corrupt_state` in BOTH JSON and text output.
    fs::write(dirs_home.join("deadbeef00000000.json"), b"{corrupt json").unwrap();
    let st = scene.agent(&scene.repo, &["status", "--json"]);
    let alarm2 = st["alarms"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["kind"] == "corrupt_state")
        .expect("corrupt file must surface corrupt_state alarm");
    assert!(alarm2["since"].as_u64().is_some_and(|t| t > 0), "{alarm2}");
    let txt = status_text(&scene);
    assert!(
        txt.contains("警报：5 个状态文件损坏"),
        "status text must display top-level corrupt_state alarm: {txt}"
    );
}

#[test]
fn deleted_dir_is_omitted_from_status_and_pruned_on_session_start_and_on_event() {
    let scene = Scene::new("prune-deleted-dir", &["a", "b"]);
    scene.session_start("a", "sa");
    scene.session_start("b", "sb");
    scene.read_file("b", "sb", "f.txt");
    scene.edit("b", "sb", "f.txt", "unlanded in b\n");
    scene.agent(
        &scene.dir("b"),
        &[
            "tell", "--todo", "--key", "t1", "--path", "f.txt", "--text", "fix b",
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
        dirs_home.join(format!("{key_b}.hold")),
        dirs_home.join(format!("{key_b}.stale.tmp")),
        reads_home.join(format!("{key_b}.log")),
    ];
    for extra in &files_b[1..] {
        fs::create_dir_all(extra.parent().unwrap()).unwrap();
        fs::write(extra, b"residue").unwrap();
    }
    let old_orphan = dirs_home.join("0000000000000003.json");
    let corrupt_orphan = dirs_home.join("0000000000000bad.json");
    let legacy_hold = dirs_home.join("0000000000000old.hold");
    fs::write(&old_orphan, r#"{"format":3,"dir":"/deleted/old"}"#).unwrap();
    fs::write(&corrupt_orphan, b"{bad").unwrap();
    fs::write(&legacy_hold, b"legacy").unwrap();

    // Remove worktree `b` from disk (leaving aigit's dir registration untouched).
    fs::remove_dir_all(scene.dir("b")).unwrap();

    // Status omits deleted dir `b` and does NOT report `session_ended` for it.
    let st = scene.agent(&scene.repo, &["status", "--json"]);
    let dir_b_str = scene.dir("b").to_string_lossy().into_owned();
    assert!(
        !st["dirs"]
            .as_array()
            .unwrap()
            .iter()
            .any(|d| d["dir"].as_str() == Some(&dir_b_str)),
        "deleted dir must be omitted from status: {st}"
    );
    assert!(
        !st["alarms"]
            .as_array()
            .unwrap()
            .iter()
            .any(|a| a["kind"] == "session_ended"),
        "deleted dir must not emit session_ended alarm: {st}"
    );

    // Without `on-event` installed, SessionStart in `a` prunes all files of `b`,
    // corrupt/old orphans, and legacy `*.hold`, while keeping live dir `a`.
    scene.session_start("a", "sa2");
    for p in &files_b {
        assert!(!p.exists(), "SessionStart prune must remove {p:?}");
    }
    assert!(!old_orphan.exists() && !corrupt_orphan.exists() && !legacy_hold.exists());
    assert!(scene.state_file("a").is_file(), "live dir a must remain");

    // `on-event` also runs `prune_missing`.
    fs::write(&legacy_hold, b"legacy2").unwrap();
    fs::write(&corrupt_orphan, b"{bad2").unwrap();
    run_on_event(
        &scene,
        &format!(
            "{}\n",
            json!({"seq": 1, "kind": "main_advanced", "to": "abc"})
        ),
    );
    assert!(!legacy_hold.exists() && !corrupt_orphan.exists());
}

#[test]
fn readlog_carries_session_gen_and_resets_with_sidecar_on_same_id_restart() {
    let scene = Scene::new("readlog-session-gen", &["a"]);
    scene.session_start("a", "s1");
    scene.read_file("a", "s1", "f.txt");

    let key = scene
        .state_file("a")
        .file_stem()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    let log_path = scene.data().join("agent/reads").join(format!("{key}.log"));
    let first_log = fs::read_to_string(&log_path).unwrap();
    let gen1 = scene.state("a")["session"]["session_gen"].as_u64().unwrap();
    assert!(
        first_log.starts_with(&format!("#session {gen1} s1\n")),
        "readlog header must record session_gen: {first_log:?}"
    );

    // End and restart the exact same session id `s1`: generation bumps and old reads clear.
    scene.session_end("a", "s1");
    scene.session_start("a", "s1");
    scene.read_file("a", "s1", "g.txt");
    let gen2 = scene.state("a")["session"]["session_gen"].as_u64().unwrap();
    assert!(gen2 > gen1, "same-id restart must advance session_gen");
    let second_log = fs::read_to_string(&log_path).unwrap();
    assert!(
        second_log.starts_with(&format!("#session {gen2} s1\n")),
        "new readlog must carry bumped generation {gen2}: {second_log:?}"
    );
    assert!(
        !second_log.contains("f.txt") && second_log.contains("g.txt"),
        "old generation reads must be cleared: {second_log:?}"
    );
}

#[test]
fn is_attach_propagates_sidecar_io_error_instead_of_swallowing() {
    let scene = Scene::new("is-attach-err", &["a"]);
    let sub1 = Sub {
        id: "sub1",
        parent: None,
    };
    scene.sub_edit("a", "s-ext", sub1, "f.txt", "sub edit\n");
    assert!(scene.state("a")["session"]["id"].is_null());

    // Replace sidecar with a directory so `ensure_seen_loaded` returns EISDIR.
    let sidecar = scene.state_file("a").with_extension("seen.json");
    let _ = fs::remove_file(&sidecar);
    fs::create_dir_all(&sidecar).unwrap();

    // Main-agent mid-session hook (`is_attach`) must fail loudly and keep state untouched.
    let payload = common::post_tool(
        &scene.dir("a"),
        "s-main",
        "Bash",
        json!({"command": "true"}),
    );
    let out = scene.hook_raw(&payload);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        !stderr.trim().is_empty(),
        "is_attach must report sidecar IO error to stderr"
    );
    assert!(
        scene.state("a")["session"]["id"].is_null(),
        "is_attach must not overwrite session.id after sidecar IO failure"
    );
    let _ = fs::remove_dir_all(&sidecar);
}

#[cfg(unix)]
#[test]
fn l06_ask_git_symlink_normalizes_to_same_state_key() {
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
        "symlinked worktree must map to one key: {state_files:?}"
    );
}

#[test]
fn s18_stale_sidecar_from_prior_session_does_not_pollute_new_session() {
    let scene = Scene::new("s18-sidecar-gen", &["a"]);
    let dir = scene.dir("a");
    scene.session_start("a", "s1");
    scene.sub_edit(
        "a",
        "s1",
        Sub {
            id: "sub1",
            parent: None,
        },
        "f.txt",
        "from sub1\n",
    );

    let state_path = scene.state_file("a");
    let sidecar_path = state_path.with_extension("seen.json");
    let s1_sidecar = fs::read(&sidecar_path).expect("s1 sidecar exists");

    // Put s1's sidecar back after switching to s2: s2 must ignore stale generation.
    scene.session_start("a", "s2");
    fs::write(&sidecar_path, &s1_sidecar).unwrap();
    let told = scene.agent(
        &dir,
        &[
            "tell",
            "--key",
            "k2",
            "--todo",
            "--path",
            "f.txt",
            "--text",
            "fix f in s2",
        ],
    );
    assert_eq!(told["ok"], true, "{told}");
    let k2 = scene.agent_status("a")["held"]
        .as_array()
        .unwrap()
        .iter()
        .find(|w| w["key"] == "k2")
        .cloned()
        .expect("k2 held");
    assert_ne!(
        k2["owner"].as_str(),
        Some("sub1"),
        "stale sidecar leaked sub1: {k2}"
    );

    // Same-id session restart also rejects older generation sidecar.
    scene.edit("a", "s2", "g.txt", "v1\n");
    let s2_old = fs::read(&sidecar_path).expect("s2 sidecar exists");
    let dir_a = scene.git(&dir, &["rev-parse", "--show-toplevel"]);
    {
        let mut locked = aigit_agent::core::state::lock(&scene.data(), &dir_a).unwrap();
        locked.state.close_session();
        locked.save(true).unwrap();
    }
    scene.session_start("a", "s2");
    fs::write(&sidecar_path, &s2_old).unwrap();
    let locked = aigit_agent::core::state::lock(&scene.data(), &dir_a).unwrap();
    assert!(locked.state.session.writers.is_empty());
}

#[test]
fn s18_failed_sidecar_removal_aborts_main_state_write() {
    let scene = Scene::new("s18-remove-err", &["a"]);
    let dir = scene.dir("a");
    scene.session_start("a", "s1");
    scene.edit("a", "s1", "g.txt", "v1\n");

    let state_path = scene.state_file("a");
    let sidecar_path = state_path.with_extension("seen.json");
    let dir_a = scene.git(&dir, &["rev-parse", "--show-toplevel"]);
    let before_main = fs::read(&state_path).unwrap();
    let _ = fs::remove_file(&sidecar_path);
    fs::create_dir_all(&sidecar_path).unwrap();
    {
        let mut locked = aigit_agent::core::state::lock_light(&scene.data(), &dir_a).unwrap();
        locked.state.switch_session("s2".into());
        assert!(
            locked.save(true).is_err(),
            "failed sidecar removal must abort save"
        );
    }
    assert_eq!(fs::read(&state_path).unwrap(), before_main);
    fs::remove_dir_all(&sidecar_path).unwrap();
}

#[test]
fn s19_recovered_state_ignores_orphan_sidecar_and_switch_session_ends_subagents() {
    let scene = Scene::new("s19-orphan-sidecar", &["a"]);
    let dir = scene.dir("a");
    scene.session_start("a", "s1");
    scene.sub_edit(
        "a",
        "s1",
        Sub {
            id: "sub1",
            parent: None,
        },
        "f.txt",
        "sub1 edit\n",
    );

    let state_path = scene.state_file("a");
    let sidecar_path = state_path.with_extension("seen.json");
    assert!(sidecar_path.is_file());
    fs::write(&state_path, br#"{"format":5,"dir":"#).unwrap();

    let told = scene.agent(
        &dir,
        &[
            "tell", "--key", "k1", "--todo", "--path", "f.txt", "--text", "fix f",
        ],
    );
    assert_eq!(told["ok"], true, "{told}");
    let st = scene.agent_status("a");
    assert_eq!(st["recovered"], true, "{st}");
    assert!(st["held"][0]["owner"].is_null());
    assert!(!sidecar_path.exists());

    // Standalone subagent (session.id == None) todo transfers to MAIN on switch_session.
    let scene2 = Scene::new("s19-switch-sub", &["a"]);
    scene2.sub_edit(
        "a",
        "s-ext",
        Sub {
            id: "sub-orphan",
            parent: None,
        },
        "f.txt",
        "standalone edit\n",
    );
    scene2.agent(
        &scene2.dir("a"),
        &[
            "tell",
            "--key",
            "k-sub",
            "--todo",
            "--path",
            "f.txt",
            "--text",
            "must reach s2",
        ],
    );
    assert_eq!(scene2.agent_status("a")["held"][0]["owner"], "sub-orphan");
    scene2.session_start("a", "s2");
    assert_eq!(scene2.agent_status("a")["held"][0]["owner"], "");
}

#[test]
fn s20_sidecar_load_propagates_io_error_and_recovers_corrupt_json() {
    let scene = Scene::new("s20-corrupt-sidecar", &["a"]);
    scene.session_start("a", "s1");
    scene.edit("a", "s1", "f.txt", "v1\n");
    let sidecar = scene.state_file("a").with_extension("seen.json");
    fs::write(&sidecar, b"{broken json").unwrap();
    scene.read("a", "s1");
    assert_eq!(scene.agent_status("a")["recovered"], true);

    let scene2 = Scene::new("s20-eisdir-sidecar", &["a"]);
    scene2.session_start("a", "s1");
    scene2.edit("a", "s1", "f.txt", "v1\n");
    let sidecar2 = scene2.state_file("a").with_extension("seen.json");
    fs::remove_file(&sidecar2).unwrap();
    fs::create_dir_all(&sidecar2).unwrap();

    let dir_a = scene2.git(&scene2.dir("a"), &["rev-parse", "--show-toplevel"]);
    assert!(aigit_agent::core::state::lock(&scene2.data(), &dir_a).is_err());
    let told = scene2.agent(
        &scene2.dir("a"),
        &[
            "tell", "--key", "k", "--todo", "--path", "f.txt", "--text", "hi",
        ],
    );
    assert_eq!(
        told["ok"], false,
        "tell must fail loudly on sidecar IO error: {told}"
    );
    assert!(sidecar2.is_dir());
}

#[test]
fn l10_single_file_read_does_not_rewrite_sidecar_and_save_clears_dirty() {
    let scene = Scene::new("l10-single-lru", &["a"]);
    scene.session_start("a", "s1");
    scene.read_file("a", "s1", "f.txt");

    let dir_a = scene.git(&scene.dir("a"), &["rev-parse", "--show-toplevel"]);
    let mut locked = aigit_agent::core::state::lock(&scene.data(), &dir_a).unwrap();
    assert!(!locked.state.session.seen_dirty);
    let head = locked.state.repo.head.clone().unwrap();
    locked.state.note_seen("", &head, &["f.txt".to_string()]);
    assert!(!locked.state.session.seen_dirty);
    locked.state.note_seen("", &head, &["g.txt".to_string()]);
    assert!(locked.state.session.seen_dirty);
    locked.save(false).unwrap();
    assert!(!locked.state.session.seen_dirty);
}

#[test]
fn standalone_subagent_readlog_tracks_agent_identity_and_resets_across_agents() {
    let scene = Scene::new("readlog-subagent-id", &["a"]);
    let a = scene.dir("a");

    let read_as = |sub_id: &str, file: &str| {
        let mut ev = common::post_tool(&a, "s-root", "Read", json!({"file_path": a.join(file)}));
        ev["agent_id"] = json!(sub_id);
        ev["tool_response"] = json!({"ok": true});
        scene.hook(&ev);
    };

    read_as("sub-a", "f.txt");
    assert_eq!(scene.agent_status("a")["read"], json!(["f.txt"]));

    // Different standalone subagent in the same worktree starts a fresh looklog.
    read_as("sub-b", "g.txt");
    assert_eq!(
        scene.agent_status("a")["read"],
        json!(["g.txt"]),
        "switching standalone subagent must reset readlog"
    );

    // Mid-session main-agent attach retags the existing subagent readlog cleanly.
    let ev_main = common::post_tool(&a, "s-main", "Bash", json!({"command": "true"}));
    scene.hook(&ev_main);
    assert_eq!(
        scene.agent_status("a")["read"],
        json!(["g.txt"]),
        "is_attach must preserve reads after retagging from agent:sub-b to s-main"
    );
}

#[test]
fn wrong_format_counts_as_corrupt_has_since_and_clears_for_inactive_worktrees_on_next_hook() {
    let scene = Scene::new("corrupt-wrong-fmt-clear", &["a", "b"]);
    scene.session_start("a", "sa");
    scene.session_start("b", "sb");

    // Corrupt inactive live worktree `b` with an old format (format 3, like /srv/aigit).
    let state_b = scene.state_file("b");
    let dir_b = scene.git(&scene.dir("b"), &["rev-parse", "--show-toplevel"]);
    fs::write(&state_b, format!(r#"{{"format":3,"dir":"{dir_b}"}}"#)).unwrap();

    let st = scene.agent(&scene.repo, &["status", "--json"]);
    let corrupt_alarm = st["alarms"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["kind"] == "corrupt_state")
        .cloned()
        .expect("wrong-format file must raise corrupt_state alarm");
    assert!(
        corrupt_alarm["since"].as_u64().is_some_and(|t| t > 0),
        "corrupt_state alarm must include non-zero since: {corrupt_alarm}"
    );
    assert!(
        status_text(&scene).contains("警报：1 个状态文件损坏"),
        "status text must display corrupt_state alarm"
    );

    // Next SessionStart hook in active worktree `a` must clean up `b`'s corrupt file
    // so `corrupt_state` actually clears instead of lingering forever.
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

    // Also verify `on-event` clears a corrupt file in an inactive worktree.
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
