//! Per-subscriber ordered event delivery (`docs/plan-local/dispatch.md`,
//! `docs/plugins/on-event.md`, `docs/core/plugins.md`, #71, #73, #170).
mod busy_and_timeout;
#[path = "../common/mod.rs"]
mod common;
mod isolation;
mod lifecycle_races;
mod stress_races;

use common::Lab;
use serde_json::Value;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

pub(crate) fn work(lab: &Lab, name: &str, line: usize) -> PathBuf {
    let dir = lab.connect(name);
    lab.set_line(&dir, "f.txt", line, name);
    dir
}

pub(crate) fn keeper(lab: &Lab, name: &str) {
    let file = lab.root.join(name);
    let script = format!(
        "[ \"$1\" = on-event ] || exit 9\ncat >> '{}'",
        file.display()
    );
    lab.plugin(name, &script);
    lab.quiet(&lab.repo(), &["plugin", "add", name, "--on-event"]);
}

pub(crate) fn kept(lab: &Lab, name: &str) -> Vec<Value> {
    let lines = fs::read_to_string(lab.root.join(name)).unwrap_or_default();
    lines
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .collect()
}

pub(crate) fn has_version(events: &[Value], commit: &str) -> bool {
    events
        .iter()
        .any(|e| e["kind"] == "version" && e["data"]["version"] == commit)
}

pub(crate) fn wait_all_event_locks_free(lab: &Lab) {
    let locks_dir = lab.data().join("event-locks");
    lab.wait_until("all per-subscriber event locks released", || {
        let Ok(entries) = fs::read_dir(&locks_dir) else {
            return true;
        };
        entries.flatten().all(|entry| {
            fs::File::options()
                .write(true)
                .open(entry.path())
                .or_else(|_| fs::File::open(entry.path()))
                .map_or(true, |f| f.try_lock().is_ok())
        })
    });
    lab.wait_idle();
}

pub(crate) fn barrier_script(
    entered: &Path,
    go: &Path,
    done: &Path,
    out: &Path,
    exit_code: i32,
) -> String {
    format!(
        "[ \"$1\" = on-event ] || exit 9\n\
         if [ ! -e '{entered}' ]; then\n\
           touch '{entered}'\n\
           n=0\n\
           while [ ! -e '{go}' ] && [ $n -lt 600 ]; do sleep 0.05; n=$((n+1)); done\n\
           touch '{done}'\n\
           cat >> '{out}'\n\
           exit {exit_code}\n\
         fi\n\
         cat >> '{out}'\n\
         exit 0",
        entered = entered.display(),
        go = go.display(),
        done = done.display(),
        out = out.display(),
    )
}

pub(crate) fn listed(lab: &Lab, name: &str) -> Value {
    let all = lab.quiet(&lab.repo(), &["plugin", "ls"]);
    all["plugins"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .find(|row| row["name"] == name && row["point"] == "on-event")
        .unwrap_or(Value::Null)
}

fn wait_bounded(limit: Duration, what: &str, mut done: impl FnMut() -> bool) -> bool {
    let start = Instant::now();
    while !done() {
        if start.elapsed() >= limit {
            eprintln!("bounded wait timed out ({limit:?}): {what}");
            return false;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    true
}

#[test]
fn control_both_subscribers_receive_two_batches_in_order_when_unblocked() {
    let lab = Lab::new("dispatch-control");
    let dir = work(&lab, "a", 2);
    keeper(&lab, "alpha");
    keeper(&lab, "beta");

    let v1 = lab.ok(&dir, &["publish"])["published"]
        .as_str()
        .unwrap()
        .to_string();
    lab.wait_until("both receive batch 1", || {
        has_version(&kept(&lab, "alpha"), &v1) && has_version(&kept(&lab, "beta"), &v1)
    });

    lab.set_line(&dir, "f.txt", 3, "v2");
    let v2 = lab.ok(&dir, &["publish"])["published"]
        .as_str()
        .unwrap()
        .to_string();
    lab.wait_until("both receive batch 2", || {
        has_version(&kept(&lab, "alpha"), &v2) && has_version(&kept(&lab, "beta"), &v2)
    });
    wait_all_event_locks_free(&lab);

    let a_seqs: Vec<i64> = kept(&lab, "alpha")
        .iter()
        .filter_map(|e| e["seq"].as_i64())
        .collect();
    let b_seqs: Vec<i64> = kept(&lab, "beta")
        .iter()
        .filter_map(|e| e["seq"].as_i64())
        .collect();
    assert_eq!(a_seqs, b_seqs);
    assert!(a_seqs.windows(2).all(|w| w[0] < w[1]), "{a_seqs:?}");
}

// 170（续）：慢订阅者停在屏障时，快订阅者立即收到后续批次（自动唤醒与手动 plugin run 均不阻塞），
// 慢订阅者不会并发重入，放行后按序补齐全部事件。
#[test]
fn fast_subscriber_receives_second_batch_while_slow_is_paused_at_barrier() {
    let lab = Lab::new("dispatch-fast-batch2");
    let repo = lab.repo();
    let dir = work(&lab, "a", 2);
    let entered = lab.root.join("slow-entered");
    let go = lab.root.join("slow-go");
    let done = lab.root.join("slow-done");
    let slow_log = lab.root.join("slow");
    let slow_calls = lab.root.join("slow-calls");
    let slow_script = format!(
        "echo hit >> '{}'\n{}",
        slow_calls.display(),
        barrier_script(&entered, &go, &done, &slow_log, 0)
    );
    lab.plugin("slow", &slow_script);
    lab.quiet(&repo, &["plugin", "add", "slow", "--on-event"]);
    keeper(&lab, "fast");

    // Batch 1: slow pauses inside barrier, fast completes batch 1.
    let v1 = lab.ok(&dir, &["publish"])["published"]
        .as_str()
        .unwrap()
        .to_string();
    lab.wait_until("slow enters barrier and fast gets batch 1", || {
        entered.exists() && has_version(&kept(&lab, "fast"), &v1)
    });
    assert!(!done.exists(), "slow must still be blocked at barrier");

    // Batch 2: background kick must deliver v2 to fast while slow stays paused.
    lab.set_line(&dir, "f.txt", 3, "v2");
    let v2 = lab.ok(&dir, &["publish"])["published"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(
        wait_bounded(
            Duration::from_secs(30),
            "fast receives batch 2 while slow stays paused",
            || has_version(&kept(&lab, "fast"), &v2),
        ),
        "fast subscriber was blocked by slow subscriber on batch 2"
    );
    assert!(
        !done.exists(),
        "slow must still be paused when fast receives batch 2"
    );

    // Batch 3: manual `plugin run` delivers to idle fast while skipping busy slow.
    lab.set_line(&dir, "f.txt", 4, "v3");
    let v3 = lab.quiet(&dir, &["publish"])["published"]
        .as_str()
        .unwrap()
        .to_string();
    let manual = lab.quiet(&repo, &["plugin", "run"]);
    assert_eq!(manual["running"], true, "{manual}");
    assert!(
        manual["told"]["aigit-fast"].as_u64().unwrap_or(0) >= 1,
        "manual plugin run must deliver to idle fast: {manual}"
    );
    assert!(
        manual["told"].get("aigit-slow").is_none(),
        "busy slow must be skipped, not counted in told: {manual}"
    );
    assert!(has_version(&kept(&lab, "fast"), &v3));
    assert!(!done.exists(), "slow must still be paused after batch 3");
    assert_eq!(
        fs::read_to_string(&slow_calls)
            .unwrap_or_default()
            .lines()
            .count(),
        1,
        "slow must never be invoked concurrently"
    );

    // Release slow: slow catches up with v1, v2, v3 in strict order, no duplicates.
    fs::write(&go, "").unwrap();
    lab.wait_until("slow catches up through batch 3", || {
        has_version(&kept(&lab, "slow"), &v3)
    });
    wait_all_event_locks_free(&lab);

    let slow_ev = kept(&lab, "slow");
    let fast_ev = kept(&lab, "fast");
    assert_eq!(
        slow_ev, fast_ev,
        "slow and fast must receive identical ordered events"
    );
    let seqs: Vec<i64> = slow_ev.iter().filter_map(|e| e["seq"].as_i64()).collect();
    assert!(seqs.windows(2).all(|w| w[0] < w[1]), "{seqs:?}");
}

#[test]
fn failed_subscriber_backs_off_and_retries_without_blocking_peer() {
    let lab = Lab::new("dispatch-fail-backoff");
    let repo = lab.repo();
    lab.git(&repo, &["config", "aigit.eventRetry", "3600"]);
    let dir = work(&lab, "a", 2);
    let fail_flag = lab.root.join("fail-flaky");
    let tries_file = lab.root.join("flaky-tries");
    fs::write(&fail_flag, "").unwrap();
    let flaky_script = format!(
        "[ \"$1\" = on-event ] || exit 9\n\
         echo try >> '{}'\n\
         if [ -e '{}' ]; then echo boom >&2; exit 2; fi\n\
         cat >> '{}'",
        tries_file.display(),
        fail_flag.display(),
        lab.root.join("flaky").display(),
    );
    lab.plugin("flaky", &flaky_script);
    lab.quiet(&repo, &["plugin", "add", "flaky", "--on-event"]);
    keeper(&lab, "steady");

    let v1 = lab.quiet(&dir, &["publish"])["published"]
        .as_str()
        .unwrap()
        .to_string();
    lab.quiet(&repo, &["plugin", "run"]);
    assert!(has_version(&kept(&lab, "steady"), &v1));
    assert!(kept(&lab, "flaky").is_empty());
    assert_eq!(listed(&lab, "flaky")["failed"]["tries"], 1);
    assert_eq!(fs::read_to_string(&tries_file).unwrap().lines().count(), 1);

    // Batch 2 while flaky is in backoff: steady receives v2 immediately, flaky stays backed off.
    lab.set_line(&dir, "f.txt", 3, "v2");
    let v2 = lab.ok(&dir, &["publish"])["published"]
        .as_str()
        .unwrap()
        .to_string();
    lab.wait_until("steady gets v2 while flaky backs off", || {
        has_version(&kept(&lab, "steady"), &v2)
    });
    wait_all_event_locks_free(&lab);
    assert_eq!(
        fs::read_to_string(&tries_file).unwrap().lines().count(),
        1,
        "flaky must stay in backoff"
    );

    // Expire backoff and fix flaky: flaky receives both v1 and v2 in order, steady gets no dupes.
    fs::remove_file(&fail_flag).unwrap();
    lab.git(&repo, &["config", "aigit.eventRetry", "0"]);
    lab.quiet(&repo, &["plugin", "run"]);
    wait_all_event_locks_free(&lab);

    let flaky_ev = kept(&lab, "flaky");
    let steady_ev = kept(&lab, "steady");
    assert_eq!(flaky_ev, steady_ev);
    assert!(has_version(&flaky_ev, &v1) && has_version(&flaky_ev, &v2));
    assert!(listed(&lab, "flaky")["failed"].is_null());
}
