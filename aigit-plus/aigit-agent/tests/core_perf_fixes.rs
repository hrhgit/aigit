//! Regression tests for Round 6 performance and high-directory-count fixes:
//! - M-01: `on-event` skips `wake::ring` for idle 0-todo directories
//! - M-10: bounded finished `keep` words, LRU (not alphabetical) eviction of `seen`/`writers`,
//!   and `seen` sidecar keeping `<key>.json` small
//! - M-14: single-directory lock/save failure in `on-event` does not abort healthy dirs
//! - M-21: hot-path hooks run 0 `git config` when unconfigured (while honoring configured keys)
//! - M-22: settled `TurnEnd` uses `aigit queue wait` and reuses returned entry without redundant
//!   `request entry` / `request events` subprocesses

mod common;

#[cfg(unix)]
use common::bin_dir;
use common::{Scene, base, post_tool};
use serde_json::{Value, json};
use std::fs;
use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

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

fn git_trace_commands(scene: &Scene, name: &str, hook_name: &str, payload: &Value) -> Vec<String> {
    let trace = scene.root.join(format!("trace-{name}"));
    let _ = fs::remove_dir_all(&trace);
    fs::create_dir_all(&trace).unwrap();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_aigit-agent"));
    cmd.args(["hook", "claude", hook_name])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    scene.env(&mut cmd);
    cmd.env("GIT_TRACE2_EVENT", &trace);
    let mut child = cmd.spawn().unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(payload.to_string().as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success(), "{out:?}");
    let mut gits = Vec::new();
    for entry in fs::read_dir(&trace).unwrap().flatten() {
        for line in fs::read_to_string(entry.path()).unwrap_or_default().lines() {
            let Ok(event) = serde_json::from_str::<Value>(line) else {
                continue;
            };
            if event["event"] != "start" {
                continue;
            }
            let Some(argv) = event["argv"].as_array() else {
                continue;
            };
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

/// M-01: `on-event` receiving `main_advanced` with idle 0-todo directories
/// must NOT invoke `wake::ring` or spawn `aigit` subprocesses for them.
#[cfg(unix)]
#[test]
fn m01_on_event_main_advanced_skips_wake_for_idle_zero_todo_dirs() {
    let scene = Scene::new("m01-idle-zero-todo", &["w0", "w1", "w2", "w3", "w4"]);
    for (i, name) in ["w0", "w1", "w2", "w3", "w4"].iter().enumerate() {
        let dir = scene.dir(name);
        let sess = format!("s{i}");
        let start = json!({
            "hookEventName": "SessionStart",
            "conversationId": sess,
            "rootConversationId": sess,
            "cwd": dir,
            "workspacePaths": [dir],
        });
        assert!(
            scene
                .host_hook("agy", "SessionStart", &start)
                .status
                .success()
        );
        let stop = json!({
            "hookEventName": "Stop",
            "conversationId": sess,
            "rootConversationId": sess,
            "cwd": dir,
            "workspacePaths": [dir],
            "terminationReason": "NO_TOOL_CALL",
            "fullyIdle": true,
            "error": "",
            "continuationActive": false,
        });
        assert!(scene.host_hook("agy", "Stop", &stop).status.success());
    }

    let log_file = scene.root.join("m01-aigit.log");
    let wrapper = make_aigit_logger(&scene.root, &log_file);
    let ev = json!({"seq": 500, "kind": "main_advanced", "data": {"to": "1".repeat(40)}});
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_aigit-agent"));
    cmd.arg("on-event")
        .current_dir(scene.repo.join(".git"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    scene.env(&mut cmd);
    cmd.env("AIGIT_DIR", scene.data())
        .env("AIGIT_EXE", &wrapper);
    let mut child = cmd.spawn().unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(format!("{ev}\n").as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success(), "{out:?}");

    let logged = fs::read_to_string(&log_file).unwrap_or_default();
    assert!(
        logged.trim().is_empty(),
        "M-01: idle 0-todo dirs must spawn 0 aigit calls on main_advanced, got:\n{logged}"
    );
    for name in ["w0", "w1", "w2", "w3", "w4"] {
        let st = scene.state(name);
        assert_eq!(st["repo"]["main"].as_str(), Some("1".repeat(40).as_str()));
        assert!(st["inbox"]["stirred"].is_u64(), "{name}: {st}");
    }
}

/// M-10: finished `keep=true` words are bounded (unfinished words kept), and
/// large `seen` maps move out of `<key>.json` into a sidecar without breaking
/// caught-up warnings.
#[test]
fn m10_finished_words_are_bounded_and_seen_stays_out_of_state_json() {
    let scene = Scene::new("m10-bounds", &["a", "b", "c"]);
    scene.session_start("a", "sa");
    // Unfinished todo must never be evicted by finished notes.
    scene.agent(
        &scene.dir("a"),
        &[
            "tell",
            "--key",
            "keep-todo",
            "--todo",
            "--text",
            "important todo",
        ],
    );
    scene.session_end("a", "sa");

    // Seed 265 distinct finished keep=true words and add 5 more via real `tell` -> capped at 256.
    let st_path = scene.state_file("a");
    let mut raw_st: Value = serde_json::from_slice(&fs::read(&st_path).unwrap()).unwrap();
    let words_arr = raw_st["inbox"]["words"].as_array_mut().unwrap();
    for i in 0..265 {
        words_arr.push(json!({
            "key": format!("seed-{i}"),
            "from": "tell",
            "todo": false,
            "paths": ["f.txt"],
            "text": format!("note {i}"),
            "since": 100 + i,
            "told": ["f.txt"],
            "said": 100 + i,
            "keep": true,
        }));
    }
    fs::write(&st_path, serde_json::to_vec(&raw_st).unwrap()).unwrap();
    for i in 0..5 {
        let key = format!("done-{i}");
        let msg = format!("note {i}");
        let res = scene.agent(
            &scene.dir("a"),
            &["tell", "--key", &key, "--path", "f.txt", "--text", &msg],
        );
        assert_eq!(res["ok"], true, "{res}");
    }
    let st = scene.state("a");
    let words = st["inbox"]["words"].as_array().unwrap();
    assert!(
        words.len() <= 257,
        "M-10: finished keep=true words must be capped (got {})",
        words.len()
    );
    assert!(
        words.iter().any(|w| w["key"] == "keep-todo"),
        "M-10: unfinished todo must never be evicted"
    );

    // Sidecar `seen`: reading files in `b` must NOT store `seen` inside `<key>.json`,
    // yet caught-up warnings after `c` lands `g.txt` must still fire!
    scene.session_start("b", "sb");
    scene.read_file("b", "sb", "g.txt");
    let st_b = scene.state("b");
    assert!(
        st_b["session"].get("seen").is_none(),
        "M-10: seen should live in sidecar, not bloat <key>.json: {st_b}"
    );
    scene.session_start("c", "sc");
    scene.edit("c", "sc", "g.txt", "from c for sidecar test\n");
    assert!(scene.stop("c", "sc", Some(0), false).is_null());
    common::wait_for("b caught up", || {
        fs::read_to_string(scene.dir("b").join("g.txt"))
            .ok()
            .as_deref()
            == Some("from c for sidecar test\n")
    });
    let said = Scene::said(&scene.edit("b", "sb", "g.txt", "b overwrote without reading\n"));
    assert!(
        said.contains("刚被主干的新内容改过"),
        "M-10: sidecar seen must preserve caught-up warning: {said}"
    );
}

/// M-14: a single directory whose lock fails in `on-event` must NOT abort the
/// batch or block healthy sibling directories from receiving updates.
#[test]
fn m14_on_event_isolates_single_dir_lock_failure_from_healthy_siblings() {
    let scene = Scene::new("m14-isolate", &["a", "b"]);
    scene.session_start("a", "sa");
    scene.session_start("b", "sb");

    // Break `a`'s lock file by replacing `<key_a>.lock` with a directory.
    let lock_a = scene.state_file("a").with_extension("lock");
    let _ = fs::remove_file(&lock_a);
    fs::create_dir_all(&lock_a).unwrap();

    let new_main = "2".repeat(40);
    let ev = json!({"seq": 600, "kind": "main_advanced", "data": {"to": new_main}});
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_aigit-agent"));
    cmd.arg("on-event")
        .current_dir(scene.repo.join(".git"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    scene.env(&mut cmd);
    cmd.env("AIGIT_DIR", scene.data());
    let mut child = cmd.spawn().unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(format!("{ev}\n").as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(
        out.status.success(),
        "M-14: partial failure must not force whole-repo backoff: {out:?}"
    );
    assert!(
        !String::from_utf8_lossy(&out.stderr).trim().is_empty(),
        "M-14: failed dir must still report error to stderr"
    );
    let st_b = scene.state("b");
    assert_eq!(
        st_b["repo"]["main"].as_str(),
        Some(new_main.as_str()),
        "M-14: healthy sibling dir `b` must still be updated: {st_b}"
    );
    assert!(st_b["inbox"]["stirred"].is_u64(), "{st_b}");
}

/// M-21: hot-path hooks spawn 0 `git config` subprocesses once `config-cache.json`
/// is warm, while invalidating immediately when `aigit-agent.*` config changes.
#[test]
fn m21_hot_path_spawns_zero_git_config_when_unconfigured() {
    if std::env::var_os("AIGIT_NO_LIB").is_some() {
        return;
    }
    let scene = Scene::new("m21-zero-config", &["a"]);
    scene.session_start("a", "s1");

    // 1. Clean Bash("ls"): cold cache may run at most 1 `git config` to populate
    //    `config-cache.json`, then warm Bash("ls") spawns 0 `git config`.
    let ls = post_tool(&scene.dir("a"), "s1", "Bash", json!({"command": "ls"}));
    let gits_ls_cold = git_trace_commands(&scene, "ls-cold", "PostToolUse", &ls);
    assert!(
        gits_ls_cold
            .iter()
            .filter(|g| g.as_str() == "config")
            .count()
            <= 1,
        "M-21: cold Bash(ls) must run at most 1 git config, got {gits_ls_cold:?}"
    );
    let gits_ls_warm = git_trace_commands(&scene, "ls-warm", "PostToolUse", &ls);
    assert!(
        !gits_ls_warm.iter().any(|g| g == "config"),
        "M-21: warm Bash(ls) must hit config-cache.json with 0 git config, got {gits_ls_warm:?}"
    );

    // 2. Dirty Read (idle step 1): 0 `git config` calls.
    scene.edit("a", "s1", "src/lib.rs", "pub fn x() { 21; }\n");
    let read = post_tool(
        &scene.dir("a"),
        "s1",
        "Read",
        json!({"file_path": scene.dir("a").join("f.txt")}),
    );
    let gits_rd = git_trace_commands(&scene, "rd", "PostToolUse", &read);
    assert!(
        !gits_rd.iter().any(|g| g == "config"),
        "M-21: dirty Read must spawn 0 git config when unconfigured, got {gits_rd:?}"
    );

    // 3. Built-in Bash("cargo test"): 0 `git config` calls.
    let ct = post_tool(
        &scene.dir("a"),
        "s1",
        "Bash",
        json!({"command": "cargo test"}),
    );
    let gits_ct = git_trace_commands(&scene, "ct", "PostToolUse", &ct);
    assert!(
        !gits_ct.iter().any(|g| g == "config"),
        "M-21: built-in cargo test must spawn 0 git config, got {gits_ct:?}"
    );

    // 4. Once `aigit-agent.check = "./custom-check"` IS configured, it is still honored.
    scene.config("aigit-agent.check", "./custom-check");
    scene.checked_bash("a", "s1", "./custom-check --fast");
    assert!(scene.stop("a", "s1", None, false).is_null());
    assert!(
        !scene.queue().is_empty(),
        "M-21: configured aigit-agent.check must still verify and land at TurnEnd"
    );
}

/// M-22: settled `TurnEnd` waits with a single `aigit queue wait` subprocess
/// and reuses the returned entry without redundant `request entry` / `events`.
#[cfg(unix)]
#[test]
fn m22_turn_end_uses_queue_wait_and_skips_redundant_entry_queries() {
    let scene = Scene::new("m22-queue-wait", &["a"]);
    scene.session_start("a", "s1");
    scene.edit("a", "s1", "src/lib.rs", "pub fn x() { 22; }\n");

    let log_file = scene.root.join("m22-aigit.log");
    let wrapper = make_aigit_logger(&scene.root, &log_file);
    let stop = json!({
        "session_id": "s1",
        "cwd": scene.dir("a"),
        "hook_event_name": "Stop",
        "stop_hook_active": false,
        "background_tasks": [],
    });
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_aigit-agent"));
    cmd.args(["hook", "claude", "Stop"])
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
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success(), "{out:?}");
    assert_eq!(
        scene.on_main("src/lib.rs").as_deref(),
        Some("pub fn x() { 22; }\n")
    );

    let logged = fs::read_to_string(&log_file).unwrap_or_default();
    let lines: Vec<&str> = logged.lines().collect();
    assert!(
        lines.iter().any(|l| l.starts_with("queue wait ")),
        "M-22: TurnEnd must use `aigit queue wait`, got:\n{logged}"
    );
    let entry_queries = lines
        .iter()
        .filter(|l| l.contains("\"op\":\"entry\"") || l.contains("\"op\":\"events\""))
        .count();
    assert_eq!(
        entry_queries, 0,
        "M-22: TurnEnd must reuse queue wait entry with 0 extra entry/events queries, got:\n{logged}"
    );
}

/// M-24 & L-12:
/// (1) `PreToolUse(Bash)`, `PostToolBatch`, `PostToolUse(Grep)` do not touch `.seen.json`;
/// (2) `hosts/agy/hooks.json` `PreToolUse` narrows `matcher` away from `"*"`;
/// (3) 200 KB `PreToolUse(Write)` whose content contains `"Bash"` short-circuits cleanly.
#[test]
fn m24_l12_light_lock_skips_sidecar_and_big_write_literal_short_circuits() {
    let scene = Scene::new("m24-l12", &["a"]);
    let dir_a = scene.dir("a");
    let held = || scene.aigit(&dir_a, &["hold", "--list"])["held"] == true;
    scene.session_start("a", "s1");
    scene.edit("a", "s1", "f.txt", "v1\n");

    let sidecar = scene.state_file("a").with_extension("seen.json");
    assert!(sidecar.is_file());
    fs::remove_file(&sidecar).unwrap();
    fs::create_dir_all(&sidecar).unwrap();

    let mut pre_bash = base(&dir_a, "s1", "PreToolUse");
    pre_bash["tool_name"] = json!("Bash");
    pre_bash["tool_use_id"] = json!("t-light");
    pre_bash["tool_input"] = json!({"command": "ls"});
    let out = scene.hook_raw(&pre_bash);
    assert!(out.status.success(), "{out:?}");
    assert!(
        String::from_utf8_lossy(&out.stderr).trim().is_empty(),
        "M-24: PreToolUse(Bash) must not read sidecar: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(held(), "M-24: PreToolUse(Bash) must still hold");

    let batch = base(&dir_a, "s1", "PostToolBatch");
    let out_batch = scene.hook_raw(&batch);
    assert!(out_batch.status.success(), "{out_batch:?}");
    assert!(
        String::from_utf8_lossy(&out_batch.stderr).trim().is_empty(),
        "M-24: PostToolBatch must not read sidecar: {}",
        String::from_utf8_lossy(&out_batch.stderr)
    );
    assert!(!held(), "PostToolBatch must drain fg hold");

    let mut grep = post_tool(&dir_a, "s1", "Grep", json!({"pattern": "foo"}));
    grep["tool_use_id"] = json!("t-grep");
    let out_grep = scene.hook_raw(&grep);
    assert!(out_grep.status.success(), "{out_grep:?}");
    assert!(
        String::from_utf8_lossy(&out_grep.stderr).trim().is_empty(),
        "M-24: PostToolUse(Grep) must not read sidecar: {}",
        String::from_utf8_lossy(&out_grep.stderr)
    );
    fs::remove_dir_all(&sidecar).unwrap();

    let hooks_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("hosts/agy/hooks.json");
    let hooks_json: Value =
        serde_json::from_str(&fs::read_to_string(&hooks_path).unwrap()).unwrap();
    let matcher = hooks_json["aigit"]["PreToolUse"][0]["matcher"]
        .as_str()
        .unwrap();
    assert_ne!(
        matcher, "*",
        "L-12: agy PreToolUse matcher must be narrowed"
    );
    for tool in [
        "run_command",
        "schedule",
        "invoke_subagent",
        "run_workflow",
        "swarm",
        "multi_edit_file",
        "multi_replace_file_content",
    ] {
        assert!(
            matcher.split('|').any(|m| m == tool),
            "L-12: agy PreToolUse matcher missing {tool}: {matcher}"
        );
    }

    let big_content = format!(
        "{} \"Bash\" \"run_in_background\": true {}",
        "x".repeat(100_000),
        "y".repeat(100_000)
    );
    let mut big_write = base(&dir_a, "s1", "PreToolUse");
    big_write["tool_name"] = json!("Write");
    big_write["tool_use_id"] = json!("t-big");
    big_write["tool_input"] = json!({"file_path": dir_a.join("f.txt"), "content": big_content});
    let out_big = scene.hook_raw(&big_write);
    assert!(out_big.status.success(), "{out_big:?}");
    assert!(
        !held(),
        "L-12: big Write with literal Bash in content must not acquire hold"
    );
}
