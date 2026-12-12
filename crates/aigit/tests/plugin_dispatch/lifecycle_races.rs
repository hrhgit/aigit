//! Lifecycle races: remove + re-add while old callback runs, filter widening,
//! unlock exit-window events, and crash before cursor confirmation.
use crate::common::Lab;
use crate::{barrier_script, has_version, keeper, kept, listed, wait_all_event_locks_free, work};
use std::fs;
use std::path::Path;

fn cli_val(lab: &Lab, key: &str) -> Option<String> {
    let db = rusqlite::Connection::open(lab.data().join("cli").join("state.db")).ok()?;
    db.query_row("SELECT value FROM state WHERE key=?1", [key], |r| r.get(0))
        .ok()
        .filter(|s: &String| !s.is_empty())
}

fn release_pause(dir: &Path) {
    let _ = fs::remove_file(dir.join("reached"));
    fs::write(dir.join("go"), "").unwrap();
}

#[test]
fn old_callback_cannot_confirm_or_poison_reinstalled_subscriber() {
    // Part A: old succeeding callback must neither deliver events from while removed
    // nor overwrite the new cursor; post-unlock recheck delivers events after re-add.
    let lab = Lab::new("dispatch-reinstall-ok");
    let repo = lab.repo();
    let dir = work(&lab, "a", 2);
    let entered = lab.root.join("p-entered");
    let go = lab.root.join("p-go");
    let done = lab.root.join("p-done");
    let out = lab.root.join("p");
    lab.plugin("p", &barrier_script(&entered, &go, &done, &out, 0));
    lab.quiet(&repo, &["plugin", "add", "p", "--on-event"]);

    let v1 = lab.quiet(&dir, &["publish"])["published"]
        .as_str()
        .unwrap()
        .to_string();
    std::thread::scope(|scope| {
        let h = scope.spawn(|| lab.quiet(&repo, &["plugin", "run"]));
        lab.wait_until("old callback enters barrier", || entered.exists());

        lab.quiet(&repo, &["plugin", "remove", "p", "--on-event"]);
        lab.set_line(&dir, "f.txt", 3, "while-off");
        let v2 = lab.quiet(&dir, &["publish"])["published"]
            .as_str()
            .unwrap()
            .to_string();
        lab.quiet(&repo, &["plugin", "add", "p", "--on-event"]);
        lab.set_line(&dir, "f.txt", 4, "after-readd");
        // Publish with runner enabled while old callback still holds p's lock.
        let v3 = lab.ok(&dir, &["publish"])["published"]
            .as_str()
            .unwrap()
            .to_string();

        fs::write(&go, "").unwrap();
        let _ = h.join().unwrap();

        // Post-unlock recheck must have delivered v3 automatically without another `plugin run`.
        let got = kept(&lab, "p");
        assert!(has_version(&got, &v1), "old callback saw v1: {got:?}");
        assert!(
            !has_version(&got, &v2),
            "reinstalled subscriber must NEVER receive v2 from while removed: {got:?}"
        );
        assert!(
            has_version(&got, &v3),
            "post-unlock recheck must deliver v3 under new registration: {got:?}"
        );
    });
    wait_all_event_locks_free(&lab);

    // Part B: old failing callback must NOT write event_failed backoff onto reinstalled subscriber.
    let lab2 = Lab::new("dispatch-reinstall-fail");
    let repo2 = lab2.repo();
    lab2.git(&repo2, &["config", "aigit.eventRetry", "3600"]);
    let dir2 = work(&lab2, "a", 2);
    let entered2 = lab2.root.join("q-entered");
    let go2 = lab2.root.join("q-go");
    let done2 = lab2.root.join("q-done");
    let out2 = lab2.root.join("q");
    lab2.plugin("q", &barrier_script(&entered2, &go2, &done2, &out2, 3));
    lab2.quiet(&repo2, &["plugin", "add", "q", "--on-event"]);

    lab2.quiet(&dir2, &["publish"]);
    std::thread::scope(|scope| {
        let h = scope.spawn(|| lab2.quiet(&repo2, &["plugin", "run"]));
        lab2.wait_until("old failing callback enters barrier", || entered2.exists());

        lab2.quiet(&repo2, &["plugin", "remove", "q", "--on-event"]);
        lab2.quiet(&repo2, &["plugin", "add", "q", "--on-event"]);
        lab2.set_line(&dir2, "f.txt", 3, "fresh-v2");
        let v2 = lab2.quiet(&dir2, &["publish"])["published"]
            .as_str()
            .unwrap()
            .to_string();

        fs::write(&go2, "").unwrap();
        let _ = h.join().unwrap();

        let row = listed(&lab2, "q");
        assert!(
            row["failed"].is_null(),
            "old failing callback must not poison reinstalled subscription: {row}"
        );
        assert!(
            has_version(&kept(&lab2, "q"), &v2),
            "reinstalled subscriber must deliver v2 without stale backoff"
        );
    });
    wait_all_event_locks_free(&lab2);
}

#[test]
fn filter_widening_during_callback_does_not_skip_newly_subscribed_events() {
    let lab = Lab::new("dispatch-filter-widen");
    let repo = lab.repo();
    let dir = work(&lab, "a", 2);
    let entered = lab.root.join("f-entered");
    let go = lab.root.join("f-go");
    let done = lab.root.join("f-done");
    let out = lab.root.join("f");
    lab.plugin("f", &barrier_script(&entered, &go, &done, &out, 0));
    lab.quiet(
        &repo,
        &["plugin", "add", "f", "--on-event", "--events", "version"],
    );

    lab.quiet(&dir, &["land", "--no-wait"]);
    lab.quiet(&repo, &["queue", "run"]);
    assert!(lab.count("landed", None) >= 1);

    std::thread::scope(|scope| {
        let h = scope.spawn(|| lab.quiet(&repo, &["plugin", "run"]));
        lab.wait_until("filtered callback enters barrier", || entered.exists());

        lab.quiet(
            &repo,
            &[
                "plugin",
                "add",
                "f",
                "--on-event",
                "--events",
                "version",
                "--events",
                "landed",
            ],
        );

        fs::write(&go, "").unwrap();
        let _ = h.join().unwrap();
    });
    wait_all_event_locks_free(&lab);

    let got = kept(&lab, "f");
    assert!(
        got.iter().any(|e| e["kind"] == "landed"),
        "newly subscribed `landed` event must not be skipped after filter change: {got:?}"
    );
}

#[test]
fn exit_window_before_unlock_delivers_new_event_via_recheck() {
    let lab = Lab::new("dispatch-before-unlock");
    let repo = lab.repo();
    let dir = work(&lab, "a", 2);
    keeper(&lab, "watch");
    let pause_dir = lab.root.join("pause-before");
    fs::create_dir_all(&pause_dir).unwrap();
    let pause = format!("tell_before_unlock={}", pause_dir.display());

    let v1 = lab.quiet(&dir, &["publish"])["published"]
        .as_str()
        .unwrap()
        .to_string();
    std::thread::scope(|scope| {
        let h = scope.spawn(|| {
            lab.run(
                &repo,
                &["plugin", "run"],
                &[("AIGIT_NO_RUNNER", "1"), ("AIGIT_TEST_PAUSE", &pause)],
                None,
            )
        });
        lab.wait_until("reaches tell_before_unlock", || {
            pause_dir.join("reached").exists()
        });
        assert!(has_version(&kept(&lab, "watch"), &v1));

        // Publish v2 with runner enabled: lock is still held so kick does NOT spawn a worker.
        lab.set_line(&dir, "f.txt", 3, "v2");
        let v2 = lab.ok(&dir, &["publish"])["published"]
            .as_str()
            .unwrap()
            .to_string();
        assert!(
            !lab.data().join("plugin.log").exists(),
            "kick must not spawn while subscriber lock is still held"
        );

        release_pause(&pause_dir);
        lab.wait_until("recheck delivers v2", || {
            has_version(&kept(&lab, "watch"), &v2) && pause_dir.join("reached").exists()
        });
        release_pause(&pause_dir);
        let ran = h.join().unwrap();
        assert_eq!(ran.code, 0, "{} {}", ran.out, ran.err);
    });
    wait_all_event_locks_free(&lab);
    let seqs: Vec<i64> = kept(&lab, "watch")
        .iter()
        .filter_map(|e| e["seq"].as_i64())
        .collect();
    assert!(seqs.windows(2).all(|w| w[0] < w[1]), "no dupes: {seqs:?}");
}

#[test]
fn exit_window_after_unlock_delivers_new_event_without_dupes() {
    let lab = Lab::new("dispatch-after-unlock");
    let repo = lab.repo();
    let dir = work(&lab, "a", 2);
    keeper(&lab, "watch");
    let pause_dir = lab.root.join("pause-after");
    fs::create_dir_all(&pause_dir).unwrap();
    let spec = format!("tell_after_unlock={}", pause_dir.display());

    lab.quiet(&dir, &["publish"]);
    std::thread::scope(|scope| {
        let h = scope.spawn(|| {
            lab.run(
                &repo,
                &["plugin", "run"],
                &[("AIGIT_NO_RUNNER", "1"), ("AIGIT_TEST_PAUSE", &spec)],
                None,
            )
        });
        lab.wait_until("reaches tell_after_unlock", || {
            pause_dir.join("reached").exists()
        });
        lab.set_line(&dir, "f.txt", 3, "v2-after");
        let v2 = lab.ok(&dir, &["publish"])["published"]
            .as_str()
            .unwrap()
            .to_string();
        release_pause(&pause_dir);
        lab.wait_until("v2 delivered and worker exits", || {
            if pause_dir.join("reached").exists() {
                release_pause(&pause_dir);
            }
            has_version(&kept(&lab, "watch"), &v2) && h.is_finished()
        });
        let ran = h.join().unwrap();
        assert_eq!(ran.code, 0, "{} {}", ran.out, ran.err);
    });
    wait_all_event_locks_free(&lab);
    let seqs: Vec<i64> = kept(&lab, "watch")
        .iter()
        .filter_map(|e| e["seq"].as_i64())
        .collect();
    assert!(seqs.windows(2).all(|w| w[0] < w[1]), "no dupes: {seqs:?}");
}

#[test]
fn crash_before_confirm_redelivers_without_losing_events() {
    let lab = Lab::new("dispatch-crash-before-confirm");
    let repo = lab.repo();
    let dir = work(&lab, "a", 2);
    keeper(&lab, "watch");
    let before_seen = cli_val(&lab, "event_seen:watch");
    let v1 = lab.quiet(&dir, &["publish"])["published"]
        .as_str()
        .unwrap()
        .to_string();
    let crashed = lab.run(
        &repo,
        &["plugin", "run"],
        &[
            ("AIGIT_NO_RUNNER", "1"),
            ("AIGIT_FAILPOINT", "tell_before_confirm"),
        ],
        None,
    );
    assert_eq!(crashed.code, 86, "{} {}", crashed.out, crashed.err);
    assert_eq!(
        cli_val(&lab, "event_seen:watch"),
        before_seen,
        "cursor must NOT advance before confirm"
    );
    assert!(has_version(&kept(&lab, "watch"), &v1));

    let recovered = lab.quiet(&repo, &["plugin", "run"]);
    assert_eq!(recovered["running"], false, "{recovered}");
    assert_ne!(cli_val(&lab, "event_seen:watch"), before_seen);
    let count_v1 = kept(&lab, "watch")
        .iter()
        .filter(|e| e["kind"] == "version" && e["data"]["version"] == v1)
        .count();
    assert_eq!(count_v1, 2, "unconfirmed batch must be redelivered once");
    wait_all_event_locks_free(&lab);
}

#[test]
fn stale_failure_from_pre_reinstall_seq_never_blocks_new_subscription() {
    let lab = Lab::new("dispatch-stale-fail-seq");
    let repo = lab.repo();
    lab.git(&repo, &["config", "aigit.eventRetry", "3600"]);
    let dir = work(&lab, "a", 2);
    keeper(&lab, "watch");

    let v1 = lab.quiet(&dir, &["publish"])["published"]
        .as_str()
        .unwrap()
        .to_string();
    lab.quiet(&repo, &["plugin", "run"]);
    assert!(has_version(&kept(&lab, "watch"), &v1));
    let seen_seq: i64 = cli_val(&lab, "event_seen:watch").unwrap().parse().unwrap();

    // Simulate a delayed failing callback crashing right after writing an old `event_failed`
    // record whose `seq <= event_seen:watch` (e.g. from before remove + re-add).
    let db = rusqlite::Connection::open(lab.data().join("cli").join("state.db")).unwrap();
    let stale = format!(
        r#"{{"seq":{seen_seq},"time":{},"tries":3,"why":"old failure"}}"#,
        aigit_core::platform::now()
    );
    db.execute(
        "INSERT OR REPLACE INTO state(key, value) VALUES('event_failed:watch', ?1)",
        [stale],
    )
    .unwrap();
    drop(db);

    // `plugin ls` must NOT surface the stale failure, and a new event must deliver immediately.
    assert!(
        listed(&lab, "watch")["failed"].is_null(),
        "stale failure with seq <= event_seen must be ignored: {}",
        listed(&lab, "watch")
    );
    lab.set_line(&dir, "f.txt", 3, "v2");
    let v2 = lab.ok(&dir, &["publish"])["published"]
        .as_str()
        .unwrap()
        .to_string();
    lab.wait_until("v2 delivered despite stale pre-reinstall failure", || {
        has_version(&kept(&lab, "watch"), &v2)
    });
    wait_all_event_locks_free(&lab);
    assert_eq!(cli_val(&lab, "event_failed:watch"), None);
}

#[test]
fn delayed_retry_failure_cas_never_overwrites_after_remove_and_reinstall() {
    let lab = Lab::new("dispatch-delayed-retry-fail-cas");
    let repo = lab.repo();
    lab.git(&repo, &["config", "aigit.eventRetry", "0"]);
    let dir = work(&lab, "a", 2);
    let entered = lab.root.join("q-entered");
    let go = lab.root.join("q-go");
    let done = lab.root.join("q-done");
    let out = lab.root.join("q");

    // First failure writes `event_failed:q` (tries=1).
    lab.plugin("q", "exit 3");
    lab.quiet(&repo, &["plugin", "add", "q", "--on-event"]);
    lab.quiet(&dir, &["publish"]);
    lab.quiet(&repo, &["plugin", "run"]);
    assert_eq!(listed(&lab, "q")["failed"]["tries"], 1);

    // Second attempt pauses inside barrier then exits 3 (tries=2) under `tell_after_fail_write`.
    lab.plugin("q", &barrier_script(&entered, &go, &done, &out, 3));
    lab.git(&repo, &["config", "aigit.eventRetry", "3600"]);
    // Temporarily allow immediate retry so second run enters barrier, then raise retry again.
    lab.git(&repo, &["config", "aigit.eventRetry", "0"]);
    std::thread::scope(|scope| {
        let h = scope.spawn(|| {
            lab.run(
                &repo,
                &["plugin", "run"],
                &[
                    ("AIGIT_NO_RUNNER", "1"),
                    ("AIGIT_FAILPOINT", "tell_after_fail_write"),
                ],
                None,
            )
        });
        lab.wait_until("second failing attempt pauses at barrier", || {
            entered.exists()
        });

        // Remove and reinstall while 2nd failing attempt is paused.
        lab.git(&repo, &["config", "aigit.eventRetry", "3600"]);
        lab.quiet(&repo, &["plugin", "remove", "q", "--on-event"]);
        lab.plugin("q", &format!("cat >> '{}'", out.display()));
        lab.quiet(&repo, &["plugin", "add", "q", "--on-event"]);
        lab.set_line(&dir, "f.txt", 3, "fresh-v2");
        let v2 = lab.quiet(&dir, &["publish"])["published"]
            .as_str()
            .unwrap()
            .to_string();

        fs::write(&go, "").unwrap();
        let ran = h.join().unwrap();
        // CAS / seen check prevents writing stale failure, so failpoint is never even hit!
        assert_eq!(ran.code, 0, "{} {}", ran.out, ran.err);
        assert!(listed(&lab, "q")["failed"].is_null());
        assert!(has_version(&kept(&lab, "q"), &v2));
    });
    wait_all_event_locks_free(&lab);
}
