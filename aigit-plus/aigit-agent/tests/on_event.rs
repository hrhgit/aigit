//! `on-event` handling: skipping idle 0-todo wake, single-dir lock failure
//! isolation, symlinked workdir matching, and `closed` event cleanup.

mod common;

#[cfg(unix)]
use common::bin_dir;
use common::{Scene, alarm_kinds, wait_for};
#[cfg(unix)]
use serde_json::Value;
use serde_json::json;
use std::fs;
use std::io::Write;
#[cfg(unix)]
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

fn run_plugins(scene: &Scene) {
    wait_for("aigit plugin run finishes", || {
        scene.aigit(&scene.repo, &["plugin", "run"])["running"] == false
    });
}

/// `on-event` receiving `main_advanced` with idle 0-todo directories must NOT
/// invoke `wake` or spawn `aigit` subprocesses for them.
#[cfg(unix)]
#[test]
fn on_event_main_advanced_skips_wake_for_idle_zero_todo_dirs() {
    let scene = Scene::new("on-event-idle-zero", &["w0", "w1", "w2", "w3", "w4"]);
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

    let log_file = scene.root.join("on-event-aigit.log");
    let wrapper = make_aigit_logger(&scene.root, &log_file);
    let ev = json!({"seq": 500, "kind": "main_advanced", "data": {"to": "1".repeat(40)}});
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_aigit-agent"));
    cmd.arg("on-event")
        .current_dir(scene.repo.join(".git"))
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
        .write_all(format!("{ev}\n").as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success(), "{out:?}");

    let logged = fs::read_to_string(&log_file).unwrap_or_default();
    assert!(
        logged.trim().is_empty(),
        "idle 0-todo dirs must spawn 0 aigit calls on main_advanced, got:\n{logged}"
    );
    for name in ["w0", "w1", "w2", "w3", "w4"] {
        let st = scene.state(name);
        assert_eq!(st["repo"]["main"].as_str(), Some("1".repeat(40).as_str()));
        assert!(st["inbox"]["stirred"].is_u64(), "{name}: {st}");
    }
}

/// A single directory whose lock fails in `on-event` must NOT abort the batch
/// or block healthy sibling directories from receiving updates.
#[test]
fn on_event_isolates_single_dir_lock_failure_from_healthy_siblings() {
    let scene = Scene::new("on-event-isolate", &["a", "b"]);
    scene.session_start("a", "sa");
    scene.session_start("b", "sb");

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
        "partial failure must not force whole-repo backoff: {out:?}"
    );
    assert!(
        !String::from_utf8_lossy(&out.stderr).trim().is_empty(),
        "failed dir must still report error to stderr"
    );
    let st_b = scene.state("b");
    assert_eq!(
        st_b["repo"]["main"].as_str(),
        Some(new_main.as_str()),
        "healthy sibling dir `b` must still be updated: {st_b}"
    );
    assert!(st_b["inbox"]["stirred"].is_u64(), "{st_b}");
}

/// `on-event` resolves change directories even when the state file was recorded
/// through a symlink path while `aigit dirs` reports canonical paths.
#[cfg(unix)]
#[test]
fn on_event_matches_symlinked_workdir_path_against_aigit_dirs() {
    use std::os::unix::fs::symlink;

    let scene = Scene::new("symlink-on-event", &["a", "b"]);
    scene.agent(&scene.repo, &["install", "--json"]);
    let link_b = scene.root.join("b-link");
    symlink(scene.dir("b"), &link_b).unwrap();

    let mut start = common::base(&link_b, "sb-link", "SessionStart");
    start["source"] = json!("startup");
    scene.hook(&start);
    fs::write(link_b.join("f.txt"), "one\ntwo-b\nthree\n").unwrap();
    let edit_b = common::post_tool(
        &link_b,
        "sb-link",
        "Edit",
        json!({"file_path": link_b.join("f.txt")}),
    );
    scene.hook(&edit_b);

    let state_dir = scene.data().join("agent/dirs");
    let state_path = fs::read_dir(&state_dir)
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .find(|p| {
            let name = p.file_name().and_then(|n| n.to_str()).unwrap_or("");
            name.ends_with(".json")
                && !name.ends_with(".seen.json")
                && fs::read_to_string(p)
                    .ok()
                    .is_some_and(|s| s.contains("sb-link"))
        })
        .expect("state file for b-link");
    let mut st: Value = serde_json::from_slice(&fs::read(&state_path).unwrap()).unwrap();
    st["repo"]["change"] = Value::Null;
    fs::write(&state_path, serde_json::to_vec_pretty(&st).unwrap()).unwrap();

    scene.edit("a", "sa", "f.txt", "one\ntwo-a\nthree\n");
    assert!(scene.stop("a", "sa", Some(0), false).is_null());
    scene.settle();
    wait_for("b conflict computed", || {
        scene.status("b")["status"]["conflicts"]
            .as_array()
            .is_some_and(|cs| cs.iter().any(|c| c["with"].is_null()))
    });
    scene.aigit(&scene.repo, &["plugin", "run"]);
    wait_for("symlinked state got conflict", || {
        let cur: Value = serde_json::from_slice(&fs::read(&state_path).unwrap()).unwrap();
        cur["repo"]["main_conflict"]["paths"] == json!(["f.txt"])
    });
}

/// `on-event` receiving `closed` clears live landing view and `session_ended` alarm.
#[test]
fn closed_event_clears_pending_requests() {
    let scene = Scene::new("closed-requests", &["a"]);
    scene.agent(&scene.repo, &["install", "--json"]);
    scene.pre_land("echo '{\"decision\":\"pending\",\"reason\":\"wait\"}'");
    scene.session_start("a", "s1");
    scene.edit("a", "s1", "src/lib.rs", "pub fn x() { 30; }\n");
    let land = scene.aigit(&scene.dir("a"), &["land", "--no-wait"]);
    assert_eq!(land["ok"], true, "{land}");
    scene.settle();
    assert!(
        !scene.agent_status("a")["landing"]
            .as_array()
            .unwrap()
            .is_empty(),
        "active landing must appear in status before close"
    );

    scene.session_end("a", "s1");
    let closed = scene.aigit(&scene.dir("a"), &["close"]);
    assert_eq!(closed["ok"], true, "{closed}");
    run_plugins(&scene);

    let st = scene.agent_status("a");
    assert!(
        st["landing"].as_array().unwrap().is_empty(),
        "closed event must clear pending requests: {st}"
    );
    assert!(
        !alarm_kinds(&scene, "a")
            .iter()
            .any(|k| k == "session_ended"),
        "closed change must clear session_ended alarm: {st}"
    );
}

/// `install` subscribes `aigit.agent.events` strictly to handled kinds (also
/// backfilling older installs on re-run); unsubscribed events (`opened`,
/// `version`) never spawn `aigit-agent`, while subscribed events do.
#[cfg(unix)]
#[test]
fn install_subscribes_only_handled_events_and_skips_unmatched() {
    use std::os::unix::fs::PermissionsExt;

    let scene = Scene::new("on-event-subscribe", &["a"]);
    let expected = [
        "conflict_found",
        "conflict_cleared",
        "landed",
        "rejected",
        "noop",
        "canceled",
        "reverted",
        "closed",
        "main_advanced",
        "landings_dropped",
        "queue_alarm",
    ];

    // Simulate an older install that registered onEvent/status without `aigit.agent.events`.
    scene.git(&scene.repo, &["config", "--add", "aigit.onEvent", "agent"]);
    scene.git(&scene.repo, &["config", "--add", "aigit.status", "agent"]);
    let upgraded = scene.agent(&scene.repo, &["install", "--json"]);
    assert_eq!(upgraded["ok"], true, "{upgraded}");
    assert_eq!(upgraded["changed"], true, "{upgraded}");

    let cfg = scene.git(
        &scene.repo,
        &["config", "--local", "--get-all", "aigit.agent.events"],
    );
    let subscribed: Vec<&str> = cfg.lines().collect();
    assert_eq!(subscribed, expected, "unexpected subscribed events");
    assert_eq!(subscribed, aigit_agent::core::SUBSCRIBED_EVENTS);

    // Re-running install is idempotent.
    let again = scene.agent(&scene.repo, &["install", "--json"]);
    assert_eq!(again["changed"], false, "{again}");

    // Wrap `aigit.agent.program` to log every `on-event` spawn and received JSONL.
    let calls_log = scene.root.join("agent-spawns.log");
    let recv_log = scene.root.join("agent-events.jsonl");
    let wrapper = scene.root.join("aigit-agent-wrap");
    let script = format!(
        "#!/bin/sh\n\
         if [ \"$1\" = on-event ]; then\n\
           echo hit >> '{}'\n\
           body=$(cat)\n\
           printf '%s\\n' \"$body\" >> '{}'\n\
           printf '%s\\n' \"$body\" | exec '{}' \"$@\"\n\
         fi\n\
         exec '{}' \"$@\"\n",
        calls_log.display(),
        recv_log.display(),
        env!("CARGO_BIN_EXE_aigit-agent"),
        env!("CARGO_BIN_EXE_aigit-agent"),
    );
    fs::write(&wrapper, script).unwrap();
    let mut perms = fs::metadata(&wrapper).unwrap().permissions();
    perms.set_mode(0o755);
    fs::set_permissions(&wrapper, perms).unwrap();
    scene.git(
        &scene.repo,
        &[
            "config",
            "--local",
            "aigit.agent.program",
            wrapper.to_str().unwrap(),
        ],
    );

    // Unsubscribed events (`opened`, `version`): must NOT spawn `aigit-agent`.
    scene.write("a", "f.txt", "one\ntwo-unsub\nthree\n");
    let pub_out = scene.aigit(&scene.dir("a"), &["publish"]);
    assert_eq!(pub_out["ok"], true, "{pub_out}");
    run_plugins(&scene);
    assert!(
        !calls_log.exists(),
        "unsubscribed publish events must not spawn aigit-agent, log={:?}",
        fs::read_to_string(&calls_log).ok()
    );

    // Subscribed events (`landed`, `main_advanced`, `closed`): must spawn and deliver only subscribed kinds.
    let land = scene.aigit(&scene.dir("a"), &["land"]);
    assert_eq!(land["ok"], true, "{land}");
    run_plugins(&scene);
    wait_for("aigit-agent spawned for subscribed landing events", || {
        fs::read_to_string(&recv_log)
            .unwrap_or_default()
            .lines()
            .filter_map(|l| serde_json::from_str::<Value>(l).ok())
            .any(|e| e["kind"] == "landed" || e["kind"] == "main_advanced")
    });
    let received: Vec<Value> = fs::read_to_string(&recv_log)
        .unwrap_or_default()
        .lines()
        .filter_map(|l| serde_json::from_str(l).ok())
        .collect();
    assert!(!received.is_empty());
    assert!(
        received
            .iter()
            .all(|e| e["kind"].as_str().is_some_and(|k| expected.contains(&k))),
        "received unsubscribed event kind: {received:?}"
    );

    // `uninstall` clears `aigit.agent.events`.
    let removed = scene.agent(&scene.repo, &["uninstall", "--json"]);
    assert_eq!(removed["ok"], true, "{removed}");
    let mut git = Command::new("git");
    git.arg("-C")
        .arg(&scene.repo)
        .args(["config", "--local", "--get-all", "aigit.agent.events"]);
    scene.env(&mut git);
    let check = git.output().unwrap();
    assert!(
        !check.status.success(),
        "uninstall must clear aigit.agent.events: {check:?}"
    );
}
