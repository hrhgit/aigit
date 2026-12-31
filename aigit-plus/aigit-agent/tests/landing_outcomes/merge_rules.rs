//! A fresh hook must let today's merge decide a previous refusal or noop.
use super::*;
#[cfg(unix)]
use std::process::{Command, Stdio};

fn enqueue_exact(scene: &Scene, change: &Value, version: &str) -> Value {
    let req = json!({"protocol":2,"op":"enqueue","change":change,"version":version});
    request_quiet(scene, req)
}

fn request_quiet(scene: &Scene, req: Value) -> Value {
    let mut cmd = std::process::Command::new(crate::common::bin_dir().join("aigit"));
    scene.env(&mut cmd);
    let mut child = cmd
        .current_dir(&scene.repo)
        .arg("request")
        .env("AIGIT_NO_RUNNER", "1")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    crate::common::write_stdin(&mut child, req.to_string().as_bytes(), false);
    let out = child.wait_with_output().unwrap();
    serde_json::from_slice(&out.stdout).unwrap()
}

fn failed_check_bash(scene: &Scene, dir: &str, session: &str, command: &str) -> Value {
    let id = "chk-fail-rules";
    scene.pre_bash(dir, session, id, command);
    let mut payload = crate::common::post_tool(
        &scene.dir(dir),
        session,
        "Bash",
        json!({"command": command}),
    );
    payload["tool_use_id"] = json!(id);
    payload["tool_response"] = json!({"stdout": "", "stderr": "failed", "is_error": true});
    scene.hook(&payload)
}

fn has_state_note_prefix(scene: &Scene, dir: &str, prefix: &str) -> bool {
    scene.state(dir)["inbox"]["notes"]
        .as_array()
        .into_iter()
        .flatten()
        .any(|n| n["key"].as_str().is_some_and(|k| k.starts_with(prefix)))
}

fn changing_rules(empty: bool) {
    let scene = Scene::new("hook-rules", &["a", "b"]);
    scene.config("aigit.follow", "false");
    let attrs = scene.repo.join(".git/info/attributes");
    if empty {
        scene.config("merge.take-main.driver", "cat %B > %A");
        fs::write(&attrs, "f.txt merge=take-main\n").unwrap();
    }
    scene.session_start("a", "s");
    scene.prompt("a", "s");
    scene.edit("a", "s", "f.txt", "one\nmine\nthree\n");
    let version = scene.version("a");
    scene.write("b", "f.txt", "one\npeer\nthree\n");
    let peer = scene.aigit_quiet(&scene.dir("b"), &["land", "--no-wait"]);
    assert_eq!(peer["entry"]["state"], "landed", "{peer}");
    // Ask for the exact version. CLI land preflights the working copy
    // and can stop before a queue entry exists.
    let id = scene.status("a")["status"]["change"]["id"].clone();
    let old = enqueue_exact(&scene, &id, &version);
    assert_eq!(old["version"], version, "{old}");
    assert_eq!(
        old["state"],
        if empty { "noop" } else { "rejected" },
        "{old}"
    );
    if !empty {
        assert_eq!(old["reason"], "conflict", "{old}");
    }
    fs::write(&attrs, "f.txt merge=union\n").unwrap();
    let status = scene.status("a");
    assert_eq!(status["ok"], true, "{status}");
    let reply = scene.stop("a", "s", Some(0), false);
    scene.settle();
    let f = scene.on_main("f.txt").unwrap();
    assert!(
        f.contains("mine") && f.contains("peer"),
        "{f} {reply} {:?}",
        scene.queue()
    );
    let q = scene.queue();
    assert_eq!(q.len(), 3, "{q:?}");
    assert_eq!(q[0]["state"], "landed");
    assert_eq!(q[0]["version"], version);
    assert_eq!(q[1]["entry"], old["entry"]);
    assert!(Scene::said(&reply).is_empty(), "{reply}");
    assert!(!has_key_prefix(&scene.agent_status("a"), "land-failed:"));
}

#[test]
fn turn_end_rechecks_a_conflict_on_the_same_main() {
    changing_rules(false);
}

#[test]
fn turn_end_rechecks_a_noop_on_the_same_main() {
    changing_rules(true);
}

/// Set up `a` hitting a real conflict rejection through `Stop` waiting behind `b`,
/// returning `(scene, version, old_entry, stop1_reply)`.
#[cfg(unix)]
fn wait_for_real_conflict_rejection() -> (Scene, String, Value, Value) {
    let scene = Scene::new("hook-wait-union", &["a", "b"]);
    scene.agent(&scene.repo, &["install", "--json"]);
    scene.config("aigit-agent.wake", "false");
    // Checks run in parallel. Hold both candidates until Stop is waiting on a,
    // then pass only b so that advancing main forces a real merge conflict.
    scene.pre_land(r#"echo '{"decision":"pending","auto":true}'"#);

    scene.session_start("a", "s");
    scene.prompt("a", "s");
    scene.edit("a", "s", "f.txt", "one\nmine\nthree\n");
    let version = scene.version("a");

    scene.write("b", "f.txt", "one\npeer\nthree\n");
    let peer = scene.aigit(&scene.dir("b"), &["land"]);
    assert_eq!(peer["ok"], true, "{peer}");
    let peer = &peer["entry"];
    assert_eq!(peer["state"], "waiting", "{peer}");

    let stop1 = std::thread::scope(|scope| {
        let h = scope.spawn(|| scene.stop("a", "s", Some(0), false));
        wait_for("a's exact version waiting at pre-land", || {
            scene
                .queue()
                .iter()
                .any(|e| e["version"] == version && e["state"] == "waiting")
        });
        let pass = request_quiet(
            &scene,
            json!({
                "protocol": 2, "op": "verdict", "by": "pre-land",
                "commit": peer["candidate"], "decision": "pass"
            }),
        );
        assert_eq!(pass["ok"], true, "{pass}");
        h.join().unwrap()
    });
    scene.settle();
    scene.drain_plugins();
    scene.pre_land("exit 0");

    let q = scene.queue();
    assert_eq!(q.len(), 2, "{q:?}");
    assert_eq!(q[1]["entry"], peer["entry"], "{q:?}");
    assert_eq!(q[1]["state"], "landed", "{q:?}");
    let old = q[0].clone();
    assert_eq!(old["version"], version, "{q:?}");
    assert_eq!(old["main_at"], peer["candidate"], "{q:?}");
    (scene, version, old, stop1)
}

/// Real-hook end-to-end flow on unchanged main:
/// 1. `a` enqueues its exact version via `Stop` behind `b`, waits, and hits a real
///    conflict rejection -> delivers a single conflict instruction (no double todo
///    after `on-event`).
/// 2. Enabling `merge=union` via `core.attributesFile` (same main, same version)
///    clears `main_conflict` and withdraws the stale conflict `land-failed` without
///    leaving it unsuppressed in `status` or `on-event`.
/// 3. A subsequent mid-turn auto-land trigger (passing check) lands the exact version
///    silently while preserving the old rejected queue row.
#[cfg(unix)]
#[test]
fn hook_wait_rejection_clears_under_gitattributes_and_auto_lands_on_check() {
    let (scene, version, old, stop1) = wait_for_real_conflict_rejection();
    assert_eq!(old["state"], "rejected", "{old}");
    assert_eq!(old["reason"], "conflict", "{old}");
    let said1 = Scene::said(&stop1);
    assert!(
        said1.contains("解完冲突标记后运行 aigit sync") && !said1.contains("解决后再落地"),
        "Stop #1 must deliver single main-conflict guidance without land-failed duplication: {said1}"
    );
    let st_before = scene.agent_status("a");
    assert_eq!(st_before["rejected"]["entry"], old["entry"], "{st_before}");
    assert_eq!(
        st_before["main_conflict"]["paths"],
        json!(["f.txt"]),
        "{st_before}"
    );
    assert!(
        !has_key_prefix(&st_before, "main-conflict") && !has_key_prefix(&st_before, "land-failed:"),
        "on-event must not hang a second todo or expose suppressed land-failed: {st_before}"
    );

    let main_before = scene.git(&scene.repo, &["rev-parse", "refs/aigit/main"]);
    let attrs = scene.root.join("union.gitattributes");
    fs::write(&attrs, "f.txt merge=union\n").unwrap();
    scene.config("core.attributesFile", attrs.to_str().unwrap());
    assert_eq!(scene.status("a")["ok"], true);
    scene.drain_plugins();

    assert_eq!(
        scene.git(&scene.repo, &["rev-parse", "refs/aigit/main"]),
        main_before,
        "main must stay unchanged before re-landing"
    );
    assert_eq!(scene.version("a"), version, "a must keep the exact version");
    let st_cleared = scene.agent_status("a");
    assert!(st_cleared["main_conflict"].is_null(), "{st_cleared}");
    assert!(st_cleared["rejected"].is_null(), "{st_cleared}");
    assert!(
        !has_key_prefix(&st_cleared, "land-failed:")
            && !has_state_note_prefix(&scene, "a", "land-failed:"),
        "ConflictCleared must withdraw stale conflict land-failed: {st_cleared} {}",
        scene.state("a")
    );

    // Subsequent mid-turn auto-land trigger (passing check) lands the exact version silently.
    let chk = scene.checked_bash("a", "s", "cargo test");
    assert!(
        Scene::said(&chk).is_empty(),
        "check land must stay silent: {chk}"
    );
    scene.settle();
    let f = scene.on_main("f.txt").unwrap();
    assert!(f.contains("mine") && f.contains("peer"), "{f}");
    let q = scene.queue();
    assert_eq!(q.len(), 3, "{q:?}");
    assert_eq!(q[0]["state"], "landed", "{q:?}");
    assert_eq!(q[0]["version"], version, "{q:?}");
    assert_ne!(q[0]["entry"], old["entry"], "{q:?}");
    assert_eq!(q[1]["entry"], old["entry"], "{q:?}");
    assert_eq!(q[1]["state"], "rejected", "{q:?}");
    assert_eq!(q[1]["reason"], "conflict", "{q:?}");
    assert!(scene.stop("a", "s", Some(0), false).is_null());
    let st_after = scene.agent_status("a");
    assert!(
        !has_key_prefix(&st_after, "land-failed:")
            && !has_key_prefix(&st_after, "main-conflict")
            && st_after["held"]
                .as_array()
                .unwrap()
                .iter()
                .all(|h| h["todo"] == false),
        "no blocking todos may remain after successful union landing: {st_after}"
    );
    assert_eq!(st_after["alarms"], json!([]), "{st_after}");
    assert!(st_after["rejected"].is_null(), "{st_after}");
    assert!(st_after["main_conflict"].is_null(), "{st_after}");
}

/// Committed `.gitattributes` (`f.txt merge=union`) landed onto main (default
/// `aigit.follow=true`) leaves `a` on the exact same version, withdraws the stale
/// conflict rejection even across a `CheckFailed` boundary, and lets the next
/// passing check auto-land silently.
#[test]
fn committed_gitattributes_on_main_clears_stale_conflict_and_lands_exact_version() {
    let scene = Scene::new("tree-attrs-union", &["a", "b"]);
    scene.session_start("a", "s");
    scene.prompt("a", "s");
    scene.edit("a", "s", "f.txt", "one\nmine\nthree\n");
    let version = scene.version("a");

    scene.write("b", "f.txt", "one\npeer\nthree\n");
    assert_eq!(
        scene.aigit(&scene.dir("b"), &["land"])["entry"]["state"],
        "landed"
    );
    scene.settle();

    let id = scene.status("a")["status"]["change"]["id"].clone();
    let old = enqueue_exact(&scene, &id, &version);
    assert_eq!(old["state"], "rejected", "{old}");
    assert_eq!(old["reason"], "conflict", "{old}");

    // Stop #1 under conflicting rules: delivers conflict guidance once and keeps
    // suppressed `land-failed:<old>` in state while main_conflict is active.
    let stop1 = scene.stop("a", "s", Some(0), false);
    assert_eq!(stop1["decision"], "block", "{stop1}");
    assert!(has_state_note_prefix(&scene, "a", "land-failed:"));

    // `b` lands `.gitattributes` enabling `f.txt merge=union` on main.
    // Because `a` edited `f.txt`, default follow keeps `a` on the exact same version.
    scene.write("b", ".gitattributes", "f.txt merge=union\n");
    assert_eq!(
        scene.aigit(&scene.dir("b"), &["land"])["entry"]["state"],
        "landed"
    );
    scene.settle();
    assert_eq!(scene.version("a"), version);

    // A failing check blocks auto-landing at Stop #2; Stop #2 must NOT resurface
    // the stale suppressed conflict rejection now that `.gitattributes` cleared it.
    failed_check_bash(&scene, "a", "s", "cargo test");
    let stop2 = scene.stop("a", "s", Some(0), false);
    assert!(
        stop2.is_null(),
        "Stop #2 under CheckFailed must not deliver stale conflict rejection: {stop2}"
    );
    assert!(!has_state_note_prefix(&scene, "a", "land-failed:"));

    // Passing check clears CheckFailed and auto-lands exact `version` silently.
    let chk = scene.checked_bash("a", "s", "cargo test");
    assert!(Scene::said(&chk).is_empty(), "{chk}");
    scene.settle();
    let f = scene.on_main("f.txt").unwrap();
    assert!(f.contains("mine") && f.contains("peer"), "{f}");
    let q = scene.queue();
    assert_eq!(q.len(), 4, "{q:?}");
    assert_eq!(q[0]["state"], "landed", "{q:?}");
    assert_eq!(q[0]["version"], version, "{q:?}");
    assert_eq!(q[2]["entry"], old["entry"], "{q:?}");
    assert_eq!(q[2]["state"], "rejected", "{q:?}");
    assert!(scene.stop("a", "s", Some(0), false).is_null());
    assert!(!has_key_prefix(&scene.agent_status("a"), "land-failed:"));
}

#[cfg(unix)]
fn stop_with_intercept(scene: &Scene, mode: &str) -> std::process::Output {
    let wrapper = scene.root.join("interrupt");
    crate::common::write_exec(&wrapper, include_str!("intercept.py"));
    let mut event = crate::common::base(&scene.dir("a"), "s", "Stop");
    event["stop_hook_active"] = json!(false);
    event["background_tasks"] = json!([]);
    let mut cmd = Command::new(crate::common::claude_bin());
    scene.env(&mut cmd);
    cmd.args(["hook", "Stop"])
        .current_dir(scene.dir("a"))
        .env("AIGIT_EXE", wrapper)
        .env("REAL_AIGIT", crate::common::bin_dir().join("aigit"))
        .env("DIR_STATE", scene.state_file("a"))
        .env("INTERRUPT", mode)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = cmd.spawn().unwrap();
    crate::common::write_stdin(&mut child, event.to_string().as_bytes(), false);
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success(), "{out:?}");
    assert_eq!(fs::read_to_string(scene.root.join("fault")).unwrap(), mode);
    out
}

/// Race between `publish` and `request::probe(initial = true)`:
/// - An intervening conflict rejection followed by `merge=union` must still be
///   rechecked and landed silently by the in-flight `Stop`.
/// - Positive control: an intervening manual `cancel` before `probe(initial = true)`
///   must NOT be overridden.
#[cfg(unix)]
#[test]
fn intervening_conflict_before_initial_probe_rechecks_while_cancel_stays_final() {
    // 1. Intervening conflict rejection + rule switch -> rechecks and lands exact version.
    let scene = Scene::new("probe-recheck-union", &["a", "b"]);
    scene.config("aigit.follow", "false");
    scene.session_start("a", "s");
    scene.edit("a", "s", "f.txt", "one\nmine\nthree\n");
    let version = scene.version("a");
    let change = scene.status("a")["status"]["change"]["id"].clone();
    scene.write("b", "f.txt", "one\npeer\nthree\n");
    let inject = json!({
        "repo": scene.repo,
        "peer_dir": scene.dir("b"),
        "change": change,
        "version": version,
        "attrs": scene.repo.join(".git/info/attributes"),
    });
    fs::write(scene.root.join("inject.json"), inject.to_string()).unwrap();

    let out = stop_with_intercept(&scene, "intervening_conflict_union");
    assert!(
        out.stdout.is_empty() && out.stderr.is_empty(),
        "rechecked landing must succeed silently: {out:?}"
    );
    scene.settle();
    let old: Value =
        serde_json::from_slice(&fs::read(scene.root.join("intervening")).unwrap()).unwrap();
    assert_eq!(old["state"], "rejected", "{old}");
    assert_eq!(old["reason"], "conflict", "{old}");
    let f = scene.on_main("f.txt").unwrap();
    assert!(f.contains("mine") && f.contains("peer"), "{f}");
    let q = scene.queue();
    assert_eq!(q.len(), 3, "{q:?}");
    assert_eq!(q[0]["state"], "landed", "{q:?}");
    assert_eq!(q[0]["version"], version, "{q:?}");
    assert_eq!(q[1]["entry"], old["entry"], "{q:?}");

    // 2. Positive control: intervening manual cancel before initial probe stays final.
    let scene2 = Scene::new("probe-cancel-final", &["a"]);
    scene2.pre_land("echo '{\"decision\":\"pending\"}'");
    scene2.config("aigit-agent.turnEndWait", "0");
    scene2.session_start("a", "s");
    scene2.edit("a", "s", "src/lib.rs", "pub fn canceled() {}\n");
    let v2 = scene2.version("a");
    let c2 = scene2.status("a")["status"]["change"]["id"].clone();
    let inject2 = json!({"repo": scene2.repo, "change": c2, "version": v2});
    fs::write(scene2.root.join("inject.json"), inject2.to_string()).unwrap();

    let out2 = stop_with_intercept(&scene2, "intervening_cancel");
    assert!(out2.stdout.is_empty() && out2.stderr.is_empty(), "{out2:?}");
    let q2 = scene2.queue();
    assert_eq!(q2.len(), 1, "must not resurrect intervening cancel: {q2:?}");
    assert_eq!(q2[0]["state"], "canceled", "{q2:?}");
}
