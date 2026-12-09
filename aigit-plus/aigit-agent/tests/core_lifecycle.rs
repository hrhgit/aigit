//! Lifecycle and outcome reconciliation regression tests for `aigit-agent`:
//! - S-02: `aigit.preLand` plugin infra faults classified as `land_env`
//! - S-03: `on-event` reconciles rejected/canceled entries missing from `requests`
//! - S-07: rejected landing keeps `session_ended` alarm & restores `batch`
//! - L-03: `closed` event clears `requests` symmetrically with `record::switch`
//! - L-08: turn-end publish failure logs stderr & skips `idle`; `land_env` race
//! - followups #102: `session_ended` alarm clears once commits land cleanly
//! - dormant `caught-up`: stale abandoned workdir hides `caught-up` in `status`

mod common;

use common::{Scene, base, wait_for};
use serde_json::{Value, json};
use std::fs;
use std::path::Path;
use std::time::{Duration, Instant};

fn alarm_kinds(st: &Value) -> Vec<String> {
    st["alarms"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|a| a["kind"].as_str().map(str::to_string))
        .collect()
}

/// Wait until all pending `aigit.onEvent` deliveries have finished (handling
/// `{"running": true}` when a background `plugin::kick` holds the event lock).
fn run_plugins(scene: &Scene) {
    wait_for("aigit plugin run finishes", || {
        let out = scene.aigit(&scene.repo, &["plugin", "run"]);
        out["running"] == false
    });
}

/// S-02: missing `aigit.preLand` plugin must be classified as `land_env`
/// (not an actionable `land-failed` todo blocking `Stop`).
#[test]
fn s02_missing_pre_land_plugin_is_env_fault_not_blocking_stop() {
    let scene = Scene::new("s02-preland-plugin", &["a"]);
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
        "S-02: missing aigit.preLand plugin must not block Stop, got: {}",
        String::from_utf8_lossy(&out.stdout)
    );
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        err.contains("环境故障") && !err.contains("ghost：aigit-ghost："),
        "S-02: expected env fault notice without double prefix, got: {err}"
    );
    let st = scene.agent_status("a");
    assert!(
        alarm_kinds(&st).iter().any(|k| k == "land_env"),
        "S-02: expected land_env alarm: {st}"
    );
    assert!(
        st["held"].as_array().unwrap().is_empty(),
        "S-02: must not leave blocking land-failed todo: {st}"
    );
}

/// S-03: with `on-event` installed, an externally triggered `aigit land`
/// (missing from `state.requests`) that is rejected must still surface
/// `land-failed` instead of silently advancing `handled_entry`.
#[test]
fn s03_on_event_rejected_missing_from_requests_still_surfaces_land_failed() {
    let scene = Scene::new("s03-event-recover", &["a"]);
    scene.agent(&scene.repo, &["install", "--json"]);
    scene.pre_land("echo 'external fmt fail' >&2; exit 1");
    scene.session_start("a", "s1");
    scene.edit("a", "s1", "src/lib.rs", "pub fn x() { 3; }\n");

    // External `aigit land --no-wait` bypasses hooks so `state.requests` has no entry.
    let landed = scene.aigit(&scene.dir("a"), &["land", "--no-wait"]);
    assert_eq!(landed["ok"], true, "{landed}");
    scene.settle();
    run_plugins(&scene);

    let st = scene.agent_status("a");
    let held = st["held"].as_array().unwrap();
    assert!(
        held.iter().any(|w| w["key"] == "land-failed"
            && w["text"]
                .as_str()
                .unwrap_or("")
                .contains("external fmt fail")),
        "S-03: on-event must create land-failed even when entry was not in requests: {st}"
    );
    let answer = scene.stop("a", "s1", None, false);
    assert_eq!(
        answer["decision"], "block",
        "S-03: Stop must hand over recovered land-failed todo: {answer}"
    );
}

/// S-07: after landing is rejected at Stop #1 (handing over `land-failed`),
/// Stop #2 (`continued: true`) lets turn end, and then `SessionEnd` arrives:
/// `status` MUST still raise `session_ended` alarm because the change never landed.
#[test]
fn s07_rejected_landing_then_session_end_still_raises_alarm() {
    let scene = Scene::new("s07-reject-session-end", &["a"]);
    scene.pre_land("echo 'tests failed'; exit 1");
    scene.session_start("a", "s1");
    scene.edit("a", "s1", "f.txt", "unlanded edit\n");

    let stop1 = scene.stop("a", "s1", Some(0), false);
    assert_eq!(stop1["decision"], "block", "{stop1}");
    let stop2 = scene.stop("a", "s1", Some(0), true);
    assert!(stop2.is_null(), "{stop2}");
    scene.session_end("a", "s1");

    let st = scene.agent_status("a");
    assert!(
        alarm_kinds(&st).iter().any(|k| k == "session_ended"),
        "S-07: unlanded rejected change after SessionEnd must raise session_ended alarm: {st}"
    );
    assert_eq!(scene.on_main("f.txt").unwrap(), "one\ntwo\nthree\n");
}

/// S-07 (mid-turn): when a mid-turn landing is rejected, its files are restored
/// to `batch` so once main advances (lifting `same_rejected`), Signal 4 / Signal 5
/// can land the change again.
#[test]
fn s07_mid_turn_rejection_restores_batch_for_later_signals() {
    let scene = Scene::new("s07-mid-turn-batch", &["a", "b"]);
    let flag = scene.root.join("allow-land");
    scene.pre_land(&format!(
        "if [ -e '{}' ]; then exit 0; fi\necho 'temporary deny'; exit 1",
        flag.display()
    ));
    scene.config("aigit-agent.idleSteps", "2");
    scene.session_start("a", "sa");
    scene.edit("a", "sa", "src/lib.rs", "pub fn x() { 7; }\n");
    scene.read("a", "sa");
    scene.read("a", "sa");
    scene.settle();
    scene.prompt("a", "sa");
    assert_eq!(scene.queue().len(), 1);

    // Allow landings and let `b` advance main so `(version, main)` changes.
    fs::write(&flag, "").unwrap();
    scene.edit("b", "sb", "g.txt", "b moved main\n");
    assert!(scene.stop("b", "sb", Some(0), false).is_null());
    wait_for("b landed", || {
        scene.on_main("g.txt").as_deref() == Some("b moved main\n")
    });

    // `a` reads twice (Signal 5 = idleSteps 2) -> restored batch lets it land again.
    scene.prompt("a", "sa");
    scene.read("a", "sa");
    scene.read("a", "sa");
    scene.settle();
    assert_eq!(
        scene.on_main("src/lib.rs").unwrap(),
        "pub fn x() { 7; }\n",
        "S-07: restored batch must allow Signal 5 to land after main moved"
    );
}

/// L-03: `on-event` receiving `closed` must clear `state.requests` symmetrically
/// with `record::switch`, leaving no phantom pending landing or `session_ended` alarm.
#[test]
fn l03_closed_event_clears_pending_requests() {
    let scene = Scene::new("l03-closed-requests", &["a"]);
    scene.agent(&scene.repo, &["install", "--json"]);
    scene.pre_land("echo '{\"decision\":\"pending\",\"reason\":\"wait\"}'");
    scene.config("aigit-agent.idleSteps", "1");
    scene.session_start("a", "s1");
    scene.edit("a", "s1", "src/lib.rs", "pub fn x() { 30; }\n");
    scene.read("a", "s1");
    scene.settle();
    assert!(
        !scene.agent_status("a")["landing"]
            .as_array()
            .unwrap()
            .is_empty(),
        "request must be tracked before close"
    );

    scene.session_end("a", "s1");
    let closed = scene.aigit(&scene.dir("a"), &["close"]);
    assert_eq!(closed["ok"], true, "{closed}");
    run_plugins(&scene);

    let st = scene.agent_status("a");
    assert!(
        st["landing"].as_array().unwrap().is_empty(),
        "L-03: closed event must clear pending requests: {st}"
    );
    assert!(
        !alarm_kinds(&st).iter().any(|k| k == "session_ended"),
        "L-03: closed change must clear session_ended alarm: {st}"
    );
}

/// L-08(a): when `aigit publish` fails at turn end (e.g. git merge in progress),
/// `Stop` must log an error to stderr and MUST NOT mark the directory idle.
#[test]
fn l08_turn_end_publish_failure_logs_stderr_and_does_not_mark_idle() {
    let scene = Scene::new("l08-publish-fail", &["a"]);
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
        "L-08: publish failure at turn end must be reported on stderr"
    );
    let st = scene.agent_status("a");
    assert!(
        st["idle"].is_null(),
        "L-08: publish failure at turn end must not mark dir idle: {st}"
    );
    let _ = fs::remove_file(Path::new(&gitdir).join("MERGE_HEAD"));
}

/// L-08(c): even with `on-event` installed (which may race `Stop`'s wait and
/// consume `land_env` first), `Stop` still reports the environment fault on stderr.
#[cfg(unix)]
#[test]
fn l08_stop_still_prints_env_fault_notice_when_on_event_races() {
    use std::os::unix::fs::PermissionsExt;

    let scene = Scene::new("l08-env-race", &["a"]);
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
        "L-08(c): Stop must print env fault notice even with on-event installed: {err}"
    );
}

/// followups #102: a `session_ended` alarm left after a rejected landing clears
/// once subsequent manual commits land cleanly (including opening and closing
/// a new change before `on-event` runs).
#[test]
fn followups_102_session_ended_alarm_clears_after_commits_land_cleanly() {
    let scene = Scene::new("followups-102", &["a"]);
    scene.agent(&scene.repo, &["install", "--json"]);
    let allow = scene.root.join("allow");
    scene.pre_land(&format!(
        "if [ -e '{}' ]; then exit 0; fi\necho 'deny once'; exit 1",
        allow.display()
    ));

    scene.session_start("a", "s1");
    scene.edit("a", "s1", "src/lib.rs", "pub fn x() { 102; }\n");
    let stop1 = scene.stop("a", "s1", Some(0), false);
    assert_eq!(stop1["decision"], "block", "{stop1}");
    assert!(scene.stop("a", "s1", Some(0), true).is_null());
    scene.session_end("a", "s1");
    assert!(
        alarm_kinds(&scene.agent_status("a"))
            .iter()
            .any(|k| k == "session_ended"),
        "expected session_ended alarm before landing: {}",
        scene.agent_status("a")
    );

    // Fix pre-land and manually commit + land twice (opening and closing changes cleanly).
    fs::write(&allow, "").unwrap();
    scene.git(&scene.dir("a"), &["commit", "-qam", "fix 1"]);
    let l1 = scene.aigit(&scene.dir("a"), &["land"]);
    assert_eq!(l1["ok"], true, "{l1}");
    scene.write("a", "src/lib.rs", "pub fn x() { 103; }\n");
    scene.git(&scene.dir("a"), &["commit", "-qam", "fix 2"]);
    let l2 = scene.aigit(&scene.dir("a"), &["land"]);
    assert_eq!(l2["ok"], true, "{l2}");
    scene.settle();
    run_plugins(&scene);

    let st = scene.agent_status("a");
    assert!(
        alarm_kinds(&st).is_empty(),
        "followups #102: session_ended alarm must clear once commits land cleanly: {st}"
    );
    assert!(
        st["held"].as_array().unwrap().is_empty(),
        "followups #102: held must be empty after clean landing: {st}"
    );
}

/// Abandoned / closed worktree without `SessionEnd` or `idle` (like `/home/user/wt/docfix`
/// on hosts without `SessionEnd` or killed sessions) must stop showing `caught-up`
/// in `status` once it has no open change and has been quiet past `alarmAfter`.
#[test]
fn dormant_workdir_without_session_end_or_idle_hides_caught_up_in_status() {
    let scene = Scene::new("dormant-docfix", &["a", "b"]);
    scene.config("aigit-agent.alarmAfter", "3600");
    let dir_b = scene.dir("b");

    scene.read_file("b", "sb", "g.txt");
    scene.edit("a", "sa", "g.txt", "from a\n");
    assert!(scene.stop("a", "sa", Some(0), false).is_null());
    wait_for("b caught up", || {
        fs::read_to_string(dir_b.join("g.txt")).ok().as_deref() == Some("from a\n")
    });
    scene.prompt("b", "sb");
    assert!(
        scene.agent_status("b")["held"]
            .as_array()
            .unwrap()
            .iter()
            .any(|h| h["key"] == "caught-up"),
        "active session must initially show caught-up"
    );

    scene.config("aigit-agent.alarmAfter", "1");
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let held = scene.agent_status("b")["held"].clone();
        if held.as_array().is_some_and(Vec::is_empty) {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "dormant workdir without SessionEnd/idle must hide stale caught-up: {held}"
        );
        std::thread::sleep(Duration::from_millis(100));
    }

    // Resuming later and editing g.txt without re-reading still warns.
    let said = Scene::said(&scene.edit("b", "sb", "g.txt", "from a\nb edit\n"));
    assert!(
        said.contains("刚被主干的新内容改过"),
        "resumed session must still be warned on edit: {said}"
    );
}
