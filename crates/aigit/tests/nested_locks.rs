//! Lock-layer nested-invocation guard (`AIGIT_LOCKS`) and releasing
//! `aigit-work.lock` around `stage: "cancel"` (`docs/core/main-branch.md`, W10).
//!
//! Covers the 3×3 matrix:
//! `{pre-land, stage: cancel, followCommand}` × `{status, publish, queue wait}`:
//! every combination must either succeed immediately or fail immediately with
//! `nested` naming the held lock and holder PID — never wait until timeout.
mod common;

use common::{Lab, landed};
use serde_json::Value;
use std::fs;
use std::path::Path;
use std::time::{Duration, Instant};

fn read_json(path: &Path) -> Value {
    let raw =
        fs::read_to_string(path).unwrap_or_else(|e| panic!("missing {}: {e}", path.display()));
    serde_json::from_str(raw.trim()).unwrap_or_else(|e| panic!("bad json `{raw}`: {e}"))
}

#[test]
fn pre_land_hook_matrix_status_publish_succeed_and_queue_wait_returns_nested() {
    let lab = Lab::new("nested-pre-land");
    let repo = lab.repo();
    lab.git(&repo, &["config", "aigit.hookTimeout", "15"]);
    let (w1, w2) = (lab.connect("w1"), lab.connect("w2"));

    let st_out = lab.root.join("pre-status.json");
    let pub_out = lab.root.join("pre-publish.json");
    let wait_out = lab.root.join("pre-wait.json");
    let aigit = common::AIGIT;

    lab.hook(&format!(
        "cat > /dev/null\n\
         '{aigit}' -C '{w2}' --json status --no-plugins > '{st}' 2>&1\n\
         '{aigit}' -C '{w2}' --json publish > '{pub}' 2>&1\n\
         '{aigit}' -C '{repo}' --json queue wait 1 --timeout 10 > '{wait}' 2>&1\n\
         exit 0\n",
        w2 = w2.display(),
        repo = repo.display(),
        st = st_out.display(),
        pub = pub_out.display(),
        wait = wait_out.display(),
    ));

    lab.set_line(&w2, "g.txt", 1, "from-w2");
    lab.set_line(&w1, "f.txt", 2, "from-w1");

    let start = Instant::now();
    let r = lab.ok(&w1, &["land"]);
    assert!(landed(&r), "{r}");
    assert!(
        start.elapsed() < Duration::from_secs(8),
        "pre-land matrix must not wait for timeout (took {:?})",
        start.elapsed()
    );

    let st = read_json(&st_out);
    assert_eq!(st["ok"], true, "status inside pre-land must succeed: {st}");
    let pb = read_json(&pub_out);
    assert_eq!(pb["ok"], true, "publish inside pre-land must succeed: {pb}");
    let wt = read_json(&wait_out);
    assert_eq!(
        wt["ok"], false,
        "queue wait inside pre-land must fail: {wt}"
    );
    assert_eq!(wt["error"], "nested", "{wt}");
    let msg = wt["message"].as_str().unwrap_or("");
    assert!(
        msg.contains("queue.lock") && msg.contains("PID"),
        "nested error must name lock and holder PID: {wt}"
    );
    lab.settle();
}

#[test]
fn follow_command_matrix_self_dir_returns_nested_and_queue_wait_succeeds() {
    let lab = Lab::new("nested-follow");
    let repo = lab.repo();
    let (w1, w2) = (lab.connect("w1"), lab.connect("w2"));

    // Land one entry first so entry #1 is already settled for `queue wait 1`.
    lab.set_line(&w1, "f.txt", 2, "first");
    assert!(landed(&lab.ok(&w1, &["land"])));
    lab.settle();

    let st_out = lab.root.join("follow-status.json");
    let pub_out = lab.root.join("follow-publish.json");
    let other_out = lab.root.join("follow-other-status.json");
    let wait_out = lab.root.join("follow-wait.json");
    let script = lab.root.join("follow-probe.sh");
    let aigit = common::AIGIT;

    // Configure followCommand on w2 that probes status/publish on w2 (locked!),
    // status on w1 (different lock -> succeeds!), and queue wait 1 (queue.lock released -> succeeds!).
    let body = format!(
        "#!/bin/sh\n\
         cat > /dev/null\n\
         '{aigit}' -C '{w2}' --json status --no-plugins > '{st}' 2>&1 || true\n\
         '{aigit}' -C '{w2}' --json publish > '{pub}' 2>&1 || true\n\
         '{aigit}' -C '{w1}' --json status --no-plugins > '{other}' 2>&1 || true\n\
         '{aigit}' -C '{repo}' --json queue wait 1 --timeout 10 > '{wait}' 2>&1 || true\n\
         exit 1\n",
        w2 = w2.display(),
        w1 = w1.display(),
        repo = repo.display(),
        st = st_out.display(),
        pub = pub_out.display(),
        other = other_out.display(),
        wait = wait_out.display(),
    );
    aigit_core::platform::write_shell_script(&script, &body).unwrap();
    lab.git(&repo, &["config", "extensions.worktreeConfig", "true"]);
    lab.git(
        &w2,
        &[
            "config",
            "--worktree",
            "aigit.followCommand",
            script.to_str().unwrap(),
        ],
    );
    lab.git(&repo, &["config", "aigit.followTimeout", "10"]);

    lab.set_line(&w1, "f.txt", 3, "second");
    lab.quiet(&w1, &["land", "--no-wait"]);

    let start = Instant::now();
    lab.quiet(&repo, &["queue", "run"]);
    assert!(
        start.elapsed() < Duration::from_secs(6),
        "followCommand matrix must fail immediately, not hit followTimeout (took {:?})",
        start.elapsed()
    );

    let st = read_json(&st_out);
    assert_eq!(
        st["error"], "nested",
        "status on same dir in followCommand: {st}"
    );
    assert!(
        st["message"]
            .as_str()
            .unwrap_or("")
            .contains("aigit-work.lock"),
        "{st}"
    );
    let pb = read_json(&pub_out);
    assert_eq!(
        pb["error"], "nested",
        "publish on same dir in followCommand: {pb}"
    );
    assert!(
        pb["message"]
            .as_str()
            .unwrap_or("")
            .contains("aigit-work.lock"),
        "{pb}"
    );
    let other = read_json(&other_out);
    assert_eq!(
        other["ok"], true,
        "status on a different workdir in followCommand must succeed: {other}"
    );
    let wt = read_json(&wait_out);
    assert_eq!(
        wt["ok"], true,
        "queue wait on settled entry in followCommand must succeed: {wt}"
    );
}

#[test]
fn stage_cancel_hook_releases_workdir_lock_across_close_new_and_abandon() {
    let lab = Lab::new("nested-cancel");
    let repo = lab.repo();
    lab.git(&repo, &["config", "aigit.hookTimeout", "10"]);

    let st_out = lab.root.join("cancel-status.json");
    let pub_out = lab.root.join("cancel-publish.json");
    let wait_out = lab.root.join("cancel-wait.json");
    let target_file = lab.root.join("cancel-target");
    let aigit = common::AIGIT;

    // Plugin answers `pending` with `ask_cancel: true` on land, and on `stage: "cancel"`
    // runs status, publish (on the same workdir!), and queue wait (on the waiting entry),
    // then allows the cancel.
    let plugin_body = format!(
        "in=$(cat)\n\
         case \"$in\" in\n\
           *'\"stage\":\"cancel\"'*)\n\
             dir=$(cat '{target}')\n\
             eid=$(printf '%s' \"$in\" | sed -n 's/.*\"entry\":\\([0-9]*\\).*/\\1/p')\n\
             '{aigit}' -C \"$dir\" --json status --no-plugins > '{st}' 2>&1 || true\n\
             '{aigit}' -C \"$dir\" --json publish > '{pub}' 2>&1 || true\n\
             '{aigit}' -C '{repo}' --json queue wait \"$eid\" --timeout 5 > '{wait}' 2>&1 || true\n\
             echo '{{\"decision\":\"allow\"}}'\n\
             exit 0\n\
             ;;\n\
           *)\n\
             echo '{{\"decision\":\"pending\",\"reason\":\"remote\",\"ask_cancel\":true}}'\n\
             exit 0\n\
             ;;\n\
         esac\n",
        target = target_file.display(),
        repo = repo.display(),
        st = st_out.display(),
        pub = pub_out.display(),
        wait = wait_out.display(),
    );
    lab.plugin("gate", &plugin_body);
    lab.quiet(&repo, &["plugin", "add", "gate", "--pre-land"]);

    for (name, cmd) in [
        ("w-close", &["close"][..]),
        ("w-new", &["new", "next"][..]),
        ("w-abandon", &["abandon"][..]),
    ] {
        let w = lab.connect(name);
        fs::write(&target_file, w.to_str().unwrap()).unwrap();
        lab.set_line(&w, "f.txt", 2, name);
        lab.quiet(&w, &["land", "--no-wait"]);
        lab.quiet(&repo, &["queue", "run"]);

        let _ = fs::remove_file(&st_out);
        let _ = fs::remove_file(&pub_out);
        let _ = fs::remove_file(&wait_out);

        let start = Instant::now();
        let r = lab.quiet(&w, cmd);
        assert!(
            start.elapsed() < Duration::from_secs(6),
            "{name} ({cmd:?}) deadlocked in stage:cancel (took {:?}): {r}",
            start.elapsed()
        );

        let st = read_json(&st_out);
        assert_eq!(
            st["ok"], true,
            "{name}: status in cancel hook must succeed: {st}"
        );
        let pb = read_json(&pub_out);
        assert_eq!(
            pb["ok"], true,
            "{name}: publish in cancel hook must succeed: {pb}"
        );
        let wt = read_json(&wait_out);
        // Entry is manual `waiting` (auto: false), so queue wait returns immediately with entry state waiting.
        assert_eq!(
            wt["entry"]["state"], "waiting",
            "{name}: queue wait in cancel hook must return immediately without nested/timeout: {wt}"
        );
    }
}

#[test]
fn on_event_exports_event_lock_and_allows_status_publish_and_plugin_run() {
    let lab = Lab::new("nested-on-event");
    let repo = lab.repo();
    let w = lab.connect("w");

    let env_out = lab.root.join("on-event-locks.txt");
    let st_out = lab.root.join("on-event-status.json");
    let run_out = lab.root.join("on-event-plugin-run.json");
    let aigit = common::AIGIT;

    let body = format!(
        "cat > /dev/null\n\
         printf '%s' \"${{AIGIT_LOCKS:-}}\" > '{env}'\n\
         '{aigit}' -C '{w}' --json status --no-plugins > '{st}' 2>&1 || true\n\
         '{aigit}' -C '{repo}' --json plugin run > '{run}' 2>&1 || true\n\
         exit 0\n",
        env = env_out.display(),
        w = w.display(),
        repo = repo.display(),
        st = st_out.display(),
        run = run_out.display(),
    );
    lab.plugin("watcher", &body);
    lab.quiet(&repo, &["plugin", "add", "watcher", "--on-event"]);

    lab.set_line(&w, "f.txt", 2, "trigger-event");
    lab.quiet(&w, &["publish"]);

    let start = Instant::now();
    lab.quiet(&repo, &["plugin", "run"]);
    assert!(
        start.elapsed() < Duration::from_secs(6),
        "on-event matrix must not block (took {:?})",
        start.elapsed()
    );

    let locks_env = fs::read_to_string(&env_out).unwrap();
    assert!(
        locks_env.contains("event.lock"),
        "on-event must receive event.lock in AIGIT_LOCKS: {locks_env}"
    );
    let st = read_json(&st_out);
    assert_eq!(st["ok"], true, "status in on-event must succeed: {st}");
    let pr = read_json(&run_out);
    assert_eq!(pr["ok"], true, "nested plugin run must return fast: {pr}");
    assert_eq!(pr["running"], true, "{pr}");
}
