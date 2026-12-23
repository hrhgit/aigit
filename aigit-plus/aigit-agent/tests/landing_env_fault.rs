//! Landing environment faults (`land_env`), turn-end publish failures, and
//! recovery of externally triggered or post-crash rejected queue entries.

use crate::common;

use common::{Scene, alarm_kinds_from, base, undelivered_from, wait_for};
use serde_json::json;
use std::fs;
use std::path::Path;

fn run_plugins(scene: &Scene) {
    wait_for("aigit plugin run finishes", || {
        scene.aigit(&scene.repo, &["plugin", "run"])["running"] == false
    });
}

/// Missing `aigit.preLand` plugin is classified as `land_env` (not an
/// actionable `land-failed` todo blocking `Stop`).
#[test]
fn missing_pre_land_plugin_is_env_fault_not_blocking_stop() {
    let scene = Scene::new("preland-env-fault", &["a"]);
    scene.git(&scene.repo, &["config", "--add", "aigit.preLand", "ghost"]);
    scene.session_start("a", "s1");
    scene.edit("a", "s1", "src/lib.rs", "pub fn x() { 2; }\n");

    let mut stop = base(&scene.dir("a"), "s1", "Stop");
    stop["stop_hook_active"] = json!(false);
    stop["background_tasks"] = json!([]);
    let out = scene.hook_raw(&stop);
    assert!(out.status.success(), "{out:?}");
    assert!(
        String::from_utf8_lossy(&out.stdout).trim().is_empty(),
        "missing aigit.preLand plugin must not block Stop, got: {}",
        String::from_utf8_lossy(&out.stdout)
    );
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        err.contains("环境故障") && !err.contains("ghost：aigit-ghost："),
        "expected env fault notice without double prefix, got: {err}"
    );
    let st = scene.agent_status("a");
    assert!(
        alarm_kinds_from(&st).iter().any(|k| k == "land_env"),
        "expected land_env alarm: {st}"
    );
    assert!(
        undelivered_from(&st).is_empty(),
        "must not leave blocking land-failed todo: {st}"
    );
}

/// Even with `on-event` installed (which may race `Stop`'s wait and consume
/// `land_env` first), `Stop` still reports the environment fault on stderr.
#[cfg(unix)]
#[test]
fn stop_still_prints_env_fault_notice_when_on_event_races() {
    use std::os::unix::fs::PermissionsExt;

    let scene = Scene::new("env-fault-race", &["a"]);
    scene.agent(&scene.repo, &["install", "--json"]);
    let hooks = scene.data().join("hooks");
    fs::create_dir_all(&hooks).unwrap();
    let hook_path = hooks.join("pre-land");
    fs::write(&hook_path, "#!/bin/sh\nexit 0\n").unwrap();
    let mut perms = fs::metadata(&hook_path).unwrap().permissions();
    perms.set_mode(0o644);
    fs::set_permissions(&hook_path, perms).unwrap();

    scene.session_start("a", "s1");
    scene.edit("a", "s1", "src/lib.rs", "pub fn x() { 88; }\n");

    let mut stop = base(&scene.dir("a"), "s1", "Stop");
    stop["stop_hook_active"] = json!(false);
    stop["background_tasks"] = json!([]);
    let out = scene.hook_raw(&stop);
    assert!(out.status.success(), "{out:?}");
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        err.contains("环境故障"),
        "Stop must print env fault notice even with on-event installed: {err}"
    );
}

/// With `on-event` installed, an externally triggered `aigit land` that is
/// rejected must still surface `land-failed`.
#[test]
fn on_event_rejected_missing_from_requests_still_surfaces_land_failed() {
    let scene = Scene::new("event-recover-rej", &["a"]);
    scene.agent(&scene.repo, &["install", "--json"]);
    scene.pre_land("echo 'external fmt fail' >&2; exit 1");
    scene.session_start("a", "s1");
    scene.edit("a", "s1", "src/lib.rs", "pub fn x() { 3; }\n");

    let landed = scene.aigit(&scene.dir("a"), &["land", "--no-wait"]);
    assert_eq!(landed["ok"], true, "{landed}");
    scene.settle();
    run_plugins(&scene);

    let st = scene.agent_status("a");
    assert!(
        undelivered_from(&st).is_empty(),
        "mid-turn on-event must not hang land-failed before boundary: {st}"
    );
    assert!(
        st["rejected"]["reason"]
            .as_str()
            .unwrap_or("")
            .contains("external fmt fail"),
        "status must surface active external rejection from kernel: {st}"
    );
    let answer = scene.stop("a", "s1", None, false);
    assert_eq!(
        answer["decision"], "block",
        "Stop boundary must hang and hand over recovered land-failed todo: {answer}"
    );
    assert!(
        answer["reason"]
            .as_str()
            .unwrap_or("")
            .contains("external fmt fail"),
        "{answer}"
    );
}

/// When `state.json` is lost/corrupted after a landing is rejected, the next
/// snapshot reconciles the kernel's `last_entry` and still surfaces `land-failed`.
#[test]
fn recovered_state_reconciles_rejected_queue_entry() {
    let scene = Scene::new("recover-rejected", &["a"]);
    scene.pre_land("echo 'fmt check failed' >&2; exit 1");

    scene.session_start("a", "s1");
    scene.edit("a", "s1", "src/lib.rs", "pub fn x() { 1; }\n");
    let _ = scene.aigit(&scene.dir("a"), &["land", "--no-wait"]);
    scene.settle();

    fs::write(scene.state_file("a"), b"{truncated").unwrap();

    scene.prompt("a", "s1");
    let st = scene.agent_status("a");
    assert_eq!(st["recovered"], true, "{st}");
    assert!(
        undelivered_from(&st).is_empty(),
        "non-boundary prompt must not hang land-failed: {st}"
    );
    assert!(
        st["rejected"]["reason"]
            .as_str()
            .unwrap_or("")
            .contains("fmt check failed"),
        "recovered state must surface rejected landing from kernel view: {st}"
    );
    let stop = scene.stop("a", "s1", Some(0), false);
    assert_eq!(stop["decision"], "block", "{stop}");
    assert!(Scene::said(&stop).contains("fmt check failed"), "{stop}");
}

/// When `aigit publish` fails at turn end (e.g. git merge in progress), `Stop`
/// logs an error to stderr and does NOT mark the directory idle.
#[test]
fn turn_end_publish_failure_logs_stderr_and_does_not_mark_idle() {
    let scene = Scene::new("publish-fail-turn", &["a"]);
    scene.session_start("a", "s1");
    scene.edit("a", "s1", "src/lib.rs", "pub fn x() { 8; }\n");
    let gitdir = scene.git(&scene.dir("a"), &["rev-parse", "--absolute-git-dir"]);
    let head = scene.git(&scene.dir("a"), &["rev-parse", "HEAD"]);
    fs::write(Path::new(&gitdir).join("MERGE_HEAD"), format!("{head}\n")).unwrap();

    let mut stop = base(&scene.dir("a"), "s1", "Stop");
    stop["stop_hook_active"] = json!(false);
    stop["background_tasks"] = json!([]);
    let out = scene.hook_raw(&stop);
    assert!(out.status.success(), "{out:?}");
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        !err.trim().is_empty(),
        "publish failure at turn end must be reported on stderr"
    );
    let st = scene.agent_status("a");
    assert!(
        st["idle"].is_null(),
        "publish failure at turn end must not mark dir idle: {st}"
    );
    let _ = fs::remove_file(Path::new(&gitdir).join("MERGE_HEAD"));
}
