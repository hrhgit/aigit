//! Multi-subscriber busy-kick suppression and real `aigit.eventTimeout`
//! isolation (`docs/plan-local/dispatch.md`, `docs/plugins/on-event.md`,
//! #70, #71, #73, #170).
use crate::common::Lab;
use crate::{barrier_script, has_version, keeper, kept, listed, wait_all_event_locks_free, work};
use serde_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

struct BarrierSub {
    entered: PathBuf,
    go: PathBuf,
    done: PathBuf,
    calls: PathBuf,
}

fn register_barrier_sub(lab: &Lab, name: &str) -> BarrierSub {
    let entered = lab.root.join(format!("{name}-entered"));
    let go = lab.root.join(format!("{name}-go"));
    let done = lab.root.join(format!("{name}-done"));
    let calls = lab.root.join(format!("{name}-calls"));
    let out = lab.root.join(name);
    let script = format!(
        "echo hit >> '{}'\n{}",
        calls.display(),
        barrier_script(&entered, &go, &done, &out, 0)
    );
    lab.plugin(name, &script);
    lab.quiet(&lab.repo(), &["plugin", "add", name, "--on-event"]);
    BarrierSub {
        entered,
        go,
        done,
        calls,
    }
}

fn register_counting_keeper(lab: &Lab, name: &str) -> PathBuf {
    let calls = lab.root.join(format!("{name}-calls"));
    let out = lab.root.join(name);
    let script = format!(
        "[ \"$1\" = on-event ] || exit 9\necho hit >> '{}'\ncat >> '{}'",
        calls.display(),
        out.display()
    );
    lab.plugin(name, &script);
    lab.quiet(&lab.repo(), &["plugin", "add", name, "--on-event"]);
    calls
}

struct TimeoutOnceSub {
    entered: PathBuf,
    survived: PathBuf,
    calls: PathBuf,
}

fn register_timeout_once_sub(lab: &Lab, name: &str) -> TimeoutOnceSub {
    let entered = lab.root.join(format!("{name}-entered"));
    let survived = lab.root.join(format!("{name}-survived"));
    let calls = lab.root.join(format!("{name}-calls"));
    let raw = lab.root.join(format!("{name}-raw"));
    let recovered = lab.root.join(format!("{name}-recovered"));
    let script = format!(
        "[ \"$1\" = on-event ] || exit 9\n\
         echo hit >> '{calls}'\n\
         if [ ! -e '{entered}' ]; then\n\
           cat >> '{raw}'\n\
           touch '{entered}'\n\
           sleep 30\n\
           touch '{survived}'\n\
           exit 0\n\
         fi\n\
         cat >> '{recovered}'\n\
         exit 0",
        calls = calls.display(),
        entered = entered.display(),
        raw = raw.display(),
        survived = survived.display(),
        recovered = recovered.display(),
    );
    lab.plugin(name, &script);
    lab.quiet(&lab.repo(), &["plugin", "add", name, "--on-event"]);
    TimeoutOnceSub {
        entered,
        survived,
        calls,
    }
}

fn cli_val(lab: &Lab, key: &str) -> Option<String> {
    let db = rusqlite::Connection::open(lab.data().join("cli").join("state.db")).ok()?;
    db.query_row("SELECT value FROM state WHERE key=?1", [key], |r| r.get(0))
        .ok()
        .filter(|s: &String| !s.is_empty())
}

fn seen_seq(lab: &Lab, name: &str) -> i64 {
    cli_val(lab, &format!("event_seen:{name}"))
        .unwrap_or_else(|| panic!("missing event_seen:{name}"))
        .parse()
        .unwrap()
}

fn last_event_seq(lab: &Lab) -> i64 {
    lab.events()
        .last()
        .and_then(|e| e["seq"].as_i64())
        .expect("at least one event")
}

fn publish_version(lab: &Lab, dir: &Path, line: usize, text: &str, quiet: bool) -> String {
    lab.set_line(dir, "f.txt", line, text);
    let out = if quiet {
        lab.quiet(dir, &["publish"])
    } else {
        lab.ok(dir, &["publish"])
    };
    out["published"].as_str().unwrap().to_string()
}

fn line_count(path: &Path) -> usize {
    fs::read_to_string(path).unwrap_or_default().lines().count()
}

fn tmp_names(lab: &Lab) -> Vec<String> {
    fs::read_dir(lab.data().join("tmp"))
        .ok()
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect()
}

fn subscriber_lock_busy(lab: &Lab, name: &str) -> bool {
    let prefix = format!("p-{name}-");
    let Ok(entries) = fs::read_dir(lab.data().join("event-locks")) else {
        return false;
    };
    entries.flatten().any(|entry| {
        let matches = entry
            .file_name()
            .to_str()
            .is_some_and(|s| s.starts_with(&prefix) && s.ends_with(".event.lock"));
        if !matches {
            return false;
        }
        fs::File::options()
            .read(true)
            .open(entry.path())
            .or_else(|_| fs::File::options().write(true).open(entry.path()))
            .is_ok_and(|f| matches!(f.try_lock_shared(), Err(std::fs::TryLockError::WouldBlock)))
    })
}

fn version_count(events: &[Value], commit: &str) -> usize {
    events
        .iter()
        .filter(|e| e["kind"] == "version" && e["data"]["version"] == commit)
        .count()
}

fn assert_strictly_increasing_versions(events: &[Value], expected: &[&str]) {
    let seqs: Vec<i64> = events.iter().filter_map(|e| e["seq"].as_i64()).collect();
    assert!(
        seqs.windows(2).all(|w| w[0] < w[1]),
        "events out of order or duplicated: {seqs:?}"
    );
    for commit in expected {
        assert_eq!(
            version_count(events, commit),
            1,
            "missing or duplicate version {commit}"
        );
    }
}

fn assert_single_non_empty_plugin_log(lab: &Lab) {
    let log_path = lab.data().join("plugin.log");
    lab.wait_until("detached plugin run writes summary line", || {
        fs::read_to_string(&log_path).is_ok_and(|s| !s.trim().is_empty())
    });
    let said = fs::read_to_string(&log_path).unwrap();
    assert_eq!(
        said.lines().count(),
        1,
        "expected exactly one detached plugin run line: {said:?}"
    );
    assert!(
        !said.contains("已经有一个"),
        "unexpected redundant busy worker in plugin.log: {said:?}"
    );
}

fn assert_slow_timed_out_unconfirmed(
    lab: &Lab,
    slow: &TimeoutOnceSub,
    slow_res: &Value,
    initial_slow_seen: i64,
    v1: &str,
    timeout_secs: u64,
) {
    assert!(
        !slow.survived.exists(),
        "slow must be terminated by aigit.eventTimeout, not exit on its own"
    );
    assert_eq!(slow_res["running"], false, "{slow_res}");
    assert_eq!(slow_res["told"]["aigit-slow"], 0, "{slow_res}");
    assert!(slow_res["told"]["aigit-fast"].as_u64().unwrap_or(0) >= 1);
    assert_eq!(
        seen_seq(lab, "slow"),
        initial_slow_seen,
        "slow timeout must NOT confirm or advance event_seen cursor"
    );
    assert!(has_version(&kept(lab, "slow-raw"), v1));
    assert!(tmp_names(lab).is_empty(), "{:?}", tmp_names(lab));

    let slow_row = listed(lab, "slow");
    assert_eq!(slow_row["failed"]["tries"], 1, "{slow_row}");
    assert!(
        slow_row["failed"]["seq"].as_i64().unwrap_or(0) > initial_slow_seen,
        "{slow_row}"
    );
    let expected_why = format!("超过 {timeout_secs} 秒没有结束，已终止");
    assert!(
        slow_row["failed"]["why"]
            .as_str()
            .unwrap_or("")
            .contains(&expected_why),
        "{slow_row}"
    );
    assert_eq!(
        slow_row["behind"].as_i64(),
        Some(last_event_seq(lab) - initial_slow_seen),
        "{slow_row}"
    );
    let fast_row = listed(lab, "fast");
    assert!(fast_row["failed"].is_null(), "{fast_row}");
    assert_eq!(fast_row["behind"], 0, "{fast_row}");
}

fn assert_timeout_backoff_and_recovery(
    lab: &Lab,
    dir: &Path,
    slow: &TimeoutOnceSub,
    initial_slow_seen: i64,
    versions: [&str; 3],
) {
    let repo = lab.repo();
    let v4 = publish_version(lab, dir, 5, "v4", false);
    lab.wait_until("fast receives v4 while slow backs off", || {
        has_version(&kept(lab, "fast"), &v4)
    });
    wait_all_event_locks_free(lab);
    assert_eq!(line_count(&slow.calls), 1);
    assert_eq!(seen_seq(lab, "slow"), initial_slow_seen);

    lab.git(&repo, &["config", "aigit.eventRetry", "0"]);
    let retried = lab.quiet(&repo, &["plugin", "run"]);
    assert_eq!(retried["running"], false, "{retried}");
    wait_all_event_locks_free(lab);

    assert_eq!(line_count(&slow.calls), 2);
    let (slow_ev, fast_ev) = (kept(lab, "slow-recovered"), kept(lab, "fast"));
    assert_eq!(slow_ev, fast_ev);
    assert_strictly_increasing_versions(&slow_ev, &[versions[0], versions[1], versions[2], &v4]);
    let last = last_event_seq(lab);
    assert_eq!(seen_seq(lab, "slow"), last);
    assert_eq!(seen_seq(lab, "fast"), last);
    assert!(listed(lab, "slow")["failed"].is_null());
    assert_eq!(listed(lab, "slow")["behind"], 0);
    assert!(tmp_names(lab).is_empty(), "{:?}", tmp_names(lab));
}

#[test]
fn two_busy_subscribers_skip_empty_kick_until_one_becomes_idle() {
    let lab = Lab::new("dispatch-two-busy-no-kick");
    let repo = lab.repo();
    let dir = work(&lab, "a", 2);
    let alpha = register_barrier_sub(&lab, "alpha");
    let beta = register_barrier_sub(&lab, "beta");

    let v1 = publish_version(&lab, &dir, 2, "v1", true);
    let (v2, v3, v4) = std::thread::scope(|scope| {
        let worker = scope.spawn(|| lab.quiet(&repo, &["plugin", "run"]));
        lab.wait_until("both alpha and beta pause at barriers", || {
            alpha.entered.exists() && beta.entered.exists()
        });
        assert!(!alpha.done.exists() && !beta.done.exists());
        assert!(!lab.data().join("plugin.log").exists());

        // New events arrive while BOTH subscribers are busy: kick must NOT spawn an empty worker.
        let v2 = publish_version(&lab, &dir, 3, "v2", false);
        let v3 = publish_version(&lab, &dir, 4, "v3", false);
        assert!(
            !lab.data().join("plugin.log").exists(),
            "kick must not spawn detached plugin run while both subscribers are busy"
        );
        let busy = lab.quiet(&repo, &["plugin", "run"]);
        assert_eq!(busy["running"], true, "{busy}");
        assert_eq!(busy["told"], json!({}), "{busy}");
        assert_eq!(line_count(&alpha.calls), 1);
        assert_eq!(line_count(&beta.calls), 1);
        assert!(!alpha.done.exists() && !beta.done.exists());

        // Release alpha only: alpha catches up v2 and v3 inside its own worker without spawning.
        fs::write(&alpha.go, "").unwrap();
        lab.wait_until("alpha catches up v2 and v3 via recheck", || {
            has_version(&kept(&lab, "alpha"), &v3)
        });
        assert!(
            !lab.data().join("plugin.log").exists(),
            "alpha recheck must not spawn detached plugin run"
        );
        assert!(!beta.done.exists() && line_count(&beta.calls) == 1);

        // Positive control: adding an idle subscriber while beta stays busy DOES kick one worker.
        keeper(&lab, "gamma");
        let v4 = publish_version(&lab, &dir, 5, "v4", false);
        assert!(
            lab.data().join("plugin.log").exists(),
            "kick must spawn when an idle subscriber is owed v4"
        );
        lab.wait_until("idle gamma and alpha receive v4 while beta paused", || {
            has_version(&kept(&lab, "gamma"), &v4) && has_version(&kept(&lab, "alpha"), &v4)
        });
        assert!(!beta.done.exists() && line_count(&beta.calls) == 1);

        fs::write(&beta.go, "").unwrap();
        let res = worker.join().unwrap();
        assert_eq!(res["running"], false, "{res}");
        (v2, v3, v4)
    });

    lab.wait_until("beta catches up through v4", || {
        has_version(&kept(&lab, "beta"), &v4)
    });
    wait_all_event_locks_free(&lab);
    assert_single_non_empty_plugin_log(&lab);

    let (a_ev, b_ev) = (kept(&lab, "alpha"), kept(&lab, "beta"));
    assert_eq!(a_ev, b_ev);
    assert_strictly_increasing_versions(&a_ev, &[&v1, &v2, &v3, &v4]);
    let last = last_event_seq(&lab);
    assert_eq!(seen_seq(&lab, "alpha"), last);
    assert_eq!(seen_seq(&lab, "beta"), last);
    assert_eq!(seen_seq(&lab, "gamma"), last);
}

#[test]
fn two_busy_subscribers_autokick_logs_single_worker_without_empty_run() {
    let lab = Lab::new("dispatch-two-busy-autokick");
    let dir = work(&lab, "a", 2);
    let alpha = register_barrier_sub(&lab, "alpha");
    let beta = register_barrier_sub(&lab, "beta");

    let v1 = publish_version(&lab, &dir, 2, "v1", false);
    lab.wait_until("auto-kicked worker pauses both alpha and beta", || {
        alpha.entered.exists() && beta.entered.exists()
    });
    assert!(!alpha.done.exists() && !beta.done.exists());

    let v2 = publish_version(&lab, &dir, 3, "v2", false);
    let v3 = publish_version(&lab, &dir, 4, "v3", false);
    assert!(!alpha.done.exists() && !beta.done.exists());
    assert_eq!(line_count(&alpha.calls), 1);
    assert_eq!(line_count(&beta.calls), 1);

    fs::write(&alpha.go, "").unwrap();
    fs::write(&beta.go, "").unwrap();
    lab.wait_until("both subscribers catch up through v3", || {
        has_version(&kept(&lab, "alpha"), &v3) && has_version(&kept(&lab, "beta"), &v3)
    });
    wait_all_event_locks_free(&lab);
    assert_single_non_empty_plugin_log(&lab);

    let (a_ev, b_ev) = (kept(&lab, "alpha"), kept(&lab, "beta"));
    assert_eq!(a_ev, b_ev);
    assert_strictly_increasing_versions(&a_ev, &[&v1, &v2, &v3]);
    let last = last_event_seq(&lab);
    assert_eq!(seen_seq(&lab, "alpha"), last);
    assert_eq!(seen_seq(&lab, "beta"), last);
}

#[test]
fn two_subscribers_busy_in_separate_workers_skip_redundant_kick() {
    let lab = Lab::new("dispatch-two-workers-busy");
    let repo = lab.repo();
    let dir = work(&lab, "a", 2);
    let alpha = register_barrier_sub(&lab, "alpha");
    let v1 = publish_version(&lab, &dir, 2, "v1", true);

    let (v2, v3) = std::thread::scope(|scope| {
        let w1 = scope.spawn(|| lab.quiet(&repo, &["plugin", "run"]));
        lab.wait_until("worker 1 pauses alpha on v1", || alpha.entered.exists());

        let beta = register_barrier_sub(&lab, "beta");
        let v2 = publish_version(&lab, &dir, 3, "v2", true);
        let w2 = scope.spawn(|| lab.quiet(&repo, &["plugin", "run"]));
        lab.wait_until("worker 2 pauses beta on v2", || beta.entered.exists());
        assert!(!alpha.done.exists() && !beta.done.exists());
        assert!(!lab.data().join("plugin.log").exists());

        // Both subscribers are now busy in two distinct `plugin run` processes.
        let v3 = publish_version(&lab, &dir, 4, "v3", false);
        assert!(
            !lab.data().join("plugin.log").exists(),
            "kick must not spawn a 3rd detached worker while two separate workers hold all subscribers"
        );
        let busy = lab.quiet(&repo, &["plugin", "run"]);
        assert_eq!(busy["running"], true, "{busy}");
        assert_eq!(busy["told"], json!({}), "{busy}");
        assert_eq!(line_count(&alpha.calls), 1);
        assert_eq!(line_count(&beta.calls), 1);

        fs::write(&alpha.go, "").unwrap();
        fs::write(&beta.go, "").unwrap();
        let r1 = w1.join().unwrap();
        let r2 = w2.join().unwrap();
        assert_eq!(r1["running"], false, "{r1}");
        assert_eq!(r2["running"], true, "{r2}");
        (v2, v3)
    });

    wait_all_event_locks_free(&lab);
    assert!(
        !lab.data().join("plugin.log").exists(),
        "no detached worker should ever have been spawned"
    );
    let (a_ev, b_ev) = (kept(&lab, "alpha"), kept(&lab, "beta"));
    assert_strictly_increasing_versions(&a_ev, &[&v1, &v2, &v3]);
    assert_eq!(version_count(&b_ev, &v1), 0, "beta registered after v1");
    assert_strictly_increasing_versions(&b_ev, &[&v2, &v3]);
    let last = last_event_seq(&lab);
    assert_eq!(seen_seq(&lab, "alpha"), last);
    assert_eq!(seen_seq(&lab, "beta"), last);
}

#[test]
fn slow_event_timeout_unconfirmed_while_fast_receives_two_batches_before_exit() {
    const TIMEOUT_SECS: u64 = 4;
    let lab = Lab::new("dispatch-slow-timeout-fast-two-batches");
    let repo = lab.repo();
    lab.git(
        &repo,
        &["config", "aigit.eventTimeout", &TIMEOUT_SECS.to_string()],
    );
    lab.git(&repo, &["config", "aigit.eventRetry", "3600"]);
    let dir = work(&lab, "a", 2);

    let slow = register_timeout_once_sub(&lab, "slow");
    let fast_calls = register_counting_keeper(&lab, "fast");
    let initial_slow_seen = seen_seq(&lab, "slow");

    let v1 = publish_version(&lab, &dir, 2, "v1", true);
    let started = Instant::now();
    let (v2, v3, slow_res) = std::thread::scope(|scope| {
        let slow_worker = scope.spawn(|| lab.quiet(&repo, &["plugin", "run"]));
        lab.wait_until("slow enters timeout wait and fast finishes batch 1", || {
            slow.entered.exists()
                && has_version(&kept(&lab, "fast"), &v1)
                && !subscriber_lock_busy(&lab, "fast")
        });

        // Two consecutive batches delivered to fast BEFORE slow exits on aigit.eventTimeout.
        let v2 = publish_version(&lab, &dir, 3, "v2", false);
        lab.wait_until("fast receives batch 2 while slow still timing out", || {
            has_version(&kept(&lab, "fast"), &v2) && !subscriber_lock_busy(&lab, "fast")
        });
        let v3 = publish_version(&lab, &dir, 4, "v3", false);
        lab.wait_until("fast receives batch 3 while slow still timing out", || {
            has_version(&kept(&lab, "fast"), &v3)
        });

        assert!(
            !slow_worker.is_finished(),
            "slow exited before fast received consecutive batches (elapsed {:?})",
            started.elapsed()
        );
        assert!(
            subscriber_lock_busy(&lab, "slow"),
            "slow subscriber lock must still be held before eventTimeout fires"
        );
        assert!(
            cli_val(&lab, "event_failed:slow").is_none(),
            "slow must not have recorded failure before timeout expires"
        );
        assert_eq!(seen_seq(&lab, "slow"), initial_slow_seen);
        assert!(!slow.survived.exists());
        assert_eq!(line_count(&fast_calls), 3);
        assert_eq!(line_count(&slow.calls), 1);

        let slow_res = slow_worker.join().unwrap();
        (v2, v3, slow_res)
    });

    assert!(
        started.elapsed() < Duration::from_secs(15),
        "slow did not stop at aigit.eventTimeout={TIMEOUT_SECS}s: {:?}",
        started.elapsed()
    );
    wait_all_event_locks_free(&lab);
    assert_slow_timed_out_unconfirmed(&lab, &slow, &slow_res, initial_slow_seen, &v1, TIMEOUT_SECS);
    assert_timeout_backoff_and_recovery(&lab, &dir, &slow, initial_slow_seen, [&v1, &v2, &v3]);
}
