//! `spread` skipping a directory due to a transient lock (`aigit-work.lock` held
//! by read-only `status` or a git ref lock) must NOT advance `spread_seen`, so the
//! next runner kick catches the directory up without waiting for main to advance
//! again — and must NOT busy-spin while the lock stays held (docs/core/workdir.md).
mod common;

use common::{Lab, WAIT_LIMIT, landed, strings};
use serde_json::Value;
use std::fs;
use std::path::Path;
use std::time::{Duration, Instant};

fn head(lab: &Lab, dir: &Path) -> String {
    lab.git(dir, &["rev-parse", "HEAD"])
}

fn spread_seen(lab: &Lab) -> Option<String> {
    let db = rusqlite::Connection::open(lab.data().join("cli").join("state.db")).ok()?;
    db.query_row("SELECT value FROM state WHERE key='spread_seen'", [], |r| {
        r.get(0)
    })
    .ok()
}

fn brought(run: &Value) -> Vec<String> {
    let name = |dir: String| dir.rsplit(['/', '\\']).next().unwrap_or("").to_string();
    strings(&run["brought"]).into_iter().map(name).collect()
}

/// Ensures a paused child process is released even if an assertion panics.
struct ReleaseGate<'a>(&'a Path);

impl Drop for ReleaseGate<'_> {
    fn drop(&mut self) {
        let _ = fs::write(self.0.join("go"), "");
    }
}

#[test]
fn spread_skipped_by_status_lock_keeps_spread_seen_and_catches_up_on_next_kick() {
    let lab = Lab::new("spread-status-lock");
    let repo = lab.repo();
    let (w1, w2) = (lab.connect("w1"), lab.connect("w2"));
    let start = lab.main();
    let gate = lab.root.join("gate-status");
    fs::create_dir_all(&gate).unwrap();
    let pause = format!("report={}", gate.display());

    let m1 = std::thread::scope(|s| {
        // Read-only `status` holds w2's `aigit-work.lock` until `report` releases it.
        // Runner kicking is enabled so `status` kicks the runner on exit once unlocked.
        let looking = s.spawn(|| {
            lab.run(
                &w2,
                &["status"],
                &[("AIGIT_TEST_PAUSE", pause.as_str())],
                None,
            )
        });
        let _release = ReleaseGate(&gate);
        lab.wait_until("status holds w2 aigit-work.lock at report pause", || {
            gate.join("reached").exists() || looking.is_finished()
        });
        assert!(
            gate.join("reached").exists(),
            "pause point report was never reached"
        );

        lab.set_line(&w1, "f.txt", 2, "two");
        lab.quiet(&w1, &["land", "--no-wait"]);
        let run = lab.quiet(&repo, &["queue", "run"]);
        let m1 = lab.main();
        assert_eq!(brought(&run), ["w1"], "{run}");
        assert_eq!(head(&lab, &w1), m1);
        assert_eq!(head(&lab, &w2), start, "w2 skipped while status holds lock");

        // Key invariant: because w2 was skipped for a lock, `spread_seen` must NOT
        // have advanced to `m1`.
        let seen = spread_seen(&lab);
        assert_ne!(
            seen.as_deref(),
            Some(m1.as_str()),
            "spread must not advance spread_seen when a workdir was skipped due to lock"
        );

        // Release `status`: it drops `aigit-work.lock` and kicks the runner on exit.
        drop(_release);
        let st = looking.join().unwrap();
        assert_eq!(st.code, 0, "{} {}", st.out, st.err);
        m1
    });

    // Without main advancing again, w2 catches up to m1 on the next runner kick.
    lab.wait_until("w2 catches up to m1 after status finishes", || {
        head(&lab, &w2) == m1
    });
    lab.settle();
    assert_eq!(lab.main(), m1, "main did not advance again");
    assert_eq!(lab.line(&w2, "f.txt", 2), "two");
    assert!(
        lab.quiet(&w2, &["status"])["catch_up_error"].is_null(),
        "lock skip must not write catch_up_error"
    );
    assert_eq!(
        spread_seen(&lab).as_deref(),
        Some(m1.as_str()),
        "spread_seen advances once no directory is skipped for lock"
    );
    let again = lab.quiet(&repo, &["queue", "run"]);
    assert_eq!(brought(&again), [""; 0], "{again}");
}

#[test]
fn spread_does_not_busy_spin_while_workdir_lock_stays_held() {
    let lab = Lab::new("spread-lock-no-spin");
    let repo = lab.repo();
    let (w1, w2) = (lab.connect("w1"), lab.connect("w2"));
    let start = lab.main();

    // Land m1 from w1 with follow off, then turn follow back on so w2 is behind m1.
    lab.no_follow();
    lab.set_line(&w1, "f.txt", 2, "two");
    assert!(landed(&lab.ok(&w1, &["land"])));
    lab.settle();
    let m1 = lab.main();
    assert_eq!(head(&lab, &w1), m1);
    assert_eq!(head(&lab, &w2), start);
    lab.git(&repo, &["config", "aigit.follow", "true"]);

    let lock_gate = lab.root.join("gate-lock");
    let spread_gate = lab.root.join("gate-spread");
    fs::create_dir_all(&lock_gate).unwrap();
    fs::create_dir_all(&spread_gate).unwrap();
    let lock_pause = format!("report={}", lock_gate.display());
    let spread_pause = format!("spread={}", spread_gate.display());

    std::thread::scope(|s| {
        let holder = s.spawn(|| {
            lab.run(
                &w2,
                &["status"],
                &[
                    ("AIGIT_NO_RUNNER", "1"),
                    ("AIGIT_TEST_PAUSE", lock_pause.as_str()),
                ],
                None,
            )
        });
        let _release = ReleaseGate(&lock_gate);
        lab.wait_until("holder takes w2 aigit-work.lock", || {
            lock_gate.join("reached").exists() || holder.is_finished()
        });
        assert!(lock_gate.join("reached").exists());

        // 1. Count exact spread passes in a single `queue run`: must be exactly 1
        //    (must NOT loop all 8 rounds while main did not move).
        let mut passes = 0usize;
        let run1 = std::thread::scope(|inner| {
            let runner = inner.spawn(|| {
                lab.run_timeout(
                    &repo,
                    &["queue", "run"],
                    &[
                        ("AIGIT_NO_RUNNER", "1"),
                        ("AIGIT_TEST_PAUSE", spread_pause.as_str()),
                    ],
                    None,
                    WAIT_LIMIT,
                )
            });
            while !runner.is_finished() && passes < 12 {
                if fs::remove_file(spread_gate.join("reached")).is_ok() {
                    passes += 1;
                    fs::write(spread_gate.join("go"), "").unwrap();
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            runner.join().unwrap()
        });
        assert_eq!(run1.code, 0, "{} {}", run1.out, run1.err);
        assert_eq!(brought(&run1.json), [""; 0], "{}", run1.out);
        assert_eq!(
            passes, 1,
            "single queue run must execute exactly 1 spread pass when only a lock is busy"
        );
        assert_ne!(
            spread_seen(&lab).as_deref(),
            Some(m1.as_str()),
            "spread_seen must remain behind while w2 was skipped for lock"
        );

        // 2. Measure wall-clock time of an unpaused `queue run` while lock stays held:
        //    must finish immediately without spinning on the lock.
        let started = Instant::now();
        let run2 = lab.run_timeout(
            &repo,
            &["queue", "run"],
            &[("AIGIT_NO_RUNNER", "1")],
            None,
            WAIT_LIMIT,
        );
        let elapsed = started.elapsed();
        assert_eq!(run2.code, 0, "{} {}", run2.out, run2.err);
        assert!(
            elapsed < Duration::from_secs(2),
            "spread must not busy-wait while lock stays held (took {elapsed:?})"
        );
        assert_eq!(brought(&run2.json), [""; 0], "{}", run2.out);

        // 3. A normal command kicking a background runner while lock stays held must
        //    also settle promptly (background runner runs once and exits; no self-kick).
        let bg_started = Instant::now();
        lab.ok(&repo, &["ls"]);
        lab.settle();
        let bg_elapsed = bg_started.elapsed();
        assert!(
            bg_elapsed < Duration::from_secs(5),
            "background runner must exit promptly instead of busy-looping (took {bg_elapsed:?})"
        );
        assert_eq!(head(&lab, &w2), start);

        // Release w2's lock.
        drop(_release);
        assert_eq!(holder.join().unwrap().code, 0);
    });

    // Once the lock is gone, the next runner pass brings w2 up to m1 and advances spread_seen.
    let run3 = lab.quiet(&repo, &["queue", "run"]);
    assert_eq!(brought(&run3), ["w2"], "{run3}");
    assert_eq!(head(&lab, &w2), m1);
    assert_eq!(lab.line(&w2, "f.txt", 2), "two");
    assert_eq!(spread_seen(&lab).as_deref(), Some(m1.as_str()));
}
