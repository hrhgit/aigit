//! Round-3 performance regression benchmarks covering R-28 (20-change
//! `conflict::refresh` with non-landing `plain_prev` bases), R-31 (flat wide
//! tree `advance(shared:true)` lock hold), and `revfixrev` R37 (`changes` with
//! `with: ["landings"]` batched SQL vs without).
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

fn fast_import(repo: &Repo, stream: &str, target_ref: &str) -> String {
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

fn fast_import_plain_chain(
    repo: &Repo,
    target_ref: &str,
    parent: Option<&str>,
    count: usize,
    start_ts: i64,
    offset: usize,
) -> String {
    let mut s = String::with_capacity(count * 160);
    for i in 0..count {
        let idx = offset + i + 1;
        let msg = format!("plain {idx}\n");
        let body = format!("b-{idx}\n");
        s.push_str(&format!(
            "commit {target_ref}\ncommitter bench <b@e.invalid> {} +0000\ndata {}\n{msg}",
            start_ts + i as i64,
            msg.len()
        ));
        if i == 0
            && let Some(p) = parent
        {
            s.push_str(&format!("from {p}\n"));
        }
        s.push_str(&format!(
            "M 100644 inline f.txt\ndata {}\n{body}\n",
            body.len()
        ));
    }
    s.push_str("done\n");
    fast_import(repo, &s, target_ref)
}

fn measure_lock<T>(lock_path: &Path, f: impl FnOnce() -> T) -> (T, Duration, Duration) {
    let stop = Arc::new(AtomicBool::new(false));
    let bg = Arc::clone(&stop);
    let path = lock_path.to_path_buf();
    let probe = thread::spawn(move || {
        let (mut start, mut total) = (None::<Instant>, Duration::ZERO);
        while !bg.load(Ordering::Relaxed) {
            let busy = lock_at(&path)
                .ok()
                .and_then(|file| try_take(&file).ok().map(|got| !got))
                .unwrap_or(false);
            if busy {
                start.get_or_insert_with(Instant::now);
            } else if let Some(s) = start.take() {
                total += s.elapsed();
            }
            thread::sleep(Duration::from_micros(200));
        }
        if let Some(s) = start.take() {
            total += s.elapsed();
        }
        total
    });
    let t0 = Instant::now();
    let out = f();
    let wall = t0.elapsed();
    stop.store(true, Ordering::Relaxed);
    (out, wall, probe.join().unwrap())
}

fn run_conflict_refresh_depth(label: &str, depth: usize, n_changes: usize) -> Duration {
    let repo = Repo::new(label);
    let base = fast_import_plain_chain(&repo, "refs/heads/main", None, 2, 1_700_000_000, 0);
    repo.git(&["checkout", "-q", "-f", "main"]);
    let store = Store::init(&repo.dir().join(".git"), &repo.dir(), Some("main")).unwrap();
    let base_tree = store.git.tree_of(&base).unwrap();

    // Land v1 for `n_changes` changes near the root of history.
    let mut cur = base.clone();
    for i in 0..n_changes {
        let ch = format!("{:032x}", i + 1);
        let v1 = store
            .git
            .commit_tree(
                &base_tree,
                &[&base],
                &format!("v1-{i}\n\nAigit-Change: {ch}\n"),
                &store.git.ident(),
                1_700_001_000 + i as i64,
            )
            .unwrap();
        req(&store, json!({"op": "publish", "change": ch, "commit": v1}));
        cur = store
            .git
            .commit_tree(
                &base_tree,
                &[&cur],
                &format!("l1-{i}\n\nAigit-Change: {ch}\nAigit-Version: {v1}\n"),
                &store.git.ident(),
                1_700_002_000 + i as i64,
            )
            .unwrap();
    }
    let deep = fast_import_plain_chain(
        &repo,
        "refs/remotes/p/deep",
        Some(&cur),
        depth,
        1_700_010_000,
        100,
    );
    req(
        &store,
        json!({"op": "advance", "commit": deep, "shared": true}),
    );
    let plain_prev = repo.git(&["rev-parse", &format!("{deep}~1")]);
    let prev_tree = store.git.tree_of(&plain_prev).unwrap();

    // Publish v2 for each change based on `plain_prev` (`!= cur_main`, non-landing).
    for i in 0..n_changes {
        let ch = format!("{:032x}", i + 1);
        let v2 = store
            .git
            .commit_tree(
                &prev_tree,
                &[&plain_prev],
                &format!("v2-{i}\n\nAigit-Change: {ch}\n"),
                &store.git.ident(),
                1_700_050_000 + i as i64,
            )
            .unwrap();
        req(&store, json!({"op": "publish", "change": ch, "commit": v2}));
    }
    // Advance main by 1 commit to mark conflicts stale, then time `op: "conflicts"`.
    let next = store
        .git
        .commit_tree(
            &prev_tree,
            &[&deep],
            "tick",
            &store.git.ident(),
            1_700_060_000,
        )
        .unwrap();
    req(
        &store,
        json!({"op": "advance", "commit": next, "shared": true}),
    );
    store.done();
    let t0 = Instant::now();
    let r = req(
        &store,
        json!({"op": "changes", "all": true, "with": ["conflicts"]}),
    );
    let elapsed = t0.elapsed();
    assert_eq!(r["changes"].as_array().unwrap().len(), n_changes);
    elapsed
}

#[test]
fn perf_r28_conflict_refresh_does_not_scale_with_history_depth() {
    let long = expensive();
    let (small_d, large_d, n_changes) = if long {
        (100, 10_000, 20)
    } else {
        (20, 200, 8)
    };
    let t_small = run_conflict_refresh_depth("r28-small", small_d, n_changes);
    let t_large = run_conflict_refresh_depth("r28-large", large_d, n_changes);
    eprintln!(
        "[shared_perf_r3] R-28 conflict::refresh ({n_changes} changes, plain_prev base): \
         depth={small_d} -> {:.2}ms, depth={large_d} -> {:.2}ms",
        t_small.as_secs_f64() * 1000.0,
        t_large.as_secs_f64() * 1000.0,
    );
    if long {
        let ratio = t_large.as_secs_f64() / t_small.as_secs_f64().max(0.01);
        assert!(
            ratio < 4.0,
            "conflict::refresh scaled linearly with history: {t_small:?} -> {t_large:?} ({ratio:.2}x)"
        );
    }
}

#[test]
fn perf_r31_flat_wide_tree_shared_advance_lock_hold() {
    let long = expensive();
    let (n_commits, n_files) = if long { (500, 2000) } else { (40, 200) };
    let repo = Repo::new("r31-wide");
    let mut seed = String::from(
        "commit refs/heads/main\ncommitter b <b@e.invalid> 1700000000 +0000\ndata 4\ninit\n",
    );
    for f in 0..n_files {
        seed.push_str(&format!("M 100644 inline f_{f:04}.txt\ndata 2\n0\n\n"));
    }
    seed.push_str("done\n");
    let base = fast_import(&repo, &seed, "refs/heads/main");
    repo.git(&["checkout", "-q", "-f", "main"]);
    let store = Store::init(&repo.dir().join(".git"), &repo.dir(), Some("main")).unwrap();

    let mut batch = String::with_capacity(n_commits * 160);
    for i in 0..n_commits {
        let msg = format!("step {i}\n");
        let body = format!("val-{i}\n");
        batch.push_str(&format!(
            "commit refs/remotes/p/wide\ncommitter b <b@e.invalid> {} +0000\ndata {}\n{msg}",
            1_700_001_000 + i as i64,
            msg.len()
        ));
        if i == 0 {
            batch.push_str(&format!("from {base}\n"));
        }
        batch.push_str(&format!(
            "M 100644 inline f_{:04}.txt\ndata {}\n{body}\n",
            i % n_files,
            body.len()
        ));
    }
    batch.push_str("done\n");
    let tip = fast_import(&repo, &batch, "refs/remotes/p/wide");
    store.done();
    let (res, wall, lock) = measure_lock(&store.dir.join("queue.lock"), || {
        req(
            &store,
            json!({"op": "advance", "commit": tip, "shared": true}),
        )
    });
    assert_eq!(res["advanced"], true);
    assert_eq!(
        store.git.ref_commit(MAIN).unwrap().as_deref(),
        Some(tip.as_str())
    );
    eprintln!(
        "[shared_perf_r3] R-31 flat wide tree advance(shared, N={n_commits}, F={n_files}): \
         wall={:.2}ms lock_hold={:.2}ms",
        wall.as_secs_f64() * 1000.0,
        lock.as_secs_f64() * 1000.0,
    );
}

#[test]
fn perf_r37_changes_with_landings_batched_sql() {
    let n_changes = if expensive() { 200 } else { 40 };
    let repo = Repo::new("r37-changes");
    let base = fast_import_plain_chain(&repo, "refs/heads/main", None, 1, 1_700_000_000, 0);
    repo.git(&["checkout", "-q", "-f", "main"]);
    let store = Store::init(&repo.dir().join(".git"), &repo.dir(), Some("main")).unwrap();
    let tree = store.git.tree_of(&base).unwrap();
    let mut cur = base.clone();
    for i in 0..n_changes {
        let ch = format!("{:032x}", i + 1);
        let ver = store
            .git
            .commit_tree(
                &tree,
                &[&base],
                &format!("v-{i}\n\nAigit-Change: {ch}\n"),
                &store.git.ident(),
                1_700_001_000 + i as i64,
            )
            .unwrap();
        req(
            &store,
            json!({"op": "publish", "change": ch, "commit": ver}),
        );
        cur = store
            .git
            .commit_tree(
                &tree,
                &[&cur],
                &format!("l-{i}\n\nAigit-Change: {ch}\nAigit-Version: {ver}\n"),
                &store.git.ident(),
                1_700_002_000 + i as i64,
            )
            .unwrap();
    }
    req(
        &store,
        json!({"op": "advance", "commit": cur, "shared": true}),
    );
    let (mut t_no, mut t_with) = (Vec::new(), Vec::new());
    for _ in 0..7 {
        let t0 = Instant::now();
        let a = req(&store, json!({"op": "changes", "all": true}));
        t_no.push(t0.elapsed());
        assert_eq!(a["changes"].as_array().unwrap().len(), n_changes);

        let t1 = Instant::now();
        let b = req(
            &store,
            json!({"op": "changes", "all": true, "with": ["landings"]}),
        );
        t_with.push(t1.elapsed());
        assert_eq!(b["changes"].as_array().unwrap().len(), n_changes);
    }
    t_no.sort();
    t_with.sort();
    let (m_no, m_with) = (t_no[3], t_with[3]);
    let ratio = m_with.as_secs_f64() / m_no.as_secs_f64().max(0.0005);
    eprintln!(
        "[shared_perf_r3] R37 changes(N={n_changes}): without={:.2}ms with_landings={:.2}ms ({ratio:.2}x)",
        m_no.as_secs_f64() * 1000.0,
        m_with.as_secs_f64() * 1000.0,
    );
    assert!(
        ratio < 4.0,
        "changes(with: [landings]) regressed vs without: {m_no:?} vs {m_with:?} ({ratio:.2}x)"
    );
}
