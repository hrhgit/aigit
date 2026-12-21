//! Barrier-synchronized counterexample tests for call-chain lock tracking,
//! sibling-thread isolation, cross-thread context propagation, lock transfer,
//! and concurrent same-process `Store` requests (`docs/plan-local/locks/kernel.md`).
mod common;

use aigit_core::git::MAIN;
use aigit_core::platform::{self, LockContext, LockGuard, check_not_held, export_env};
use aigit_core::request;
use aigit_core::store::Store;
use common::Repo;
use serde_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Barrier;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

static NEXT_DIR: AtomicUsize = AtomicUsize::new(1);

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "aigit-locks-it-{tag}-{}-{}",
        std::process::id(),
        NEXT_DIR.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn exported_paths(raw: Option<String>) -> Vec<PathBuf> {
    let Some(raw) = raw else {
        return Vec::new();
    };
    serde_json::from_str::<Vec<Value>>(&raw)
        .unwrap_or_else(|e| panic!("invalid exported AIGIT_LOCKS `{raw}`: {e}"))
        .into_iter()
        .filter_map(|item| item["path"].as_str().map(PathBuf::from))
        .collect()
}

fn has_path(paths: &[PathBuf], target: &Path) -> bool {
    let canon = fs::canonicalize(target).unwrap_or_else(|_| target.to_path_buf());
    paths
        .iter()
        .any(|p| fs::canonicalize(p).unwrap_or_else(|_| p.clone()) == canon)
}

#[test]
fn sibling_threads_wait_on_same_lock_instead_of_nested() {
    let dir = temp_dir("sibling-wait");
    let lock_path = dir.join("queue.lock");
    let t1_holds = Barrier::new(2);
    let t2_checked = Barrier::new(2);
    let stage = AtomicUsize::new(0);

    std::thread::scope(|s| {
        let h1 = s.spawn(|| {
            let guard = LockGuard::take(&lock_path).expect("t1 acquire");
            stage.store(1, Ordering::SeqCst);
            t1_holds.wait();
            t2_checked.wait();
            assert_eq!(stage.load(Ordering::SeqCst), 2);
            stage.store(3, Ordering::SeqCst);
            drop(guard);
        });
        let h2 = s.spawn(|| {
            t1_holds.wait();
            assert_eq!(stage.load(Ordering::SeqCst), 1);
            // Sibling holding the OS lock must NOT trigger `nested` on another sibling.
            assert!(
                check_not_held(&lock_path).is_ok(),
                "sibling must not see nested"
            );
            assert!(
                LockGuard::try_take(&lock_path)
                    .expect("try_take must not error")
                    .is_none(),
                "OS lock held by sibling must make try_take return None"
            );
            stage.store(2, Ordering::SeqCst);
            t2_checked.wait();
            let guard = LockGuard::take(&lock_path).expect("t2 must wait and acquire, not nested");
            assert_eq!(
                stage.load(Ordering::SeqCst),
                3,
                "t2 must acquire only after t1 dropped its guard"
            );
            drop(guard);
        });
        h1.join().unwrap();
        h2.join().unwrap();
    });

    // Repeated barrier-synchronized contention verifies both mutual exclusion
    // and zero false `nested` failures across sibling threads.
    let rounds = 12usize;
    let start_round = Barrier::new(2);
    let in_critical = AtomicBool::new(false);
    let entered = AtomicUsize::new(0);

    std::thread::scope(|s| {
        for _ in 0..2 {
            s.spawn(|| {
                for _ in 0..rounds {
                    start_round.wait();
                    let guard =
                        LockGuard::take(&lock_path).expect("contending sibling must not fail");
                    assert!(
                        !in_critical.swap(true, Ordering::SeqCst),
                        "two threads entered critical section simultaneously"
                    );
                    entered.fetch_add(1, Ordering::SeqCst);
                    std::thread::yield_now();
                    in_critical.store(false, Ordering::SeqCst);
                    drop(guard);
                }
            });
        }
    });
    assert_eq!(entered.load(Ordering::SeqCst), rounds * 2);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn sibling_callbacks_do_not_inherit_sibling_locks() {
    let dir = temp_dir("sibling-export");
    let lock_a = dir.join("a.lock");
    let priv_a = dir.join("priv-a.lock");
    let lock_b = dir.join("b.lock");
    let priv_b = dir.join("priv-b.lock");

    let all_held = Barrier::new(3);
    let all_checked = Barrier::new(3);

    std::thread::scope(|s| {
        let h1 = s.spawn(|| {
            let _ga = LockGuard::take(&lock_a).unwrap();
            let pa = LockGuard::try_take_private(&priv_a).unwrap().unwrap();
            all_held.wait();

            let env = exported_paths(export_env());
            assert!(has_path(&env, &lock_a), "{env:?}");
            assert!(!has_path(&env, &lock_b), "leaked sibling lock_b: {env:?}");
            assert!(!has_path(&env, &priv_a), "leaked private priv_a: {env:?}");
            assert!(!has_path(&env, &priv_b), "leaked sibling priv_b: {env:?}");

            let child = exported_paths(pa.child_env());
            assert!(has_path(&child, &lock_a), "{child:?}");
            assert!(has_path(&child, &priv_a), "{child:?}");
            assert!(
                !has_path(&child, &lock_b),
                "child_env leaked sibling lock_b: {child:?}"
            );
            assert!(
                !has_path(&child, &priv_b),
                "child_env leaked sibling priv_b: {child:?}"
            );
            assert!(check_not_held(&lock_b).is_ok());

            all_checked.wait();
        });

        let h2 = s.spawn(|| {
            let _gb = LockGuard::take(&lock_b).unwrap();
            let pb = LockGuard::try_take_private(&priv_b).unwrap().unwrap();
            all_held.wait();

            let env = exported_paths(export_env());
            assert!(has_path(&env, &lock_b), "{env:?}");
            assert!(!has_path(&env, &lock_a), "leaked sibling lock_a: {env:?}");
            assert!(!has_path(&env, &priv_a), "{env:?}");
            assert!(!has_path(&env, &priv_b), "{env:?}");

            let child = exported_paths(pb.child_env());
            assert!(has_path(&child, &lock_b), "{child:?}");
            assert!(has_path(&child, &priv_b), "{child:?}");
            assert!(!has_path(&child, &lock_a), "{child:?}");
            assert!(!has_path(&child, &priv_a), "{child:?}");
            assert!(check_not_held(&lock_a).is_ok());

            all_checked.wait();
        });

        let h3 = s.spawn(|| {
            all_held.wait();
            assert!(
                export_env().is_none(),
                "idle sibling must not inherit any sibling locks: {:?}",
                export_env()
            );
            assert!(check_not_held(&lock_a).is_ok());
            assert!(check_not_held(&lock_b).is_ok());
            assert!(check_not_held(&priv_a).is_ok());
            assert!(check_not_held(&priv_b).is_ok());
            all_checked.wait();
        });

        h1.join().unwrap();
        h2.join().unwrap();
        h3.join().unwrap();
    });

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn cross_thread_call_chain_blocks_a_to_b_to_a_and_isolates_siblings() {
    let dir = temp_dir("call-chain");
    let lock_a = dir.join("a.lock");
    let lock_b = dir.join("b.lock");
    let lock_c = dir.join("c.lock");

    let guard_a = LockGuard::take(&lock_a).unwrap();
    let ctx_a = LockContext::capture();

    let both_held = Barrier::new(2);
    let both_done = Barrier::new(2);

    std::thread::scope(|s| {
        let hb = s.spawn(|| {
            let _entered = ctx_a.enter();
            let _guard_b = LockGuard::take(&lock_b).unwrap();
            // A -> B -> A must fail fast with `nested`.
            let err = LockGuard::take(&lock_a)
                .err()
                .expect("A->B->A must fail fast with nested");
            assert_eq!(err.code, "nested");
            assert!(err.message.contains("a.lock"), "{}", err.message);

            both_held.wait();

            let env_b = exported_paths(export_env());
            assert!(has_path(&env_b, &lock_a), "{env_b:?}");
            assert!(has_path(&env_b, &lock_b), "{env_b:?}");
            assert!(
                !has_path(&env_b, &lock_c),
                "sibling C lock leaked to B: {env_b:?}"
            );
            assert!(check_not_held(&lock_c).is_ok());

            // Multi-hop A -> B -> D preserves both A and B locks, still without C.
            let ctx_b = LockContext::capture();
            std::thread::scope(|inner| {
                inner
                    .spawn(|| {
                        let _in_d = ctx_b.enter();
                        assert_eq!(LockGuard::take(&lock_a).err().unwrap().code, "nested");
                        assert_eq!(LockGuard::take(&lock_b).err().unwrap().code, "nested");
                        assert!(check_not_held(&lock_c).is_ok());
                        let env_d = exported_paths(export_env());
                        assert!(has_path(&env_d, &lock_a), "{env_d:?}");
                        assert!(has_path(&env_d, &lock_b), "{env_d:?}");
                        assert!(!has_path(&env_d, &lock_c), "{env_d:?}");
                    })
                    .join()
                    .unwrap();
            });

            both_done.wait();
        });

        let hc = s.spawn(|| {
            let _entered = ctx_a.enter();
            let _guard_c = LockGuard::take(&lock_c).unwrap();
            assert_eq!(LockGuard::take(&lock_a).err().unwrap().code, "nested");

            both_held.wait();

            let env_c = exported_paths(export_env());
            assert!(has_path(&env_c, &lock_a), "{env_c:?}");
            assert!(has_path(&env_c, &lock_c), "{env_c:?}");
            assert!(
                !has_path(&env_c, &lock_b),
                "sibling B lock leaked to C: {env_c:?}"
            );
            assert!(check_not_held(&lock_b).is_ok());

            both_done.wait();
        });

        hb.join().unwrap();
        hc.join().unwrap();
    });

    // Once A drops `guard_a`, a previously captured `ctx_a` must no longer report it held.
    drop(guard_a);
    std::thread::scope(|s| {
        s.spawn(|| {
            let _entered = ctx_a.enter();
            assert!(check_not_held(&lock_a).is_ok());
            assert!(export_env().is_none());
            let _re = LockGuard::take(&lock_a).expect("released ancestor lock must be acquirable");
        })
        .join()
        .unwrap();
    });

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn lock_transfer_moves_ownership_without_leaking_to_source_or_siblings() {
    let dir = temp_dir("transfer");
    let path_a = dir.join("sub-a.lock");
    let path_b = dir.join("sub-b.lock");

    let guard_a = LockGuard::try_take_private(&path_a).unwrap().unwrap();
    let guard_b = LockGuard::try_take_private(&path_b).unwrap().unwrap();
    // Deliberately capture before detach to verify detach invalidates prior Weak refs.
    let ctx_before = LockContext::capture();
    let transfer_a = guard_a.detach();
    let transfer_b = guard_b.detach();

    assert!(check_not_held(&path_a).is_ok());
    assert!(check_not_held(&path_b).is_ok());

    let both_attached = Barrier::new(2);
    let both_checked = Barrier::new(2);

    std::thread::scope(|s| {
        let h1 = s.spawn(|| {
            let _ctx = ctx_before.enter();
            let lock = transfer_a.attach();
            both_attached.wait();

            assert_eq!(check_not_held(&path_a).unwrap_err().code, "nested");
            assert!(check_not_held(&path_b).is_ok());
            let child = exported_paths(lock.child_env());
            assert!(has_path(&child, &path_a), "{child:?}");
            assert!(!has_path(&child, &path_b), "{child:?}");
            assert!(export_env().is_none());

            both_checked.wait();
            drop(lock);
        });
        let h2 = s.spawn(|| {
            let _ctx = ctx_before.enter();
            let lock = transfer_b.attach();
            both_attached.wait();

            assert_eq!(check_not_held(&path_b).unwrap_err().code, "nested");
            assert!(check_not_held(&path_a).is_ok());
            let child = exported_paths(lock.child_env());
            assert!(has_path(&child, &path_b), "{child:?}");
            assert!(!has_path(&child, &path_a), "{child:?}");
            assert!(export_env().is_none());

            both_checked.wait();
            drop(lock);
        });
        h1.join().unwrap();
        h2.join().unwrap();
    });

    // After workers drop the transferred locks, source thread sees neither held
    // and can re-acquire both cleanly without `nested` or deadlock.
    assert!(check_not_held(&path_a).is_ok());
    assert!(check_not_held(&path_b).is_ok());
    let _ra = LockGuard::take(&path_a).expect("re-acquire path_a");
    let _rb = LockGuard::take(&path_b).expect("re-acquire path_b");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn same_process_concurrent_stores_independent_reads_and_parallel_writes() {
    let repo = Repo::new("concurrent-stores");
    let base = repo.commit("base");
    let common = repo.dir().join(".git");
    let init_store = Store::init(&common, &repo.dir(), Some("main")).unwrap();

    // Prepare two disjoint trees against `base` (simulating two independent workdirs).
    let make_commit = |file: &str, content: &str, change: &str| {
        fs::write(repo.dir().join(file), format!("{content}\n")).unwrap();
        repo.git(&["add", file]);
        let tree = repo.git(&["write-tree"]);
        repo.git(&["reset", "-q", "--hard", &base]);
        let msg = format!("add {file}\n\nAigit-Change: {change}\n");
        init_store
            .git
            .commit_tree(
                &tree,
                &[&base],
                &msg,
                &init_store.git.ident(),
                1_700_000_001,
            )
            .unwrap()
    };
    let change_a = "11111111111111111111111111111111";
    let change_b = "22222222222222222222222222222222";
    let commit_a = make_commit("a.txt", "from-a", change_a);
    let commit_b = make_commit("b.txt", "from-b", change_b);
    drop(init_store);

    let read_barrier = Barrier::new(2);
    let write_barrier = Barrier::new(2);
    let land_barrier = Barrier::new(2);

    std::thread::scope(|s| {
        let common_ref = &common;
        let base_ref = &base;
        let read_ref = &read_barrier;
        let write_ref = &write_barrier;
        let land_ref = &land_barrier;
        let run_worker = |change: &'static str, commit: String| {
            s.spawn(move || {
                let store = Store::open(common_ref).unwrap();

                // 1. Concurrent independent reads in the same process.
                read_ref.wait();
                let main = request::handle(&store, &json!({"protocol": 2, "op": "main"})).unwrap();
                assert_eq!(main["main"].as_str(), Some(base_ref.as_str()), "{main}");
                let changes = request::handle(
                    &store,
                    &json!({"protocol": 2, "op": "changes", "open": true}),
                )
                .unwrap();
                assert!(changes["changes"].is_array(), "{changes}");

                // 2. Concurrent publishes contend on storage and conflict refresh locks.
                write_ref.wait();
                let pub_res = request::handle(
                    &store,
                    &json!({"protocol": 2, "op": "publish", "change": change, "commit": commit}),
                )
                .unwrap_or_else(|e| panic!("parallel publish failed for {change}: {e:?}"));
                assert_eq!(pub_res["added"], true, "{pub_res}");

                // 3. Concurrent enqueue + landing (contends directly on `queue.lock`).
                land_ref.wait();
                let enq = request::handle(
                    &store,
                    &json!({"protocol": 2, "op": "enqueue", "change": change, "version": commit}),
                )
                .unwrap_or_else(|e| panic!("parallel enqueue failed for {change}: {e:?}"));
                assert!(enq["entry"].as_i64().is_some(), "{enq}");
                let q = request::handle(&store, &json!({"protocol": 2, "op": "queue"}))
                    .unwrap_or_else(|e| panic!("parallel queue pass failed for {change}: {e:?}"));
                assert!(q["entries"].is_array(), "{q}");
            })
        };

        let ha = run_worker(change_a, commit_a);
        let hb = run_worker(change_b, commit_b);
        ha.join().unwrap();
        hb.join().unwrap();
    });

    // Verify real Git state at `refs/aigit/main` has BOTH landed files.
    let verify = Store::open(&common).unwrap();
    let main_commit = verify.git.ref_commit(MAIN).unwrap().expect("main ref");
    let a_body = repo.git(&["show", &format!("{main_commit}:a.txt")]);
    let b_body = repo.git(&["show", &format!("{main_commit}:b.txt")]);
    assert_eq!(a_body, "from-a");
    assert_eq!(b_body, "from-b");
    assert!(platform::export_env().is_none());
}
