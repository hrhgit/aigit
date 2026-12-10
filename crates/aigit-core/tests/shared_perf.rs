//! Performance measurements for shared-trunk `advance`, `publish`, normal local
//! landing, and `queue.lock` hold duration at small vs 10,000-commit history depth.
//!
//! Default `cargo test` runs a fast scaled smoke run; set `AIGIT_TEST_LONG=1`
//! for the full 10,000-commit base + 1,000-commit (500 landings) measurements.
mod common;

use aigit_core::git::MAIN;
use aigit_core::platform::{lock_at, try_take};
use aigit_core::request;
use aigit_core::store::Store;
use common::{Repo, expensive};
use serde_json::{Value, json};
use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

fn req(store: &Store, mut body: Value) -> Value {
    body["protocol"] = json!(2);
    request::handle(store, &body).unwrap_or_else(|e| panic!("request {body} failed: {e:?}"))
}

/// Rapidly synthesize `count` linear commits on `target_ref` (optionally extending
/// `parent_sha`) using `git fast-import`. When `landings_every_two` is true, every
/// even commit carries valid `Aigit-Change` / `Aigit-Version` trailers.
fn fast_import_chain(
    repo: &Repo,
    target_ref: &str,
    parent_sha: Option<&str>,
    count: usize,
    landings_every_two: bool,
    start_ts: i64,
) -> String {
    let mut stream = String::with_capacity(count * 220);
    for i in 0..count {
        let ts = start_ts + i as i64;
        let msg = if landings_every_two && i % 2 == 0 {
            let ch = format!("{:032x}", i + 1);
            let ver = format!("{:040x}", i + 1);
            format!("land {i}\n\nAigit-Change: {ch}\nAigit-Version: {ver}\n")
        } else {
            format!("plain commit {i}\n")
        };
        let body = format!("v-{i}\n");
        stream.push_str(&format!("commit {target_ref}\n"));
        stream.push_str(&format!(
            "committer bench <bench@example.invalid> {ts} +0000\n"
        ));
        stream.push_str(&format!("data {}\n{msg}", msg.len()));
        if i == 0
            && let Some(p) = parent_sha
        {
            stream.push_str(&format!("from {p}\n"));
        }
        stream.push_str(&format!(
            "M 100644 inline file.txt\ndata {}\n{body}\n",
            body.len()
        ));
    }
    stream.push_str("done\n");

    let mut child = Command::new("git")
        .current_dir(repo.dir())
        .args(["fast-import", "--quiet", "--done"])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(stream.as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(
        out.status.success(),
        "fast-import failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    repo.git(&["rev-parse", target_ref])
}

/// Measure both total wall time and `queue.lock` hold duration of `f`.
fn measure_with_lock_probe<T>(lock_path: &Path, f: impl FnOnce() -> T) -> (T, Duration, Duration) {
    let stop = Arc::new(AtomicBool::new(false));
    let stop_bg = Arc::clone(&stop);
    let path = lock_path.to_path_buf();
    let probe = thread::spawn(move || {
        let mut held_start: Option<Instant> = None;
        let mut max_hold = Duration::ZERO;
        let mut total_hold = Duration::ZERO;
        while !stop_bg.load(Ordering::Relaxed) {
            let busy = lock_at(&path)
                .ok()
                .and_then(|file| try_take(&file).ok().map(|got| !got))
                .unwrap_or(false);
            if busy {
                held_start.get_or_insert_with(Instant::now);
            } else if let Some(start) = held_start.take() {
                let d = start.elapsed();
                total_hold += d;
                if d > max_hold {
                    max_hold = d;
                }
            }
            thread::sleep(Duration::from_micros(200));
        }
        if let Some(start) = held_start.take() {
            let d = start.elapsed();
            total_hold += d;
            if d > max_hold {
                max_hold = d;
            }
        }
        total_hold.max(max_hold)
    });

    let t0 = Instant::now();
    let val = f();
    let wall = t0.elapsed();
    stop.store(true, Ordering::Relaxed);
    let lock_hold = probe.join().unwrap();
    (val, wall, lock_hold)
}

fn setup_center_with_base(name: &str, base_commits: usize) -> (Repo, Store, String) {
    let repo = Repo::new(name);
    let base = fast_import_chain(
        &repo,
        "refs/heads/main",
        None,
        base_commits,
        false,
        1_700_000_000,
    );
    repo.git(&["checkout", "-q", "-f", "main"]);
    let store = Store::init(&repo.dir().join(".git"), &repo.dir(), Some("main")).unwrap();
    assert_eq!(
        store.git.ref_commit(MAIN).unwrap().as_deref(),
        Some(base.as_str())
    );
    (repo, store, base)
}

fn median(mut xs: Vec<Duration>) -> Duration {
    xs.sort();
    xs[xs.len() / 2]
}

#[test]
fn perf_shared_advance_scales_with_new_commits_not_total_history() {
    let long = expensive();
    let (small_base, large_base, batch_len) = if long {
        (100, 10_000, 1_000)
    } else {
        (20, 200, 40)
    };

    let run_case = |label: &str, base_n: usize| -> (Duration, Duration, Duration) {
        let (repo, store, base) = setup_center_with_base(label, base_n);
        let tip = fast_import_chain(
            &repo,
            "refs/remotes/peer/main",
            Some(&base),
            batch_len,
            true,
            1_700_100_000,
        );
        // Also test a side-branch merge on top of `base` bringing in `batch_len` commits.
        let side_tip = fast_import_chain(
            &repo,
            "refs/remotes/peer/side",
            Some(&base),
            batch_len,
            true,
            1_700_200_000,
        );
        let side_tree = store.git.tree_of(&side_tip).unwrap();
        let merge_tip = store
            .git
            .commit_tree(
                &side_tree,
                &[&side_tip, &base],
                "side-branch merge",
                &store.git.ident(),
                1_700_300_000,
            )
            .unwrap();

        let lock_path = store.dir.join("queue.lock");
        let (adv, wall_ff, lock_ff) = measure_with_lock_probe(&lock_path, || {
            req(
                &store,
                json!({"op": "advance", "commit": tip, "shared": true}),
            )
        });
        assert_eq!(adv["advanced"], true);

        // Fresh repo for side-branch merge measurement on the same base depth.
        let (repo2, store2, base2) = setup_center_with_base(&format!("{label}-m"), base_n);
        let tip2 = fast_import_chain(
            &repo2,
            "refs/remotes/peer/side",
            Some(&base2),
            batch_len,
            true,
            1_700_200_000,
        );
        let tree2 = store2.git.tree_of(&tip2).unwrap();
        let m2 = store2
            .git
            .commit_tree(
                &tree2,
                &[&tip2, &base2],
                "side-branch merge",
                &store2.git.ident(),
                1_700_300_000,
            )
            .unwrap();
        let t0 = Instant::now();
        let adv2 = req(
            &store2,
            json!({"op": "advance", "commit": m2, "shared": true}),
        );
        let wall_merge = t0.elapsed();
        assert_eq!(adv2["advanced"], true);
        let _ = merge_tip;
        (wall_ff, lock_ff, wall_merge)
    };

    let (small_ff, small_lock, small_merge) = run_case("perf-adv-small", small_base);
    let (large_ff, large_lock, large_merge) = run_case("perf-adv-large", large_base);

    eprintln!(
        "[shared_perf] advance(shared=true, new={batch_len}, landings={}):\n  \
         base={small_base}: ff_wall={:.2}ms lock_hold={:.2}ms merge_wall={:.2}ms\n  \
         base={large_base}: ff_wall={:.2}ms lock_hold={:.2}ms merge_wall={:.2}ms",
        batch_len / 2,
        small_ff.as_secs_f64() * 1000.0,
        small_lock.as_secs_f64() * 1000.0,
        small_merge.as_secs_f64() * 1000.0,
        large_ff.as_secs_f64() * 1000.0,
        large_lock.as_secs_f64() * 1000.0,
        large_merge.as_secs_f64() * 1000.0,
    );

    if long {
        // 100x larger history must NOT cause proportional slowdown: generous 4x ceiling
        // absorbs CI jitter while catching any O(total_history) regression.
        let ratio = large_ff.as_secs_f64() / small_ff.as_secs_f64().max(0.005);
        assert!(
            ratio < 4.0,
            "advance(shared) appears to scale with total history: small={small_ff:?}, large={large_ff:?} (ratio={ratio:.2})"
        );
    }
}

#[test]
fn perf_publish_and_local_land_overhead_on_ten_thousand_commits() {
    let long = expensive();
    let (small_base, large_base, pending_landings, samples) = if long {
        (100, 10_000, 500, 15)
    } else {
        (20, 200, 20, 5)
    };

    let measure_ops = |label: &str, base_n: usize, with_pending: usize| {
        let (repo, store, base) = setup_center_with_base(label, base_n);
        if with_pending > 0 {
            let tip = fast_import_chain(
                &repo,
                "refs/remotes/peer/pending",
                Some(&base),
                with_pending * 2,
                true,
                1_700_100_000,
            );
            let adv = req(
                &store,
                json!({"op": "advance", "commit": tip, "shared": true}),
            );
            assert_eq!(adv["advanced"], true);
        }

        let lock_path = store.dir.join("queue.lock");
        let mut pub_times = Vec::with_capacity(samples);
        let mut land_times = Vec::with_capacity(samples);
        let mut land_locks = Vec::with_capacity(samples);

        for i in 0..samples {
            let cur_main = store.git.ref_commit(MAIN).unwrap().unwrap();
            let ch = format!("{:032x}", 0x1000_0000usize + i);
            let file_content = format!("sample-{i}\n");
            let file_path = repo.dir().join(format!("s{i}.txt"));
            std::fs::write(&file_path, &file_content).unwrap();
            repo.git(&["checkout", "-q", "--detach", &cur_main]);
            std::fs::write(&file_path, &file_content).unwrap();
            repo.git(&["add", &format!("s{i}.txt")]);
            let tree = repo.git(&["write-tree"]);
            let ver_msg = format!("sample {i}\n\nAigit-Change: {ch}\n");
            let ver = store
                .git
                .commit_tree(
                    &tree,
                    &[&cur_main],
                    &ver_msg,
                    &store.git.ident(),
                    1_700_500_000 + i as i64,
                )
                .unwrap();

            store.done();
            let t0 = Instant::now();
            let pr = req(
                &store,
                json!({"op": "publish", "change": ch, "commit": ver}),
            );
            pub_times.push(t0.elapsed());
            assert_eq!(pr["added"], true);

            store.done();
            let (lr, wall, lock_hold) = measure_with_lock_probe(&lock_path, || {
                req(
                    &store,
                    json!({"op": "enqueue", "change": ch, "version": ver}),
                )
            });
            assert_eq!(lr["state"], "landed");
            land_times.push(wall);
            land_locks.push(lock_hold);
        }

        (median(pub_times), median(land_times), median(land_locks))
    };

    let (p_small, l_small, lock_small) = measure_ops("perf-ops-small", small_base, 0);
    let (p_large_0, l_large_0, lock_large_0) = measure_ops("perf-ops-large0", large_base, 0);
    let (p_large_p, l_large_p, lock_large_p) =
        measure_ops("perf-ops-large500", large_base, pending_landings);

    eprintln!(
        "[shared_perf] publish & local land median ({samples} samples):\n  \
         base={small_base} (pending=0):   publish={:.2}ms land={:.2}ms lock_hold={:.2}ms\n  \
         base={large_base} (pending=0):   publish={:.2}ms land={:.2}ms lock_hold={:.2}ms\n  \
         base={large_base} (pending={pending_landings}): publish={:.2}ms land={:.2}ms lock_hold={:.2}ms",
        p_small.as_secs_f64() * 1000.0,
        l_small.as_secs_f64() * 1000.0,
        lock_small.as_secs_f64() * 1000.0,
        p_large_0.as_secs_f64() * 1000.0,
        l_large_0.as_secs_f64() * 1000.0,
        lock_large_0.as_secs_f64() * 1000.0,
        p_large_p.as_secs_f64() * 1000.0,
        l_large_p.as_secs_f64() * 1000.0,
        lock_large_p.as_secs_f64() * 1000.0,
    );

    if long {
        assert!(
            p_large_p < Duration::from_millis(250),
            "publish on 10k history took unexpectedly long: {p_large_p:?}"
        );
        assert!(
            l_large_p < Duration::from_millis(250),
            "local land on 10k history took unexpectedly long: {l_large_p:?}"
        );
    }
}
