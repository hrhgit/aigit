//! 回归测试：覆盖跨平台不跟软链接删除路径的核心安全与竞态边界——
//! 1) 工作目录、父目录或中心 owner 在复核后被替换成新目录或软链接时中止并返回 `busy`；
//! 2) `disk/`、`disk/trash`、`disk/lock`、`disk/state.json` 为软链接时失败关闭且不触碰外部目标；
//! 3) 缓存内部软链接仅解除链接本身，不触碰外部目标；
//! 4) 部分清理后遇并发变化返回 `busy` 并准确落盘，跨文件系统与同文件系统缓存一同清理；
//! 5) 复核后出现活跃 `cwd` 进程时保留缓存。常规手动清理可用，即时清理须能读取进程表。

mod common;

use aigit_plugin_kit::platform::{self, ProcessGroupChild};
use aigit_plugin_kit::{fsutil, testing::wait_for_ok};
use common::{DISK, Lab, Out, make_tagged_cache, set_worktree_age};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};

struct ChildGuard(ProcessGroupChild);

impl Drop for ChildGuard {
    fn drop(&mut self) {
        let _ = self.0.kill_tree();
    }
}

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
    if common::process_table_is_incomplete() {
        return;
    }
    let lab = Lab::new("guard-wt-parent-dir");
    let (wt_box, wt) = add_nested_worktree(&lab, "wt-box", "worker", "box-dir-wt");
    let cache = make_tagged_cache(&wt, "target", 20_000, 4096);
    let out = paused_at(&lab, &["clean", "--json"], "after_review_verify", || {
        let moved = lab.root.join("moved-box");
        fs::rename(&wt_box, &moved).unwrap();
        fs::create_dir(&wt_box).unwrap();
        fs::rename(moved.join("worker"), &wt).unwrap();
    })
    .0;
    assert_busy_without_failure(&out, &lab);
    assert!(cache.join("debug/artifact.bin").is_file());
}

#[cfg(unix)]
#[test]
fn worktree_parent_replaced_with_symlink_after_verify_is_preserved() {
    if common::process_table_is_incomplete() {
        return;
    }
    let lab = Lab::new("guard-wt-parent-link");
    let (wt_box, wt) = add_nested_worktree(&lab, "wt-box", "worker", "box-link-wt");
    make_tagged_cache(&wt, "target", 20_000, 4096);
    let moved = lab.root.join("moved-box");
    let out = paused_at(&lab, &["clean", "--json"], "after_review_verify", || {
        fs::rename(&wt_box, &moved).unwrap();
        std::os::unix::fs::symlink(&moved, &wt_box).unwrap();
    })
    .0;
    assert_busy_without_failure(&out, &lab);
    assert!(moved.join("worker/target/debug/artifact.bin").is_file());
}

#[cfg(unix)]
#[test]
fn worktree_replaced_with_symlink_after_verify_is_preserved() {
    if common::process_table_is_incomplete() {
        return;
    }
    let lab = Lab::new("guard-wt-link");
    let wt = lab.connect("worker");
    make_tagged_cache(&wt, "target", 20_000, 4096);
    let moved = lab.root.join("moved-worker");
    let out = paused_at(&lab, &["clean", "--json"], "after_review_verify", || {
        fs::rename(&wt, &moved).unwrap();
        std::os::unix::fs::symlink(&moved, &wt).unwrap();
    })
    .0;
    assert_busy_without_failure(&out, &lab);
    assert!(moved.join("target/debug/artifact.bin").is_file());
}

#[cfg(unix)]
#[test]
fn center_owner_replaced_with_symlink_after_verify_is_preserved() {
    if common::process_table_is_incomplete() {
        return;
    }
    let lab = Lab::new("guard-center-post-verify");
    let owner = lab.data_dir().join("plugin");
    make_tagged_cache(&owner, "sub/target", 20_000, 4096);
    let moved = lab.root.join("moved-plugin");
    let out = paused_at(&lab, &["clean", "--json"], "after_review_verify", || {
        fs::rename(&owner, &moved).unwrap();
        std::os::unix::fs::symlink(&moved, &owner).unwrap();
    })
    .0;
    assert_busy_without_failure(&out, &lab);
    assert!(moved.join("sub/target/debug/artifact.bin").is_file());
}

#[cfg(unix)]
#[test]
fn symlink_trash_dir_fails_closed_across_consecutive_rounds() {
    if common::process_table_is_incomplete() {
        return;
    }
    let lab = Lab::new("guard-trash-link");
    let wt = lab.connect("worker");
    let cache = make_tagged_cache(&wt, "target", 20_000, 4096);

    let outside = lab.root.join("outside-trash");
    fs::create_dir_all(outside.join("keep-dir")).unwrap();
    fs::write(outside.join("keep.txt"), "precious").unwrap();
    fs::write(outside.join("keep-dir/data.bin"), "keep-me").unwrap();

    let disk_dir = lab.data_dir().join("disk");
    fs::create_dir_all(&disk_dir).unwrap();
    std::os::unix::fs::symlink(&outside, disk_dir.join("trash")).unwrap();

    let dry = lab.disk(&["clean", "-n", "--json"]);
    assert_eq!(dry.code, 0, "{} {}", dry.out, dry.err);
    assert_eq!(dry.json["dry_run"], true);
    assert_eq!(dry.json["cleaned"].as_array().unwrap().len(), 1);

    for round in 1..=2 {
        let real = lab.disk(&["clean", "--json"]);
        assert_failed_closed(&real);
        assert_eq!(
            real.json["error"], "unsafe_path",
            "round {round}: {}",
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
        let clean = lab.disk(&["clean", "--json"]);
        assert_failed_closed(&clean);
        assert_eq!(clean.json["error"], "unsafe_path", "{}", clean.out);
    }
    if platform::supports_process_table() {
        let sweep = lab.sweep();
        assert_ne!(sweep.code, 0, "{} {}", sweep.out, sweep.err);
    }

    assert_eq!(
        fs::read_to_string(outside.join("trash/precious.bin")).unwrap(),
        "untouched"
    );
    assert!(!outside.join("lock").exists());
    assert!(!outside.join("state.json").exists());
    assert!(cache.join("debug/artifact.bin").is_file());
}

#[cfg(unix)]
#[test]
fn symlink_disk_lock_and_state_files_fail_closed_without_touching_external_target() {
    for entry in ["lock", "state.json"] {
        let lab = Lab::new(&format!("disk-link-{entry}"));
        let wt = lab.connect("worker");
        let cache = make_tagged_cache(&wt, "target", 20_000, 4096);
        let outside = lab.root.join("outside-target.txt");
        fs::write(&outside, "do-not-overwrite").unwrap();

        let disk_dir = lab.data_dir().join("disk");
        fs::create_dir_all(&disk_dir).unwrap();
        std::os::unix::fs::symlink(&outside, disk_dir.join(entry)).unwrap();

        let out = lab.disk(&["clean", "--json"]);
        assert_failed_closed(&out);
        assert_eq!(out.json["error"], "unsafe_path", "{entry}: {}", out.out);
        assert_eq!(fs::read_to_string(&outside).unwrap(), "do-not-overwrite");
        assert!(cache.join("debug/artifact.bin").is_file());
    }
}

#[cfg(unix)]
#[test]
fn prune_propagates_unsafe_trash_symlink_error() {
    let lab = Lab::new("prune-unsafe-trash");
    let wt = lab.connect("prune-wt");
    make_tagged_cache(&wt, "target", 20_000, 4096);
    set_worktree_age(&wt, 10);

    let outside = lab.root.join("outside-trash");
    fs::create_dir_all(&outside).unwrap();
    fs::write(outside.join("keep.txt"), "prune-untouched").unwrap();

    let disk_dir = lab.data_dir().join("disk");
    fs::create_dir_all(&disk_dir).unwrap();
    std::os::unix::fs::symlink(&outside, disk_dir.join("trash")).unwrap();

    let dry = lab.disk(&["prune", "-n", "--expire", "1s", "--json"]);
    assert_eq!(dry.code, 0, "{} {}", dry.out, dry.err);

    let real = lab.disk(&["prune", "--expire", "1s", "--json"]);
    assert_failed_closed(&real);
    assert_eq!(real.json["error"], "unsafe_path", "{}", real.out);
    assert_eq!(
        fs::read_to_string(outside.join("keep.txt")).unwrap(),
        "prune-untouched"
    );
    assert!(wt.is_dir());
}

#[cfg(unix)]
#[test]
fn symlink_inside_cache_is_unlinked_without_touching_external_target() {
    if common::process_table_is_incomplete() {
        return;
    }
    let lab = Lab::new("guard-inner-symlink");
    let wt = lab.connect("worker");
    let outside = lab.root.join("outside-inner-link");
    fs::create_dir_all(&outside).unwrap();
    fs::write(outside.join("precious.txt"), "keep-outside").unwrap();

    let cache = make_tagged_cache(&wt, "target", 20_000, 4096);
    std::os::unix::fs::symlink(&outside, cache.join("link-out")).unwrap();
    lab.config_set("aigit-disk.idle", "0");

    let res = lab.disk(&["clean", "--json"]);
    assert_eq!(res.code, 0, "{} {}", res.out, res.err);
    assert_eq!(res.json["cleaned"].as_array().unwrap().len(), 1);
    assert!(!cache.exists());
    assert_eq!(
        fs::read_to_string(outside.join("precious.txt")).unwrap(),
        "keep-outside"
    );
}

#[test]
fn partial_cleanup_before_busy_records_cleaned_item_and_state_json() {
    if common::process_table_is_incomplete() {
        return;
    }
    let lab = Lab::new("partial-busy-state");
    let wt1 = lab.connect("wt-old");
    let wt2 = lab.connect("wt-new");
    let cache1 = make_tagged_cache(&wt1, "target", 30_000, 4096);
    let cache2 = make_tagged_cache(&wt2, "target", 20_000, 8192);

    let out = paused_at(&lab, &["clean", "--json"], "after_one_cleaned", || {
        fs::write(cache2.join("debug/artifact.bin"), b"changed-second").unwrap();
    })
    .0;

    assert_busy_without_failure(&out, &lab);
    let cleaned = out.json["cleaned"].as_array().unwrap();
    assert_eq!(cleaned.len(), 1, "{}", out.out);
    assert!(
        cleaned[0]["path"]
            .as_str()
            .unwrap()
            .ends_with("wt-old/target"),
        "{}",
        out.out
    );
    let freed = out.json["freed"].as_u64().unwrap();
    assert!(freed > 0, "{}", out.out);
    assert!(!cache1.exists());
    assert_eq!(
        fs::read(cache2.join("debug/artifact.bin")).unwrap(),
        b"changed-second"
    );

    let state_raw = fs::read_to_string(lab.data_dir().join("disk/state.json")).unwrap();
    let state: serde_json::Value = serde_json::from_str(&state_raw).unwrap();
    assert_eq!(state["last"]["cleaned"], 1, "{state}");
    assert_eq!(state["last"]["freed"], freed, "{state}");
    assert_eq!(state["caches"]["count"], 1, "{state}");
    assert!(state["caches"]["bytes"].as_u64().unwrap() > 0, "{state}");
    assert!(state.get("round_failure").is_none(), "{state}");
}

#[test]
fn active_process_cwd_in_worktree_root_protects_cache_after_verify() {
    if !platform::complete_process_table().is_ok() {
        return;
    }
    let lab = Lab::new("post-verify-cwd-root");
    let wt = lab.connect("wt-cwd");
    let cache = make_tagged_cache(&wt, "target", 20_000, 4096);
    let wt_norm = fsutil::normalize_path(&wt);

    let (out, _sleeper) = paused_at(
        &lab,
        &["clean", "--now", "--json"],
        "after_review_verify",
        || {
            let (prog, args) = platform::sleep_command(60);
            let mut cmd = Command::new(&prog);
            cmd.args(&args)
                .current_dir(&wt)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            let guard = ChildGuard(ProcessGroupChild::spawn(&mut cmd).unwrap());
            let pid = guard.0.id();
            wait_for_ok("进程表已可见工作目录根 cwd 进程", || {
                let table = platform::list_processes().ok_or("no proc table")?;
                table
                    .procs
                    .iter()
                    .any(|p| p.pid == pid && p.cwd.as_deref() == Some(wt_norm.as_path()))
                    .then_some(())
                    .ok_or("等待 cwd 进程就绪")
            });
            guard
        },
    );

    assert_eq!(out.code, 0, "{} {}", out.out, out.err);
    assert!(
        out.json["cleaned"].as_array().unwrap().is_empty(),
        "{}",
        out.out
    );
    assert_eq!(out.json["kept"][0]["reason"], "cwd", "{}", out.out);
    assert!(cache.join("debug/artifact.bin").is_file());
}

#[test]
fn cross_fs_and_same_fs_caches_both_clean_and_state_accounts_both() {
    if common::process_table_is_incomplete() {
        return;
    }
    let lab = Lab::new("guard-xfs-clean");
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

    let out = lab.disk(&["clean", "--json"]);
    assert_eq!(out.code, 0, "{} {}", out.out, out.err);
    assert_eq!(
        out.json["cleaned"].as_array().unwrap().len(),
        2,
        "{}",
        out.out
    );
    assert!(
        out.json["failed"].as_array().unwrap().is_empty(),
        "{}",
        out.out
    );
    assert!(!local_cache.exists());
    assert!(!xfs_cache.exists());

    let state: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(lab.data_dir().join("disk/state.json")).unwrap())
            .unwrap();
    assert_eq!(state["last"]["cleaned"], 2, "{state}");
    assert_eq!(state["caches"]["count"], 0, "{state}");
    assert_eq!(state["caches"]["bytes"], 0, "{state}");
    assert!(state["failures"].as_object().unwrap().is_empty(), "{state}");

    let _ = lab.git_try(
        &lab.repo(),
        &["worktree", "remove", "--force", shm_wt.to_str().unwrap()],
    );
}

#[test]
fn idle_cleanup_is_portable_and_immediate_cleanup_requires_process_table() {
    let lab = Lab::new("process-table-cleanup");
    let wt = lab.connect("worker");
    let cache = make_tagged_cache(&wt, "target", 20_000, 4096);

    let has_procs = platform::complete_process_table().is_ok();
    for mut args in [
        vec!["clean", "--now", "--json"],
        vec!["prune", "--expire", "now", "--json"],
    ] {
        if has_procs {
            // Preview supported operations so the ordinary clean below sees the same cache.
            args.push("-n");
            let out = lab.disk(&args);
            assert_eq!(out.code, 0, "{args:?}: {} {}", out.out, out.err);
            assert_eq!(out.json["ok"], true, "{args:?}: {}", out.out);
            assert_eq!(out.json["dry_run"], true, "{args:?}: {}", out.out);
        } else {
            let out = lab.disk(&args);
            assert_failed_closed(&out);
        }
    }
    assert!(cache.join("debug/artifact.bin").is_file());

    let clean = lab.disk(&["clean", "--json"]);
    assert_eq!(clean.code, 0, "{} {}", clean.out, clean.err);
    assert_eq!(clean.json["ok"], true, "{}", clean.out);
    if common::process_table_is_incomplete() {
        assert!(clean.json["cleaned"].as_array().unwrap().is_empty());
        assert_eq!(clean.json["kept"][0]["reason"], "no_procs");
        assert!(cache.exists());
    } else {
        assert_eq!(clean.json["cleaned"].as_array().unwrap().len(), 1);
        assert!(!cache.exists());
    }

    for args in [
        &["clean", "-n", "--json"][..],
        &["prune", "-n", "--json"][..],
        &["du", "--json"][..],
        &["status", "--json"][..],
    ] {
        let out = lab.disk(args);
        assert_eq!(out.code, 0, "{args:?}: {} {}", out.out, out.err);
        assert_eq!(out.json["ok"], true, "{args:?}: {}", out.out);
    }
}
