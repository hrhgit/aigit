//! 真实进程在扫描和试锁之间相遇，或在移入回收站后中断。

use crate::common::{self, Lab, Out, disk_bin, make_tagged_cache};
use aigit_plugin_kit::fsutil;
use aigit_test_kit::wait_for_ok;
use std::fs;

fn paused_with<T>(lab: &Lab, args: &[&str], point: &str, change: impl FnOnce() -> T) -> (Out, T) {
    let gate = lab.root.join("before-lock");
    fs::create_dir(&gate).unwrap();
    let spec = format!("{point}:{}", gate.display());
    std::thread::scope(|scope| {
        let child = scope.spawn(|| {
            lab.exec(
                disk_bin(),
                &lab.repo(),
                args,
                &[
                    ("AIGIT_EXE", lab.aigit.to_str().unwrap()),
                    ("AIGIT_DISK_TEST_PAUSE", &spec),
                ],
                None,
            )
        });
        wait_for_ok("清理已到达并发屏障", || {
            gate.join("reached").exists().then_some(()).ok_or("扫描中")
        });
        assert_eq!(
            fsutil::probe_lock_busy(&lab.data_dir().join("disk/lock")).unwrap(),
            point != "before_sweep_lock"
        );
        let held = change();
        fs::write(gate.join("go"), b"1").unwrap();
        (child.join().unwrap(), held)
    })
}

fn paused(lab: &Lab, args: &[&str], change: impl FnOnce()) -> Out {
    paused_with(lab, args, "before_sweep_lock", change).0
}

fn assert_busy_without_failure(out: &Out, lab: &Lab) {
    assert_eq!(out.code, 0, "{} {}", out.out, out.err);
    assert_eq!(out.json["busy"], true, "{}", out.out);
    if let Ok(state) = fs::read_to_string(lab.data_dir().join("disk/state.json")) {
        let json: serde_json::Value = serde_json::from_str(&state).unwrap();
        assert!(json.get("round_failure").is_none(), "{json}");
    }
}

fn assert_kept(out: &Out, reason: &str) {
    assert_eq!(out.code, 0, "{} {}", out.out, out.err);
    assert_eq!(out.json["kept"][0]["reason"], reason, "{}", out.out);
}

#[test]
fn competing_clean_wins_and_old_plan_cannot_overwrite_or_clean_again() {
    let lab = Lab::new("sweep-race");
    let wt = lab.connect("worker");
    let cache = make_tagged_cache(&wt, "target", 20_000, 4096);
    let state = lab.data_dir().join("disk/state.json");
    let mut winner = Vec::new();
    let old = paused(&lab, &["clean", "--json"], || {
        let clean = lab.disk(&["clean", "--json"]);
        assert_eq!(
            clean.json["cleaned"].as_array().unwrap().len(),
            1,
            "{}",
            clean.out
        );
        assert!(!cache.exists());
        winner = fs::read(&state).unwrap();
        make_tagged_cache(&wt, "target", 20_000, 8192);
    });
    assert_busy_without_failure(&old, &lab);
    assert_eq!(fs::read(state).unwrap(), winner);
    assert_eq!(
        fs::metadata(cache.join("debug/artifact.bin"))
            .unwrap()
            .len(),
        8192
    );
}

#[test]
fn changed_sweep_plan_returns_busy_without_failure_record() {
    let lab = Lab::new("sweep-error");
    let cache = make_tagged_cache(&lab.repo(), "target", 20_000, 4096);
    let state = lab.data_dir().join("disk/state.json");
    let mut winner = Vec::new();
    let old = paused(&lab, &["clean", "--json"], || {
        let clean = lab.disk(&["clean", "--json"]);
        assert_eq!(clean.code, 0, "{} {}", clean.out, clean.err);
        assert_eq!(clean.json["cleaned"].as_array().unwrap().len(), 1);
        winner = fs::read(&state).unwrap();
        lab.config_set("aigit-disk.idle", "invalid");
    });
    assert_busy_without_failure(&old, &lab);
    assert_eq!(fs::read(state).unwrap(), winner);
    assert!(!cache.exists());
}

#[test]
fn shrink_in_another_worktree_back_under_the_limit_keeps_the_rest() {
    let lab = Lab::new("sweep-size");
    lab.config_set("aigit-disk.minFree", "0%");
    lab.config_set("aigit-disk.maxSize", "128k");
    let wt = lab.connect("worker");
    let small = make_tagged_cache(&wt, "target", 20_000, 8192);
    let large = make_tagged_cache(&lab.repo(), "target", 60, 256 * 1024);
    let args = ["clean", wt.to_str().unwrap(), "--json"];
    let old = paused(&lab, &args, || {
        fs::write(large.join("debug/artifact.bin"), b"x").unwrap();
    });
    assert_eq!(old.json["tight"], false, "{}", old.out);
    assert!(old.json["cleaned"].as_array().unwrap().is_empty());
    assert!(small.exists());
    let retry = lab.disk(&args);
    assert_eq!(retry.json["tight"], false);
    assert_eq!(retry.json["cleaned"], serde_json::json!([]));
}

#[test]
fn same_size_replacement_is_preserved() {
    let lab = Lab::new("sweep-replace");
    let cache = make_tagged_cache(&lab.repo(), "target", 20_000, 4096);
    let file = cache.join("debug/artifact.bin");
    let old = paused(&lab, &["clean", "--json"], || {
        let parent = fs::File::open(file.parent().unwrap()).unwrap();
        let before = parent.metadata().unwrap().modified().unwrap();
        let new = lab.root.join("replacement");
        fs::write(&new, vec![b'p'; 4096]).unwrap();
        fs::File::open(&new)
            .unwrap()
            .set_modified(file.metadata().unwrap().modified().unwrap())
            .unwrap();
        fs::rename(new, &file).unwrap();
        parent.set_modified(before).unwrap();
    });
    assert_kept(&old, "changed");
    assert_eq!(fs::read(file).unwrap(), vec![b'p'; 4096]);
}

#[test]
fn same_cache_under_a_replaced_parent_is_preserved() {
    let lab = Lab::new("sweep-parent");
    let owner = lab.data_dir().join("plugin");
    let cache = make_tagged_cache(&owner, "target", 20_000, 4096);
    let old = paused(&lab, &["clean", "--json"], || {
        let moved = lab.root.join("moved");
        fs::rename(&owner, &moved).unwrap();
        fs::create_dir(&owner).unwrap();
        fs::rename(moved.join("target"), &cache).unwrap();
    });
    assert_kept(&old, "changed");
    assert!(cache.join("debug/artifact.bin").is_file());
}

#[test]
fn tracked_file_in_old_cache_blocks_deletion() {
    let lab = Lab::new("sweep-index");
    let cache = make_tagged_cache(&lab.repo(), "target", 20_000, 4096);
    let old = paused(&lab, &["clean", "--json"], || {
        lab.git(&lab.repo(), &["add", "-f", "target/debug/artifact.bin"]);
    });
    assert_kept(&old, "changed");
    assert!(cache.join("debug/artifact.bin").is_file());
}

#[test]
fn private_rule_added_after_measurement_is_checked_before_removal() {
    let lab = Lab::new("sweep-private-rule");
    let wt = lab.repo();
    let cache = make_tagged_cache(&wt, "target", 20_000, 4096);
    lab.write(&wt, ".aigit/files/private", "*.key\n");
    let old = paused(&lab, &["clean", "--now", "--json"], || {
        lab.write(&wt, ".aigit/files/private", "target/debug/artifact.bin\n");
    });
    assert_kept(&old, "private");
    assert_eq!(
        old.json["kept"][0]["private_example"],
        "target/debug/artifact.bin"
    );
    assert!(cache.join("debug/artifact.bin").is_file());
}

#[test]
fn hold_acquired_after_measurement_protects_worktree() {
    let lab = Lab::new("sweep-held");
    let wt = lab.connect("worker");
    let cache = make_tagged_cache(&wt, "target", 20_000, 4096);
    let old = paused(&lab, &["clean", "--json"], || {
        lab.aigit(&wt, &["hold", "building", "--for", "600"]);
    });
    assert_eq!(
        old.json["kept"][0]["reason"], "held",
        "{} {}",
        old.out, old.err
    );
    assert!(cache.exists());
}

#[test]
fn occupied_worktree_lock_skips_clean_and_prune_even_without_a_hold() {
    let lab = Lab::new("sweep-worktree-busy");
    let wt = lab.connect("worker");
    let cache = make_tagged_cache(&wt, "target", 20_000, 4096);
    let gitdir = aigit_plugin_kit::git::discover_dirs(&wt, false)
        .unwrap()
        .git_dir;
    let lock = fsutil::lock_exclusive(&gitdir.join("aigit-work.lock")).unwrap();
    let clean = lab.disk(&["clean", "--now", "--json"]);
    assert_kept(&clean, "worktree_busy");
    let prune = lab.disk(&["prune", "--expire", "now", wt.to_str().unwrap(), "--json"]);
    assert_eq!(
        prune.json["dirs"][0]["reason"], "worktree_busy",
        "{}",
        prune.out
    );
    assert!(cache.join("debug/artifact.bin").is_file());
    drop(lock);
    let clean = lab.disk(&["clean", "--now", "--json"]);
    assert_eq!(clean.json["cleaned"].as_array().unwrap().len(), 1);
    assert!(!cache.exists());
}

#[test]
fn only_the_old_cache_is_removed_when_a_build_starts_after_rename() {
    let lab = Lab::new("sweep-handoff");
    let wt = lab.connect("worker");
    let cache = make_tagged_cache(&wt, "target", 20_000, 4096);
    let gitdir = aigit_plugin_kit::git::discover_dirs(&wt, false)
        .unwrap()
        .git_dir;
    let (out, ()) = paused_with(&lab, &["clean", "--json"], "after_cache_rename", || {
        assert!(!fsutil::probe_lock_busy(&gitdir.join("aigit-work.lock")).unwrap());
        assert!(!cache.exists());
        assert_eq!(
            fs::read_dir(lab.data_dir().join("disk/trash"))
                .unwrap()
                .count(),
            1
        );
        assert_eq!(lab.aigit(&wt, &["hold", "building"])["held"], true);
        make_tagged_cache(&wt, "target", 20_000, 8192);
    });
    assert_eq!(out.code, 0, "{} {}", out.out, out.err);
    assert_eq!(out.json["cleaned"].as_array().unwrap().len(), 1);
    assert_eq!(
        fs::metadata(cache.join("debug/artifact.bin"))
            .unwrap()
            .len(),
        8192
    );
    assert_eq!(
        fs::read_dir(lab.data_dir().join("disk/trash"))
            .unwrap()
            .count(),
        0
    );
    assert_kept(&lab.disk(&["clean", "--now", "--json"]), "held");
}

#[test]
fn worktree_lock_covers_the_last_check_through_rename_in_clean_and_prune() {
    for prune in [false, true] {
        let lab = Lab::new("sweep-last-check");
        let wt = if prune {
            lab.connect("worker")
        } else {
            lab.repo()
        };
        let cache = make_tagged_cache(&wt, "target", 20_000, 4096);
        let gitdir = aigit_plugin_kit::git::discover_dirs(&wt, false)
            .unwrap()
            .git_dir;
        let args: &[&str] = if prune {
            &["prune", "--expire", "now", wt.to_str().unwrap(), "--json"]
        } else {
            &["clean", "--json"]
        };
        let (out, ()) = paused_with(&lab, args, "before_cache_rename", || {
            assert!(cache.is_dir());
            assert!(fsutil::probe_lock_busy(&gitdir.join("aigit-work.lock")).unwrap());
            assert_eq!(lab.aigit(&wt, &["hold", "--list"])["held"], false);
        });
        assert_eq!(out.code, 0, "{} {}", out.out, out.err);
        assert!(!cache.exists());
        assert_eq!(wt.exists(), !prune);
        assert_eq!(
            fs::read_dir(lab.data_dir().join("disk/trash"))
                .unwrap()
                .count(),
            0
        );
    }
}

#[test]
fn interrupted_rename_leaves_no_state_and_next_round_empties_trash() {
    let lab = Lab::new("sweep-retry");
    let cache = make_tagged_cache(&lab.repo(), "target", 20_000, 4096);
    let trash = lab.data_dir().join("disk/trash");
    let killed = lab.exec(
        disk_bin(),
        &lab.repo(),
        &["clean"],
        &[
            ("AIGIT_EXE", lab.aigit.to_str().unwrap()),
            ("AIGIT_DISK_FAILPOINT", "after_cache_rename"),
        ],
        None,
    );
    assert_eq!(killed.code, 99, "{} {}", killed.out, killed.err);
    assert_eq!(fs::read_dir(&trash).unwrap().count(), 1);
    assert!(!cache.exists());
    assert!(!lab.data_dir().join("disk/state.json").exists());
    make_tagged_cache(&lab.repo(), "target", 20_000, 8192);
    let retry = lab.disk(&["clean", "--json"]);
    assert_eq!(retry.code, 0, "{} {}", retry.out, retry.err);
    assert_eq!(fs::read_dir(&trash).unwrap().count(), 0);
    assert!(!cache.exists());
    assert!(lab.data_dir().join("disk/state.json").is_file());
}

#[cfg(unix)]
#[test]
fn swapped_owner_cannot_move_cleanup_outside_center() {
    let lab = Lab::new("sweep-owner");
    let owner = lab.data_dir().join("plugin");
    make_tagged_cache(&owner, "target", 20_000, 4096);
    let moved = lab.root.join("moved");
    let old = paused(&lab, &["clean", "--json"], || {
        fs::rename(&owner, &moved).unwrap();
        std::os::unix::fs::symlink(&moved, &owner).unwrap();
    });
    assert_kept(&old, "changed");
    assert!(moved.join("target/debug/artifact.bin").is_file());
}

#[test]
fn lock_contention_returns_busy_without_state_or_deletion() {
    let lab = Lab::new("sweep-lock-busy");
    let cache = make_tagged_cache(&lab.repo(), "target", 20_000, 4096);
    let (out, held) = paused_with(&lab, &["clean", "--json"], "before_sweep_lock", || {
        fsutil::try_lock_exclusive(&lab.data_dir().join("disk/lock"))
            .unwrap()
            .expect("test lock acquired")
    });
    drop(held);
    assert_busy_without_failure(&out, &lab);
    assert!(cache.join("debug/artifact.bin").is_file());
    assert!(!lab.data_dir().join("disk/state.json").exists());
}

#[test]
fn shared_cache_survives_when_another_cache_shrinks_before_removal() {
    let lab = Lab::new("shared-cache-stale-limit");
    lab.config_set("aigit-disk.minFree", "0%");
    lab.config_set("aigit-disk.maxSize", "128k");
    let shared = common::make_shared_cache(&lab.data_dir(), "test/cache/old", 20_000, 8192);
    let large = make_tagged_cache(&lab.repo(), "target", 60, 256 * 1024);
    let out = paused_with(&lab, &["clean", "--json"], "before_size_verify", || {
        fs::write(large.join("debug/artifact.bin"), b"x").unwrap();
    })
    .0;
    assert_kept(&out, "space_ok");
    assert_eq!(out.json["tight"], false, "{}", out.out);
    assert!(shared.exists());
}

#[test]
fn project_shrinking_before_removal_preserves_cache() {
    let lab = Lab::new("project-shrink");
    lab.config_set("aigit-disk.minFree", "0%");
    let old = make_tagged_cache(&lab.repo(), "target", 20_000, 8192);
    let baseline = lab.disk(&["du", "--json"]).json["project"]["bytes"]
        .as_u64()
        .unwrap();
    lab.config_set(
        "aigit-disk.maxProjectSize",
        &(baseline + 512 * 1024).to_string(),
    );
    let file = lab.repo().join("large");
    fs::write(&file, vec![1; 1024 * 1024]).unwrap();
    let out = paused_with(&lab, &["clean", "--json"], "before_size_verify", || {
        fs::remove_file(file).unwrap();
    })
    .0;
    assert_kept(&out, "space_ok");
    assert!(old.exists());
}

#[test]
fn project_recheck_reads_cache_contents_again_before_removing_another_block() {
    let lab = Lab::new("project-cache-shrink");
    lab.config_set("aigit-disk.minFree", "0%");
    let old = make_tagged_cache(&lab.repo(), "target", 20_000, 8192);
    let recent = make_tagged_cache(&lab.connect("worker"), "target", 60, 1024 * 1024);
    let used = lab.disk(&["du", "--json"]).json["project"]["bytes"]
        .as_u64()
        .unwrap();
    lab.config_set(
        "aigit-disk.maxProjectSize",
        &(used - 512 * 1024).to_string(),
    );
    let out = paused_with(&lab, &["clean", "--json"], "before_size_verify", || {
        fs::write(recent.join("debug/artifact.bin"), b"x").unwrap();
    })
    .0;
    assert_kept(&out, "space_ok");
    assert_eq!(out.json["project"]["over"], 0, "{}", out.out);
    assert!(old.exists() && recent.exists());
}

#[test]
fn shrink_at_locked_size_barrier_keeps_the_rest() {
    let lab = Lab::new("sweep-size-barrier");
    lab.config_set("aigit-disk.minFree", "0%");
    lab.config_set("aigit-disk.maxSize", "128k");
    let wt = lab.connect("worker");
    let small = make_tagged_cache(&wt, "target", 20_000, 8192);
    let large = make_tagged_cache(&lab.repo(), "target", 60, 256 * 1024);
    let args = ["clean", wt.to_str().unwrap(), "--json"];
    let out = paused_with(&lab, &args, "before_size_verify", || {
        fs::write(large.join("debug/artifact.bin"), b"x").unwrap();
    })
    .0;
    assert_eq!(out.json["tight"], false, "{}", out.out);
    assert!(out.json["cleaned"].as_array().unwrap().is_empty());
    assert!(small.exists());
}

#[test]
fn worktree_locked_after_scan_is_kept() {
    let lab = Lab::new("sweep-worktree-locked");
    let wt = lab.connect("worker");
    let cache = make_tagged_cache(&wt, "target", 20_000, 4096);
    let out = paused(&lab, &["clean", "--json"], || {
        lab.git(&lab.repo(), &["worktree", "lock", wt.to_str().unwrap()]);
    });
    assert_kept(&out, "locked");
    assert!(cache.join("debug/artifact.bin").is_file());
}

#[test]
fn prelocked_worktree_does_not_block_other_caches_under_budget_pressure() {
    let lab = Lab::new("prelocked");
    lab.config_set("aigit-disk.minFree", "0%");
    lab.config_set("aigit-disk.maxSize", "1k");
    let worker = lab.connect("locked");
    let locked = make_tagged_cache(&worker, "target", 30_000, 4096);
    lab.git(&lab.repo(), &["worktree", "lock", worker.to_str().unwrap()]);
    let other = lab.connect("other");
    for path in [&lab.repo(), &other] {
        make_tagged_cache(path, "target", 20_000, 4096);
    }
    let out = lab.disk(&["clean", "--json"]);
    assert_kept(&out, "locked");
    assert_eq!(
        out.json["cleaned"].as_array().unwrap().len(),
        2,
        "{}",
        out.out
    );
    assert!(locked.exists());
}

#[test]
fn one_changed_cache_does_not_interrupt_or_multiply_other_reviews() {
    for count in [4, 8] {
        let lab = Lab::new("review-count");
        lab.config_set("aigit-disk.idle", "0");
        lab.config_set("aigit-disk.minFree", "0%");
        lab.config_set("aigit-disk.maxSize", "1k");
        let owner = lab.data_dir().join("builds");
        let changed = make_tagged_cache(&owner, "changing", 300, 8192);
        for n in 1..count {
            make_tagged_cache(&owner, &format!("cache-{n}"), 100, 4096);
        }

        let trace = lab.root.join("trace");
        fs::create_dir(&trace).unwrap();
        let gate = lab.root.join("gate");
        let spec = format!("before_size_verify:{}", gate.display());
        let out = std::thread::scope(|scope| {
            let child = scope.spawn(|| {
                lab.exec(
                    disk_bin(),
                    &lab.repo(),
                    &["clean", "--json"],
                    &[
                        ("AIGIT_EXE", lab.aigit.to_str().unwrap()),
                        ("AIGIT_DISK_TEST_PAUSE", &spec),
                        ("GIT_TRACE2_EVENT", trace.to_str().unwrap()),
                    ],
                    None,
                )
            });
            wait_for_ok("到达预算复核", || {
                gate.join("reached").exists().then_some(()).ok_or("未到达")
            });
            let artifact = changed.join("debug/artifact.bin");
            fs::write(&artifact, vec![b'x'; 16384]).unwrap();
            fs::write(gate.join("go"), b"1").unwrap();
            // Keep writing as the other candidates are reviewed; only this block may change.
            while !child.is_finished() {
                fs::write(&artifact, vec![b'y'; 16384]).unwrap();
                std::thread::sleep(std::time::Duration::from_millis(2));
            }
            child.join().unwrap()
        });
        assert_kept(&out, "changed");
        assert_eq!(
            out.json["cleaned"].as_array().unwrap().len(),
            count - 1,
            "{}",
            out.out
        );
        assert!(changed.exists());
        let review_count = common::collect_git_trace(&trace)
            .into_iter()
            .filter(|command| command == "worktree")
            .count();
        // One discovery and at most one Git worktree listing per candidate.
        assert!(
            (count..=count + 1).contains(&review_count),
            "{count} caches, {review_count} listings"
        );
    }
}

#[test]
fn config_changed_during_review_stops_the_whole_round() {
    let lab = Lab::new("config-changed");
    let cache = make_tagged_cache(&lab.repo(), "target", 20_000, 4096);
    let other = make_tagged_cache(&lab.repo(), "build", 10_000, 4096);
    let out = paused_with(&lab, &["clean", "--json"], "after_review_verify", || {
        lab.config_set("aigit-disk.idle", "40000");
    })
    .0;
    assert_busy_without_failure(&out, &lab);
    assert!(cache.exists());
    assert!(other.exists());
}
