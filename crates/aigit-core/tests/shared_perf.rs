//! Performance measurements for shared-trunk `advance` (fast-forward AND real
//! side-branch merge with undo), `publish`, local landing, empty `Store::init`,
//! `effective_base`, and `queue.lock` hold duration at small vs 10,000-commit depth.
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

fn fast_import_chain(
    repo: &Repo,
    target_ref: &str,
    parent_sha: Option<&str>,
    count: usize,
    landings_every_two: bool,
    start_ts: i64,
    id_offset: usize,
) -> String {
    let mut stream = String::with_capacity(count * 220);
    for i in 0..count {
        let ts = start_ts + i as i64;
        let idx = id_offset + i + 1;
        let msg = if landings_every_two && i % 2 == 0 {
            let ch = format!("{idx:032x}");
            let ver = format!("{idx:040x}");
            format!("land {idx}\n\nAigit-Change: {ch}\nAigit-Version: {ver}\n")
        } else {
            format!("plain commit {idx}\n")
        };
        let body = format!("v-{idx}\n");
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
                max_hold = max_hold.max(d);
            }
            thread::sleep(Duration::from_micros(200));
        }
        if let Some(start) = held_start.take() {
            let d = start.elapsed();
            total_hold += d;
            max_hold = max_hold.max(d);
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

fn setup_center_with_base(name: &str, base_commits: usize) -> (Repo, Store, String, Duration) {
    let repo = Repo::new(name);
    let base = fast_import_chain(
        &repo,
        "refs/heads/main",
        None,
        base_commits,
        false,
        1_700_000_000,
        0,
    );
    repo.git(&["checkout", "-q", "-f", "main"]);
    let t0 = Instant::now();
    let store = Store::init(&repo.dir().join(".git"), &repo.dir(), Some("main")).unwrap();
    let init_wall = t0.elapsed();
    assert_eq!(
        store.git.ref_commit(MAIN).unwrap().as_deref(),
        Some(base.as_str())
    );
    (repo, store, base, init_wall)
}

fn median(mut xs: Vec<Duration>) -> Duration {
    xs.sort();
    xs[xs.len() / 2]
}

struct AdvanceMetrics {
    ff_wall: Duration,
    ff_lock: Duration,
    merge_wall: Duration,
    merge_lock: Duration,
}

fn run_advance_case(
    label: &str,
    base_n: usize,
    batch_len: usize,
    local_k: usize,
) -> AdvanceMetrics {
    let (repo, store, base, _) = setup_center_with_base(label, base_n);
    let tip = fast_import_chain(
        &repo,
        "refs/remotes/peer/main",
        Some(&base),
        batch_len,
        true,
        1_700_100_000,
        0,
    );
    let lock_path = store.dir.join("queue.lock");
    let (adv, ff_wall, ff_lock) = measure_with_lock_probe(&lock_path, || {
        req(
            &store,
            json!({"op": "advance", "commit": tip, "shared": true}),
        )
    });
    assert_eq!(adv["advanced"], true);

    // True side-branch merge: local advances by `local_k` commits (with landings),
    // peer diverges from `base2` by `batch_len` commits, merge has p1=peer_tip, p2=local_tip
    // so `local_tip` is undone and replayed on the 2nd parent.
    let (repo2, store2, base2, _) = setup_center_with_base(&format!("{label}-m"), base_n);
    let local_tip = fast_import_chain(
        &repo2,
        "refs/remotes/local/work",
        Some(&base2),
        local_k,
        true,
        1_700_150_000,
        50_000,
    );
    let prep = req(
        &store2,
        json!({"op": "advance", "commit": local_tip, "shared": true}),
    );
    assert_eq!(prep["advanced"], true);
    let peer_tip = fast_import_chain(
        &repo2,
        "refs/remotes/peer/side",
        Some(&base2),
        batch_len,
        true,
        1_700_200_000,
        100_000,
    );
    let tree2 = store2.git.tree_of(&peer_tip).unwrap();
    let m2 = store2
        .git
        .commit_tree(
            &tree2,
            &[&peer_tip, &local_tip],
            "true side-branch merge",
            &store2.git.ident(),
            1_700_300_000,
        )
        .unwrap();
    store2.done();
    let lock_path2 = store2.dir.join("queue.lock");
    let (adv2, merge_wall, merge_lock) = measure_with_lock_probe(&lock_path2, || {
        req(
            &store2,
            json!({"op": "advance", "commit": m2, "shared": true}),
        )
    });
    assert_eq!(adv2["advanced"], true);

    AdvanceMetrics {
        ff_wall,
        ff_lock,
        merge_wall,
        merge_lock,
    }
}

#[test]
fn perf_shared_advance_scales_with_new_commits_not_total_history() {
    let long = expensive();
    let (small_base, large_base, batch_len, local_k) = if long {
        (100, 10_000, 1_000, 20)
    } else {
        (20, 200, 40, 4)
    };
    let s = run_advance_case("perf-adv-small", small_base, batch_len, local_k);
    let l = run_advance_case("perf-adv-large", large_base, batch_len, local_k);
    eprintln!(
        "[shared_perf] advance(shared=true, new={batch_len}, landings={}, local_undo={local_k}):\n  \
         base={small_base}: ff={:.2}ms (lock={:.2}ms)  true_side_merge={:.2}ms (lock={:.2}ms)\n  \
         base={large_base}: ff={:.2}ms (lock={:.2}ms)  true_side_merge={:.2}ms (lock={:.2}ms)",
        batch_len / 2,
        s.ff_wall.as_secs_f64() * 1000.0,
        s.ff_lock.as_secs_f64() * 1000.0,
        s.merge_wall.as_secs_f64() * 1000.0,
        s.merge_lock.as_secs_f64() * 1000.0,
        l.ff_wall.as_secs_f64() * 1000.0,
        l.ff_lock.as_secs_f64() * 1000.0,
        l.merge_wall.as_secs_f64() * 1000.0,
        l.merge_lock.as_secs_f64() * 1000.0,
    );
    if long && std::env::var_os("AIGIT_NO_LIB").is_none() {
        let ff_ratio = l.ff_wall.as_secs_f64() / s.ff_wall.as_secs_f64().max(0.005);
        assert!(
            ff_ratio < 4.0,
            "ff advance(shared) scaled with history: small={:?}, large={:?} ({ff_ratio:.2}x)",
            s.ff_wall,
            l.ff_wall
        );
        let m_ratio = l.merge_wall.as_secs_f64() / s.merge_wall.as_secs_f64().max(0.005);
        assert!(
            m_ratio < 4.0,
            "side-branch merge scaled with history: small={:?}, large={:?} ({m_ratio:.2}x)",
            s.merge_wall,
            l.merge_wall
        );
    }
}

fn measure_publish_and_land(
    label: &str,
    base_n: usize,
    with_pending: usize,
    samples: usize,
) -> (Duration, Duration, Duration) {
    let (repo, store, base, _) = setup_center_with_base(label, base_n);
    if with_pending > 0 {
        let tip = fast_import_chain(
            &repo,
            "refs/remotes/peer/pending",
            Some(&base),
            with_pending * 2,
            true,
            1_700_100_000,
            0,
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
        let file_path = repo.dir().join(format!("s{i}.txt"));
        repo.git(&["checkout", "-q", "--detach", &cur_main]);
        std::fs::write(&file_path, format!("sample-{i}\n")).unwrap();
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
}

#[test]
fn perf_publish_and_local_land_overhead_on_ten_thousand_commits() {
    let long = expensive();
    let (small_base, large_base, pending_landings, samples) = if long {
        (100, 10_000, 500, 15)
    } else {
        (20, 200, 20, 5)
    };
    let (p_s, l_s, lk_s) = measure_publish_and_land("perf-ops-small", small_base, 0, samples);
    let (p_l0, l_l0, lk_l0) = measure_publish_and_land("perf-ops-large0", large_base, 0, samples);
    let (p_lp, l_lp, lk_lp) =
        measure_publish_and_land("perf-ops-large500", large_base, pending_landings, samples);
    eprintln!(
        "[shared_perf] publish & local land median ({samples} samples):\n  \
         base={small_base} (pending=0):   publish={:.2}ms land={:.2}ms lock_hold={:.2}ms\n  \
         base={large_base} (pending=0):   publish={:.2}ms land={:.2}ms lock_hold={:.2}ms\n  \
         base={large_base} (pending={pending_landings}): publish={:.2}ms land={:.2}ms lock_hold={:.2}ms",
        p_s.as_secs_f64() * 1000.0,
        l_s.as_secs_f64() * 1000.0,
        lk_s.as_secs_f64() * 1000.0,
        p_l0.as_secs_f64() * 1000.0,
        l_l0.as_secs_f64() * 1000.0,
        lk_l0.as_secs_f64() * 1000.0,
        p_lp.as_secs_f64() * 1000.0,
        l_lp.as_secs_f64() * 1000.0,
        lk_lp.as_secs_f64() * 1000.0,
    );
    if long && std::env::var_os("AIGIT_NO_LIB").is_none() {
        assert!(
            p_lp < Duration::from_millis(250),
            "publish too slow: {p_lp:?}"
        );
        assert!(l_lp < Duration::from_millis(250), "land too slow: {l_lp:?}");
    }
}

#[test]
fn perf_empty_init_and_effective_base_stay_o1_on_deep_history() {
    let long = expensive();
    let depth = if long { 10_000 } else { 200 };
    let (repo, store, base, init_wall) = setup_center_with_base("perf-init-eb", depth);
    // Land v1 on `base`, then advance `depth` commits on top so v1 sits `depth` commits deep.
    let ch = "99999999999999999999999999999999";
    repo.git(&["checkout", "-q", "--detach", &base]);
    std::fs::write(repo.dir().join("eb.txt"), "v1\n").unwrap();
    repo.git(&["add", "eb.txt"]);
    let t_v1 = repo.git(&["write-tree"]);
    let v1 = store
        .git
        .commit_tree(
            &t_v1,
            &[&base],
            &format!("v1\n\nAigit-Change: {ch}\n"),
            &store.git.ident(),
            1_700_050_000,
        )
        .unwrap();
    req(&store, json!({"op": "publish", "change": ch, "commit": v1}));
    assert_eq!(
        req(
            &store,
            json!({"op": "enqueue", "change": ch, "version": v1})
        )["state"],
        "landed"
    );
    let l1 = store.git.ref_commit(MAIN).unwrap().unwrap();
    let deep = fast_import_chain(
        &repo,
        "refs/remotes/peer/deep",
        Some(&l1),
        depth,
        false,
        1_700_100_000,
        200_000,
    );
    req(
        &store,
        json!({"op": "advance", "commit": deep, "shared": true}),
    );
    let deep_tree = store.git.tree_of(&deep).unwrap();
    let plain_prev = repo.git(&["rev-parse", &format!("{deep}~1")]);
    let plain_prev_tree = store.git.tree_of(&plain_prev).unwrap();

    // Measure `op: "merge"` hitting `effective_base` at `depth` commits deep for
    // `base == l1` (first-parent landing), `base == deep` (current main), AND
    // `base == deep~1` (non-landing plain commit, R-28 / R-32).
    let (mut t_landing, mut t_main, mut t_plain) = (Vec::new(), Vec::new(), Vec::new());
    for _ in 0..7 {
        store.done();
        let t0 = Instant::now();
        let r = req(
            &store,
            json!({"op": "merge", "change": ch, "tree": t_v1, "base": l1}),
        );
        t_landing.push(t0.elapsed());
        assert_eq!(r["conflicts"], json!([]));

        store.done();
        let t1 = Instant::now();
        let r2 = req(
            &store,
            json!({"op": "merge", "change": ch, "tree": deep_tree, "base": deep}),
        );
        t_main.push(t1.elapsed());
        assert_eq!(r2["conflicts"], json!([]));

        store.done();
        let t2 = Instant::now();
        let r3 = req(
            &store,
            json!({"op": "merge", "change": ch, "tree": plain_prev_tree, "base": plain_prev}),
        );
        t_plain.push(t2.elapsed());
        assert_eq!(r3["conflicts"], json!([]));
    }
    let (m_land, m_main, m_plain) = (median(t_landing), median(t_main), median(t_plain));
    eprintln!(
        "[shared_perf] init & effective_base (depth={depth}):\n  \
         init={:.2}ms  eff_base(base=landing)={:.2}ms  eff_base(base=main)={:.2}ms  eff_base(base=plain_prev)={:.2}ms",
        init_wall.as_secs_f64() * 1000.0,
        m_land.as_secs_f64() * 1000.0,
        m_main.as_secs_f64() * 1000.0,
        m_plain.as_secs_f64() * 1000.0,
    );
    if long && std::env::var_os("AIGIT_NO_LIB").is_none() {
        assert!(
            m_land < Duration::from_millis(20),
            "effective_base(landing) too slow: {m_land:?}"
        );
        assert!(
            m_main < Duration::from_millis(20),
            "effective_base(main) too slow: {m_main:?}"
        );
        assert!(
            m_plain < Duration::from_millis(20),
            "effective_base(plain_prev) too slow (R-28): {m_plain:?}"
        );
    }
}
