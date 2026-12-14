//! 真实进程在扫描和试锁之间相遇，或在移入回收站后中断。

mod common;

use aigit_plugin_kit::{fsutil, testing::wait_for_ok};
use common::{DISK, Lab, Out, make_tagged_cache};
use std::fs;

fn paused_with<T>(lab: &Lab, args: &[&str], point: &str, change: impl FnOnce() -> T) -> (Out, T) {
    let gate = lab.root.join("before-lock");
    fs::create_dir(&gate).unwrap();
    let spec = format!("{point}:{}", gate.display());
    std::thread::scope(|scope| {
        let child = scope.spawn(|| {
            lab.exec(
                DISK,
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

#[test]
fn competing_clean_wins_and_old_plan_cannot_overwrite_or_clean_again() {
    let lab = Lab::new("sweep-race");
    let wt = lab.connect("worker");
    let cache = make_tagged_cache(&wt, "target", 20_000, 4096);
    let state = lab.data_dir().join("disk/state.json");
    let mut winner = Vec::new();
    let old = paused(&lab, &["clean", "--now", "--json"], || {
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
    let state = lab.data_dir().join("disk/state.json");
    let mut winner = Vec::new();
    let old = paused(&lab, &["sweep", "--json"], || {
        assert_eq!(lab.sweep().code, 0);
        winner = fs::read(&state).unwrap();
        lab.config_set("aigit-disk.idle", "invalid");
    });
    assert_busy_without_failure(&old, &lab);
    assert_eq!(fs::read(state).unwrap(), winner);
}

#[test]
fn shrink_in_another_worktree_does_not_override_idle() {
    let lab = Lab::new("sweep-size");
    lab.config_set("aigit-disk.minFree", "0%");
    lab.config_set("aigit-disk.maxSize", "128k");
    let wt = lab.connect("worker");
    let recent = make_tagged_cache(&wt, "target", 300, 8192);
    let large = make_tagged_cache(&lab.repo(), "target", 60, 256 * 1024);
    let args = ["clean", wt.to_str().unwrap(), "--json"];
    let old = paused(&lab, &args, || {
        fs::write(large.join("debug/artifact.bin"), b"x").unwrap();
    });
    assert_busy_without_failure(&old, &lab);
    assert!(recent.exists());
    let retry = lab.disk(&args);
    assert_eq!(retry.json["tight"], false);
    assert_eq!(retry.json["cleaned"], serde_json::json!([]));
}

#[test]
fn same_size_replacement_is_preserved_even_with_now() {
    let lab = Lab::new("sweep-replace");
    let cache = make_tagged_cache(&lab.repo(), "target", 20_000, 4096);
    let file = cache.join("debug/artifact.bin");
    let old = paused(&lab, &["clean", "--now", "--json"], || {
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
    assert_busy_without_failure(&old, &lab);
    assert_eq!(fs::read(file).unwrap(), vec![b'p'; 4096]);
}

#[test]
fn cache_changed_after_atomic_move_is_restored_and_reported_busy() {
    let lab = Lab::new("sweep-after-move");
    let cache = make_tagged_cache(&lab.repo(), "target", 20_000, 4096);
    let artifact = cache.join("debug/artifact.bin");
    let staging = lab.data_dir().join("disk/staging");
    let out = paused_with(
        &lab,
        &["clean", "--now", "--json"],
        "after_cache_rename_before_verify",
        || {
            let moved = fs::read_dir(&staging)
                .unwrap()
                .next()
                .unwrap()
                .unwrap()
                .path();
            fs::write(moved.join("debug/artifact.bin"), vec![b'n'; 4096]).unwrap();
        },
    )
    .0;
    assert_busy_without_failure(&out, &lab);
    assert_eq!(fs::read(artifact).unwrap(), vec![b'n'; 4096]);
    assert_eq!(fs::read_dir(&staging).unwrap().count(), 0);
}

#[test]
fn same_cache_under_a_replaced_parent_is_preserved() {
    let lab = Lab::new("sweep-parent");
    let owner = lab.data_dir().join("plugin");
    let cache = make_tagged_cache(&owner, "target", 20_000, 4096);
    let old = paused(&lab, &["clean", "--now", "--json"], || {
        let moved = lab.root.join("moved");
        fs::rename(&owner, &moved).unwrap();
        fs::create_dir(&owner).unwrap();
        fs::rename(moved.join("target"), &cache).unwrap();
    });
    assert_busy_without_failure(&old, &lab);
    assert!(cache.join("debug/artifact.bin").is_file());
}

#[test]
fn tracked_file_in_old_cache_blocks_deletion() {
    let lab = Lab::new("sweep-index");
    let cache = make_tagged_cache(&lab.repo(), "target", 20_000, 4096);
    let old = paused(&lab, &["clean", "--now", "--json"], || {
        lab.git(&lab.repo(), &["add", "-f", "target/debug/artifact.bin"]);
    });
    assert_busy_without_failure(&old, &lab);
    assert!(cache.join("debug/artifact.bin").is_file());
}

#[test]
fn hold_acquired_after_measurement_protects_worktree() {
    let lab = Lab::new("sweep-held");
    let wt = lab.connect("worker");
    let cache = make_tagged_cache(&wt, "target", 20_000, 4096);
    let old = paused(&lab, &["clean", "--now", "--json"], || {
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
fn interrupted_rename_leaves_no_state_and_retry_preserves_staging_durably() {
    let lab = Lab::new("sweep-retry");
    lab.config_set("aigit-disk.minFree", "0%");
    let cache = make_tagged_cache(&lab.repo(), "target", 20_000, 4096);
    let staging = lab.data_dir().join("disk/staging");
    let preserved = lab.data_dir().join("disk/preserved");
    let killed = lab.exec(
        DISK,
        &lab.repo(),
        &["clean"],
        &[
            ("AIGIT_EXE", lab.aigit.to_str().unwrap()),
            ("AIGIT_DISK_FAILPOINT", "after_cache_rename"),
        ],
        None,
    );
    assert_eq!(killed.code, 99, "{} {}", killed.out, killed.err);
    assert_eq!(fs::read_dir(&staging).unwrap().count(), 1);
    assert!(!cache.exists());
    assert!(!lab.data_dir().join("disk/state.json").exists());
    make_tagged_cache(&lab.repo(), "target", 0, 8192);
    assert_eq!(lab.sweep().code, 0);
    assert_eq!(fs::read_dir(&staging).unwrap().count(), 0);
    let saved = fs::read_dir(&preserved)
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    assert_eq!(
        fs::metadata(saved.join("debug/artifact.bin"))
            .unwrap()
            .len(),
        4096
    );
    assert!(cache.is_dir());
}

#[cfg(unix)]
#[test]
fn swapped_owner_cannot_move_cleanup_outside_center() {
    let lab = Lab::new("sweep-owner");
    let owner = lab.data_dir().join("plugin");
    make_tagged_cache(&owner, "target", 20_000, 4096);
    let moved = lab.root.join("moved");
    let old = paused(&lab, &["sweep", "--json"], || {
        fs::rename(&owner, &moved).unwrap();
        std::os::unix::fs::symlink(&moved, &owner).unwrap();
    });
    assert_busy_without_failure(&old, &lab);
    assert!(moved.join("target/debug/artifact.bin").is_file());
}

#[test]
fn lock_contention_returns_busy_without_state_or_deletion() {
    let lab = Lab::new("sweep-lock-busy");
    let cache = make_tagged_cache(&lab.repo(), "target", 20_000, 4096);
    let (out, held) = paused_with(&lab, &["sweep", "--json"], "before_sweep_lock", || {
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
fn changed_cache_at_locked_size_barrier_returns_busy() {
    let lab = Lab::new("sweep-size-barrier");
    lab.config_set("aigit-disk.minFree", "0%");
    lab.config_set("aigit-disk.maxSize", "128k");
    let wt = lab.connect("worker");
    let recent = make_tagged_cache(&wt, "target", 300, 8192);
    let large = make_tagged_cache(&lab.repo(), "target", 60, 256 * 1024);
    let args = ["clean", wt.to_str().unwrap(), "--json"];
    let out = paused_with(&lab, &args, "before_size_verify", || {
        fs::write(large.join("debug/artifact.bin"), b"x").unwrap();
    })
    .0;
    assert_busy_without_failure(&out, &lab);
    assert!(recent.exists());
}

#[test]
fn worktree_locked_after_scan_returns_busy() {
    let lab = Lab::new("sweep-worktree-locked");
    let wt = lab.connect("worker");
    let cache = make_tagged_cache(&wt, "target", 20_000, 4096);
    let out = paused(&lab, &["clean", "--now", "--json"], || {
        lab.git(&lab.repo(), &["worktree", "lock", wt.to_str().unwrap()]);
    });
    assert_busy_without_failure(&out, &lab);
    assert!(cache.join("debug/artifact.bin").is_file());
}
