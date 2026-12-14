//! 回归测试：覆盖目录句柄清理锁与删除路径的核心竞态——
//! 1) 工作目录或其父目录在复核后/改名前被换成新目录或指向外部受害目录的软链接；
//! 2) `trash/`、`staging/`、`disk/` 被软链接替换并在连续多轮下保持外部目录无损；
//! 3) 最终复核与自底向上删除之间及删除中途的并发改动或目录替换。

#![cfg(target_os = "linux")]

mod common;

use aigit_plugin_kit::{fsutil, platform, testing::wait_for_ok};
use common::{DISK, Lab, Out, make_tagged_cache, set_tree_age};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

fn paused_at<T>(lab: &Lab, args: &[&str], point: &str, change: impl FnOnce() -> T) -> (Out, T) {
    static GATE_SEQ: AtomicU64 = AtomicU64::new(0);
    let gate = lab.root.join(format!(
        "gate-{}-{}",
        point,
        GATE_SEQ.fetch_add(1, Ordering::Relaxed)
    ));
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
            gate.join("reached")
                .exists()
                .then_some(())
                .ok_or("等待屏障")
        });
        assert_eq!(
            fsutil::probe_lock_busy(&lab.data_dir().join("disk/lock")).unwrap(),
            point != "before_sweep_lock"
        );
        let res = change();
        fs::write(gate.join("go"), b"1").unwrap();
        (child.join().unwrap(), res)
    })
}

fn assert_busy_without_failure(out: &Out, lab: &Lab) {
    assert_eq!(out.code, 0, "{} {}", out.out, out.err);
    assert_eq!(out.json["busy"], true, "{}", out.out);
    if let Ok(state) = fs::read_to_string(lab.data_dir().join("disk/state.json")) {
        let json: serde_json::Value = serde_json::from_str(&state).unwrap();
        assert!(json.get("round_failure").is_none(), "{json}");
    }
}

fn assert_failed_closed(out: &Out) {
    assert_ne!(out.code, 0, "expected fail-closed: {} {}", out.out, out.err);
    assert_eq!(out.json["ok"], false, "{}", out.out);
}

fn single_child(dir: &Path) -> PathBuf {
    let entries: Vec<PathBuf> = fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect();
    assert_eq!(
        entries.len(),
        1,
        "expected 1 entry in {}: {entries:?}",
        dir.display()
    );
    entries.into_iter().next().unwrap()
}

fn assert_dir_empty_or_absent(dir: &Path) {
    assert!(
        !dir.exists() || fs::read_dir(dir).unwrap().count() == 0,
        "expected empty dir: {}",
        dir.display()
    );
}

fn add_nested_worktree(
    lab: &Lab,
    box_name: &str,
    wt_name: &str,
    branch: &str,
) -> (PathBuf, PathBuf) {
    let wt_box = lab.root.join(box_name);
    fs::create_dir_all(&wt_box).unwrap();
    let wt = wt_box.join(wt_name);
    lab.git(
        &lab.repo(),
        &["worktree", "add", "-q", "-b", branch, wt.to_str().unwrap()],
    );
    (wt_box, wt)
}

#[test]
fn worktree_parent_replaced_with_new_dir_after_verify_is_preserved() {
    let lab = Lab::new("guard-wt-parent-dir");
    let (wt_box, wt) = add_nested_worktree(&lab, "wt-box", "worker", "box-dir-wt");
    let cache = make_tagged_cache(&wt, "target", 20_000, 4096);
    let out = paused_at(
        &lab,
        &["clean", "--now", "--json"],
        "after_review_verify",
        || {
            let moved = lab.root.join("moved-box");
            fs::rename(&wt_box, &moved).unwrap();
            fs::create_dir(&wt_box).unwrap();
            fs::rename(moved.join("worker"), &wt).unwrap();
        },
    )
    .0;
    assert_busy_without_failure(&out, &lab);
    assert!(cache.join("debug/artifact.bin").is_file());
}

#[cfg(unix)]
#[test]
fn worktree_parent_replaced_with_symlink_after_verify_is_preserved() {
    let lab = Lab::new("guard-wt-parent-link");
    let (wt_box, wt) = add_nested_worktree(&lab, "wt-box", "worker", "box-link-wt");
    make_tagged_cache(&wt, "target", 20_000, 4096);
    let moved = lab.root.join("moved-box");
    let out = paused_at(
        &lab,
        &["clean", "--now", "--json"],
        "after_review_verify",
        || {
            fs::rename(&wt_box, &moved).unwrap();
            std::os::unix::fs::symlink(&moved, &wt_box).unwrap();
        },
    )
    .0;
    assert_busy_without_failure(&out, &lab);
    assert!(moved.join("worker/target/debug/artifact.bin").is_file());
    assert_dir_empty_or_absent(&lab.data_dir().join("disk/staging"));
}

#[cfg(unix)]
#[test]
fn worktree_replaced_with_symlink_after_verify_is_preserved() {
    let lab = Lab::new("guard-wt-link");
    let wt = lab.connect("worker");
    make_tagged_cache(&wt, "target", 20_000, 4096);
    let moved = lab.root.join("moved-worker");
    let out = paused_at(
        &lab,
        &["clean", "--now", "--json"],
        "after_review_verify",
        || {
            fs::rename(&wt, &moved).unwrap();
            std::os::unix::fs::symlink(&moved, &wt).unwrap();
        },
    )
    .0;
    assert_busy_without_failure(&out, &lab);
    assert!(moved.join("target/debug/artifact.bin").is_file());
    assert_dir_empty_or_absent(&lab.data_dir().join("disk/staging"));
}

#[cfg(unix)]
#[test]
fn worktree_symlink_swap_to_external_victim_before_rename_never_moves_or_deletes_victim() {
    let lab = Lab::new("guard-wt-pre-rename-victim");
    let wt = lab.connect("worker");
    make_tagged_cache(&wt, "target", 20_000, 4096);
    let moved = lab.root.join("moved-worker");
    let outside = lab.root.join("outside-victim");
    let victim_cache = make_tagged_cache(&outside, "target", 20_000, 128);
    fs::write(victim_cache.join("precious.txt"), "must-stay-outside").unwrap();

    let out = paused_at(
        &lab,
        &["clean", "--now", "--json"],
        "before_cache_rename",
        || {
            fs::rename(&wt, &moved).unwrap();
            std::os::unix::fs::symlink(&outside, &wt).unwrap();
        },
    )
    .0;
    assert_busy_without_failure(&out, &lab);
    assert_dir_empty_or_absent(&lab.data_dir().join("disk/staging"));
    assert_dir_empty_or_absent(&lab.data_dir().join("disk/trash"));
    // 外部受害目录未被移动、未被删除，原缓存也被无覆盖放回原 inode。
    assert_eq!(
        fs::read_to_string(victim_cache.join("precious.txt")).unwrap(),
        "must-stay-outside"
    );
    assert!(moved.join("target/debug/artifact.bin").is_file());

    // 第二轮在软链接仍在的情况下再跑，外部受害目录依旧毫发无损。
    let round2 = lab.disk(&["clean", "--now", "--json"]);
    assert_eq!(round2.code, 0, "{} {}", round2.out, round2.err);
    assert_eq!(
        fs::read_to_string(victim_cache.join("precious.txt")).unwrap(),
        "must-stay-outside"
    );
}

#[cfg(unix)]
#[test]
fn worktree_parent_symlink_swap_to_external_victim_before_rename_never_moves_or_deletes_victim() {
    let lab = Lab::new("guard-parent-pre-rename-victim");
    let (wt_box, wt) = add_nested_worktree(&lab, "wt-box", "worker", "pre-rename-parent");
    make_tagged_cache(&wt, "target", 20_000, 4096);
    let moved = lab.root.join("moved-box");
    let outside_box = lab.root.join("outside-box");
    let victim_cache = make_tagged_cache(&outside_box.join("worker"), "target", 20_000, 128);
    fs::write(victim_cache.join("precious.txt"), "parent-victim").unwrap();

    let out = paused_at(
        &lab,
        &["clean", "--now", "--json"],
        "before_cache_rename",
        || {
            fs::rename(&wt_box, &moved).unwrap();
            std::os::unix::fs::symlink(&outside_box, &wt_box).unwrap();
        },
    )
    .0;
    assert_busy_without_failure(&out, &lab);
    assert_dir_empty_or_absent(&lab.data_dir().join("disk/staging"));
    assert_eq!(
        fs::read_to_string(victim_cache.join("precious.txt")).unwrap(),
        "parent-victim"
    );
    assert!(moved.join("worker/target/debug/artifact.bin").is_file());

    // 连续第二轮仍不能触及外部受害目录。
    let round2 = lab.disk(&["clean", "--now", "--json"]);
    assert_eq!(round2.code, 0, "{} {}", round2.out, round2.err);
    assert_eq!(
        fs::read_to_string(victim_cache.join("precious.txt")).unwrap(),
        "parent-victim"
    );
}

#[cfg(unix)]
#[test]
fn symlink_trash_and_staging_dirs_fail_closed_across_consecutive_rounds() {
    for subdir in ["trash", "staging"] {
        let lab = Lab::new(&format!("guard-{subdir}-link"));
        let wt = lab.connect("worker");
        let cache = make_tagged_cache(&wt, "target", 20_000, 4096);

        let outside = lab.root.join(format!("outside-{subdir}"));
        fs::create_dir_all(outside.join("keep-dir")).unwrap();
        fs::write(outside.join("keep.txt"), "precious").unwrap();
        fs::write(outside.join("keep-dir/data.bin"), "keep-me").unwrap();

        let disk_dir = lab.data_dir().join("disk");
        fs::create_dir_all(&disk_dir).unwrap();
        std::os::unix::fs::symlink(&outside, disk_dir.join(subdir)).unwrap();

        // dry-run 保持只读可用，不触碰外部目录与缓存。
        let dry = lab.disk(&["clean", "-n", "--now", "--json"]);
        assert_eq!(dry.code, 0, "{subdir}: {} {}", dry.out, dry.err);
        assert_eq!(dry.json["dry_run"], true);
        assert_eq!(dry.json["cleaned"].as_array().unwrap().len(), 1);

        // 连续两轮真实清理都必须失败关闭，绝不清空或移入外部目录。
        for round in 1..=2 {
            let real = lab.disk(&["clean", "--now", "--json"]);
            assert_failed_closed(&real);
            assert_eq!(
                real.json["error"], "unsafe_path",
                "{subdir} round {round}: {}",
                real.out
            );
            assert_eq!(
                fs::read_to_string(outside.join("keep.txt")).unwrap(),
                "precious"
            );
            assert_eq!(
                fs::read_to_string(outside.join("keep-dir/data.bin")).unwrap(),
                "keep-me"
            );
            assert_eq!(fs::read_dir(&outside).unwrap().count(), 2);
            assert!(cache.join("debug/artifact.bin").is_file());
        }
    }
}

#[cfg(unix)]
#[test]
fn symlink_disk_state_dir_fails_closed_without_touching_external_dir() {
    let lab = Lab::new("guard-state-link");
    let wt = lab.connect("worker");
    let cache = make_tagged_cache(&wt, "target", 20_000, 4096);

    let outside = lab.root.join("outside-disk");
    fs::create_dir_all(outside.join("trash")).unwrap();
    fs::write(outside.join("trash/precious.bin"), "untouched").unwrap();

    let disk_dir = lab.data_dir().join("disk");
    let _ = fs::remove_dir_all(&disk_dir);
    std::os::unix::fs::symlink(&outside, &disk_dir).unwrap();

    for _ in 0..2 {
        let clean = lab.disk(&["clean", "--now", "--json"]);
        assert_failed_closed(&clean);
        assert_eq!(clean.json["error"], "unsafe_path", "{}", clean.out);
    }
    let sweep = lab.sweep();
    assert_ne!(sweep.code, 0, "{} {}", sweep.out, sweep.err);

    assert_eq!(
        fs::read_to_string(outside.join("trash/precious.bin")).unwrap(),
        "untouched"
    );
    assert!(!outside.join("lock").exists());
    assert!(!outside.join("staging").exists());
    assert!(!outside.join("state.json").exists());
    assert!(cache.join("debug/artifact.bin").is_file());
}

#[cfg(unix)]
#[test]
fn staging_symlink_swap_after_verify_never_deletes_external_dir() {
    let lab = Lab::new("guard-staging-swap-delete");
    make_tagged_cache(&lab.repo(), "target", 20_000, 4096);
    let staging = lab.data_dir().join("disk/staging");
    let outside = lab.root.join("outside-victim");
    let moved_staging = lab.root.join("moved-staging");

    let (out, staged_name) = paused_at(
        &lab,
        &["clean", "--now", "--json"],
        "after_verify_before_delete",
        || {
            let entry = single_child(&staging);
            let name = entry.file_name().unwrap().to_os_string();
            let fake_target = outside.join(&name);
            fs::create_dir_all(&fake_target).unwrap();
            fs::write(fake_target.join("precious.txt"), "must-survive").unwrap();
            fs::rename(&staging, &moved_staging).unwrap();
            std::os::unix::fs::symlink(&outside, &staging).unwrap();
            name
        },
    );
    assert_failed_closed(&out);
    assert_eq!(
        fs::read_to_string(outside.join(&staged_name).join("precious.txt")).unwrap(),
        "must-survive"
    );
    assert!(
        moved_staging
            .join(&staged_name)
            .join("debug/artifact.bin")
            .is_file()
    );
    // 连续第二轮仍失败关闭且不触碰外部目录。
    let round2 = lab.disk(&["clean", "--now", "--json"]);
    assert_failed_closed(&round2);
    assert_eq!(
        fs::read_to_string(outside.join(&staged_name).join("precious.txt")).unwrap(),
        "must-survive"
    );
}

#[test]
fn new_file_after_final_verify_before_delete_is_restored() {
    let lab = Lab::new("guard-new-file-delete");
    let cache = make_tagged_cache(&lab.repo(), "target", 20_000, 4096);
    let staging = lab.data_dir().join("disk/staging");
    let out = paused_at(
        &lab,
        &["clean", "--now", "--json"],
        "after_verify_before_delete",
        || {
            let moved = single_child(&staging);
            fs::write(moved.join("debug/fresh.bin"), b"new-concurrent-file").unwrap();
        },
    )
    .0;
    assert_busy_without_failure(&out, &lab);
    assert_eq!(
        fs::read(cache.join("debug/fresh.bin")).unwrap(),
        b"new-concurrent-file"
    );
    assert!(cache.join("debug/artifact.bin").is_file());
    assert_dir_empty_or_absent(&staging);
}

#[test]
fn modified_file_after_final_verify_before_delete_is_restored() {
    let lab = Lab::new("guard-mod-file-delete");
    let cache = make_tagged_cache(&lab.repo(), "target", 20_000, 4096);
    let staging = lab.data_dir().join("disk/staging");
    let out = paused_at(
        &lab,
        &["clean", "--now", "--json"],
        "after_verify_before_delete",
        || {
            let moved = single_child(&staging);
            fs::write(moved.join("debug/artifact.bin"), vec![b'm'; 4096]).unwrap();
        },
    )
    .0;
    assert_busy_without_failure(&out, &lab);
    assert_eq!(
        fs::read(cache.join("debug/artifact.bin")).unwrap(),
        vec![b'm'; 4096]
    );
    assert_dir_empty_or_absent(&staging);
}

#[test]
fn swapped_staged_dir_after_final_verify_never_deletes_victim() {
    let lab = Lab::new("guard-swap-staged");
    make_tagged_cache(&lab.repo(), "target", 20_000, 4096);
    let staging = lab.data_dir().join("disk/staging");
    let (out, staged_path) = paused_at(
        &lab,
        &["clean", "--now", "--json"],
        "after_verify_before_delete",
        || {
            let moved = single_child(&staging);
            let backup = lab.root.join("real-staged");
            let victim = lab.root.join("victim-dir");
            fs::create_dir_all(&victim).unwrap();
            fs::write(victim.join("precious.txt"), "victim-data").unwrap();
            fs::rename(&moved, &backup).unwrap();
            fs::rename(&victim, &moved).unwrap();
            moved
        },
    );
    assert_failed_closed(&out);
    assert_eq!(
        fs::read_to_string(staged_path.join("precious.txt")).unwrap(),
        "victim-data"
    );
    // 下一轮会把 staging 中的未知项迁到持久 preserved/，绝不删除。
    let next = lab.disk(&["clean", "--now", "--json"]);
    assert_eq!(next.code, 0, "{} {}", next.out, next.err);
    let saved = single_child(&lab.data_dir().join("disk/preserved"));
    assert_eq!(
        fs::read_to_string(saved.join("precious.txt")).unwrap(),
        "victim-data"
    );
}

#[test]
fn new_file_mid_verified_delete_is_preserved_in_preserved_dir() {
    let lab = Lab::new("guard-mid-delete");
    let cache = make_tagged_cache(&lab.repo(), "target", 20_000, 4096);
    fs::write(cache.join("debug/second.bin"), vec![b's'; 1024]).unwrap();
    set_tree_age(&cache, 20_000);
    let staging = lab.data_dir().join("disk/staging");
    let out = paused_at(
        &lab,
        &["clean", "--now", "--json"],
        "mid_verified_delete",
        || {
            let moved = single_child(&staging);
            fs::write(moved.join("debug/late.bin"), b"do-not-lose").unwrap();
        },
    )
    .0;
    assert_busy_without_failure(&out, &lab);
    assert_dir_empty_or_absent(&staging);
    let preserved = single_child(&lab.data_dir().join("disk/preserved"));
    assert_eq!(
        fs::read(preserved.join("debug/late.bin")).unwrap(),
        b"do-not-lose"
    );
    let next = lab.disk(&["clean", "--now", "--json"]);
    assert_eq!(next.code, 0, "{} {}", next.out, next.err);
    assert_eq!(
        fs::read(preserved.join("debug/late.bin")).unwrap(),
        b"do-not-lose"
    );
}

#[test]
fn cross_fs_fails_closed_while_same_fs_cache_cleans_and_state_accounts_both() {
    let lab = Lab::new("guard-xfs-fail-closed");
    let shm = Path::new("/dev/shm");
    if !shm.is_dir() {
        return;
    }
    let repo_fs = platform::fs_space(&lab.repo()).unwrap().fs_id;
    let Ok(shm_sp) = platform::fs_space(shm) else {
        return;
    };
    if repo_fs == shm_sp.fs_id {
        return;
    }
    let shm_wt = shm.join(format!("aigit-disk-guard-xfs-{}", std::process::id()));
    let _ = fs::remove_dir_all(&shm_wt);
    struct Cleanup(PathBuf);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    let _guard = Cleanup(shm_wt.clone());
    lab.git(
        &lab.repo(),
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "xfs-guard",
            shm_wt.to_str().unwrap(),
        ],
    );
    let xfs_cache = make_tagged_cache(&shm_wt, "target", 30_000, 8192);
    let local_wt = lab.connect("local-wt");
    let local_cache = make_tagged_cache(&local_wt, "target", 20_000, 4096);

    let out = lab.disk(&["clean", "--now", "--json"]);
    assert_eq!(out.code, 0, "{} {}", out.out, out.err);
    assert_eq!(
        out.json["cleaned"].as_array().unwrap().len(),
        1,
        "{}",
        out.out
    );
    assert_eq!(
        out.json["failed"].as_array().unwrap().len(),
        1,
        "{}",
        out.out
    );
    assert!(!local_cache.exists());
    assert!(xfs_cache.join("debug/artifact.bin").is_file());

    let state: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(lab.data_dir().join("disk/state.json")).unwrap())
            .unwrap();
    assert_eq!(state["last"]["cleaned"], 1, "{state}");
    assert_eq!(state["caches"]["count"], 1, "{state}");
    assert!(state["caches"]["bytes"].as_u64().unwrap() > 0, "{state}");
    assert_eq!(state["failures"].as_object().unwrap().len(), 1, "{state}");

    let _ = lab.git_try(
        &lab.repo(),
        &["worktree", "remove", "--force", shm_wt.to_str().unwrap()],
    );
}

#[cfg(unix)]
#[test]
fn symlink_inside_cache_is_unlinked_without_touching_external_target() {
    let lab = Lab::new("guard-inner-symlink");
    let wt = lab.connect("worker");
    let outside = lab.root.join("outside-inner-link");
    fs::create_dir_all(&outside).unwrap();
    fs::write(outside.join("precious.txt"), "keep-outside").unwrap();

    let cache = make_tagged_cache(&wt, "target", 20_000, 4096);
    std::os::unix::fs::symlink(&outside, cache.join("link-out")).unwrap();
    set_tree_age(&cache, 20_000);

    let res = lab.disk(&["clean", "--now", "--json"]);
    assert_eq!(res.code, 0, "{} {}", res.out, res.err);
    assert_eq!(res.json["cleaned"].as_array().unwrap().len(), 1);
    assert!(!cache.exists());
    assert_eq!(
        fs::read_to_string(outside.join("precious.txt")).unwrap(),
        "keep-outside"
    );
}

#[cfg(unix)]
#[test]
fn center_owner_replaced_with_symlink_after_verify_is_preserved() {
    let lab = Lab::new("guard-center-post-verify");
    let owner = lab.data_dir().join("plugin");
    make_tagged_cache(&owner, "sub/target", 20_000, 4096);
    let moved = lab.root.join("moved-plugin");
    let out = paused_at(
        &lab,
        &["clean", "--now", "--json"],
        "after_review_verify",
        || {
            fs::rename(&owner, &moved).unwrap();
            std::os::unix::fs::symlink(&moved, &owner).unwrap();
        },
    )
    .0;
    assert_busy_without_failure(&out, &lab);
    assert!(moved.join("sub/target/debug/artifact.bin").is_file());
    assert_dir_empty_or_absent(&lab.data_dir().join("disk/staging"));
}
