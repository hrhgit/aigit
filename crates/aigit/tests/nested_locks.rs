//! Lock-layer nested-invocation guard (`AIGIT_LOCKS`)
//! (`docs/core/main-branch.md`, W10).
//!
//! Covers `{pre-land, followCommand, on-event}` × `{status, publish, queue wait, plugin run}`:
//! every combination must either succeed immediately or fail immediately with
//! `nested` naming the held lock and holder PID — never wait until timeout.

use crate::common::{self, Lab, landed};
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
    let aigit = common::aigit_bin();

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
        msg.contains("runner.lock") && msg.contains("PID"),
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
    let aigit = common::aigit_bin();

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

fn exported_lock_paths(raw: &str) -> Vec<String> {
    serde_json::from_str::<Vec<Value>>(raw.trim())
        .unwrap_or_else(|e| panic!("bad AIGIT_LOCKS `{raw}`: {e}"))
        .into_iter()
        .filter_map(|item| item["path"].as_str().map(str::to_string))
        .collect()
}

fn peer_event_lock_free(lab: &Lab) -> bool {
    let Ok(entries) = fs::read_dir(lab.data().join("event-locks")) else {
        return false;
    };
    let Some(path) = entries.flatten().find_map(|entry| {
        let name = entry.file_name();
        let name = name.to_str()?;
        (name.starts_with("p-peer-") && name.ends_with(".event.lock")).then(|| entry.path())
    }) else {
        return false;
    };
    fs::File::options()
        .read(true)
        .open(path)
        .is_ok_and(|file| file.try_lock_shared().is_ok())
}

#[test]
fn on_event_exports_subscriber_lock_and_allows_status_publish_and_plugin_run() {
    let lab = Lab::new("nested-on-event");
    let repo = lab.repo();
    let w = lab.connect("w");

    let env_out = lab.root.join("on-event-locks.txt");
    let st_out = lab.root.join("on-event-status.json");
    let run_out = lab.root.join("on-event-plugin-run.json");
    let aigit = common::aigit_bin();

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
    let paths = exported_lock_paths(&locks_env);
    assert!(
        paths.iter().any(|p| {
            let path = Path::new(p);
            path.parent().and_then(|d| d.file_name()) == Some("event-locks".as_ref())
                && path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.starts_with("p-watcher-") && n.ends_with(".event.lock"))
        }),
        "on-event must export watcher's own per-subscriber lock under event-locks/: {locks_env}"
    );
    assert!(
        !paths
            .iter()
            .any(|p| Path::new(p).file_name() == Some("event.lock".as_ref())),
        "callback inherited an unexpected global event.lock: {locks_env}"
    );
    let st = read_json(&st_out);
    assert_eq!(st["ok"], true, "status in on-event must succeed: {st}");
    let pr = read_json(&run_out);
    assert_eq!(pr["ok"], true, "nested plugin run must return fast: {pr}");
    assert_eq!(pr["running"], true, "{pr}");
}

#[test]
fn on_event_nested_plugin_run_serves_idle_peer_without_exporting_peer_lock() {
    let lab = Lab::new("nested-on-event-peer");
    let repo = lab.repo();
    let w = lab.connect("w");
    let aigit = common::aigit_bin();

    let peer_out = lab.root.join("peer-events.log");
    let entered = lab.root.join("w-entered");
    let go = lab.root.join("w-go");
    let env2 = lab.root.join("w2-locks.txt");
    let run2 = lab.root.join("w2-run.json");
    let body = format!(
        "cat > /dev/null\n\
         if [ ! -e '{entered}' ]; then\n\
           printf '%s' \"${{AIGIT_LOCKS:-}}\" > '{env2}'\n\
           touch '{entered}'\n\
           n=0\n\
           while [ ! -e '{go}' ] && [ $n -lt 400 ]; do sleep 0.05; n=$((n+1)); done\n\
           '{aigit}' -C '{repo}' --json plugin run > '{run2}' 2>&1 || true\n\
         fi\n\
         exit 0\n",
        entered = entered.display(),
        env2 = env2.display(),
        go = go.display(),
        aigit = aigit,
        repo = repo.display(),
        run2 = run2.display(),
    );
    lab.plugin("watcher", &body);
    lab.quiet(&repo, &["plugin", "add", "watcher", "--on-event"]);
    lab.plugin("peer", &format!("cat >> '{}'", peer_out.display()));
    lab.quiet(&repo, &["plugin", "add", "peer", "--on-event"]);

    lab.set_line(&w, "f.txt", 3, "second-event");
    lab.quiet(&w, &["publish"]);
    std::thread::scope(|scope| {
        let h = scope.spawn(|| lab.quiet(&repo, &["plugin", "run"]));
        lab.wait_until("watcher paused and peer done batch 1", || {
            entered.exists() && fs::read_to_string(&peer_out).is_ok_and(|s| !s.is_empty())
        });
        let mut idle_rounds = 0;
        lab.wait_until("peer callback lock released", || {
            idle_rounds = if peer_event_lock_free(&lab) {
                idle_rounds + 1
            } else {
                0
            };
            idle_rounds >= 2
        });
        lab.set_line(&w, "f.txt", 4, "third-event");
        lab.quiet(&w, &["publish"]);
        fs::write(&go, "").unwrap();
        let _ = h.join().unwrap();
    });
    let paths = exported_lock_paths(&fs::read_to_string(&env2).unwrap());
    assert!(
        paths.iter().any(|p| p.contains("p-watcher-")),
        "watcher must export its own lock: {paths:?}"
    );
    assert!(
        !paths.iter().any(|p| p.contains("p-peer-")),
        "watcher must not export sibling peer's lock: {paths:?}"
    );
    let pr = read_json(&run2);
    assert_eq!(pr["ok"], true, "{pr}");
    assert_eq!(pr["running"], true, "{pr}");
    assert!(
        pr["told"]["aigit-peer"].as_u64().unwrap_or(0) >= 1,
        "nested plugin run must deliver to idle peer: {pr}"
    );
    lab.wait_idle();
}

#[test]
fn corrupt_aigit_locks_env_fails_fast_with_nested() {
    let lab = Lab::new("nested-corrupt-env");
    let repo = lab.repo();
    let w = lab.connect("w");
    lab.set_line(&w, "f.txt", 2, "edit-with-corrupt-env");

    let start = Instant::now();
    let pub_res = lab.run(
        &w,
        &["publish"],
        &[("AIGIT_LOCKS", "not-valid-json"), ("AIGIT_NO_RUNNER", "1")],
        None,
    );
    assert_ne!(pub_res.code, 0, "{}", pub_res.out);
    assert_eq!(pub_res.json["error"], "nested", "{}", pub_res.out);

    let wait_res = lab.run(
        &repo,
        &["queue", "wait", "1", "--timeout", "10"],
        &[("AIGIT_LOCKS", "{truncated"), ("AIGIT_NO_RUNNER", "1")],
        None,
    );
    assert_ne!(wait_res.code, 0, "{}", wait_res.out);
    assert_eq!(wait_res.json["error"], "nested", "{}", wait_res.out);
    assert!(
        start.elapsed() < Duration::from_secs(5),
        "corrupt AIGIT_LOCKS must fail fast, not wait for timeout (took {:?})",
        start.elapsed()
    );
}
