//! 确定性隔离屏障回归测试：
//! 覆盖“已读到预期身份后、原子隔离（RENAME_NOREPLACE）之前”替换：
//! 1) 叶子项（普通文件、同大小同 mtime 新文件、软链接、空目录）；
//! 2) 子目录项（普通文件、软链接、空目录）；
//! 3) staging 根项（含 `before_root_quarantine` 与 `before_cache_rename` 同目录替换）；
//! 4) 进程在隔离中途被杀后下轮迁入持久 `preserved/`；
//! 5) `quarantine/` 软链接与不可写隔离失败的 fail-closed 及 `state.json` 记账。

#![cfg(target_os = "linux")]

mod common;

use aigit_plugin_kit::{fsutil, platform, testing::wait_for_ok};
use common::{DISK, Lab, Out, make_tagged_cache};
use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

#[derive(Clone, Copy)]
enum ReplacementKind {
    RegularFile,
    Symlink,
    EmptyDir,
}

impl ReplacementKind {
    const ALL: [(&'static str, Self); 3] = [
        ("file", Self::RegularFile),
        ("symlink", Self::Symlink),
        ("empty-dir", Self::EmptyDir),
    ];
}

fn paused_at<T>(lab: &Lab, args: &[&str], point: &str, change: impl FnOnce() -> T) -> (Out, T) {
    static GATE_SEQ: AtomicU64 = AtomicU64::new(0);
    let gate = lab.root.join(format!(
        "qgate-{}-{}",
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
        wait_for_ok("清理已到达隔离屏障", || {
            gate.join("reached")
                .exists()
                .then_some(())
                .ok_or("等待屏障")
        });
        assert!(fsutil::probe_lock_busy(&lab.data_dir().join("disk/lock")).unwrap());
        let res = change();
        fs::write(gate.join("go"), b"1").unwrap();
        (child.join().unwrap(), res)
    })
}

fn assert_busy_not_cleaned(out: &Out, lab: &Lab) {
    assert_eq!(out.code, 0, "{} {}", out.out, out.err);
    assert_eq!(out.json["busy"], true, "{}", out.out);
    assert!(
        out.json
            .get("cleaned")
            .and_then(|v| v.as_array())
            .is_none_or(Vec::is_empty),
        "mismatched item must not be counted as cleaned: {}",
        out.out
    );
    if let Ok(state) = fs::read_to_string(lab.data_dir().join("disk/state.json")) {
        let json: serde_json::Value = serde_json::from_str(&state).unwrap();
        assert!(json.get("round_failure").is_none(), "{json}");
    }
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

fn find_preserved_with_prefix(preserved_dir: &Path, prefix: &str) -> PathBuf {
    let matches: Vec<PathBuf> = fs::read_dir(preserved_dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with(prefix))
        })
        .collect();
    assert_eq!(
        matches.len(),
        1,
        "expected 1 preserved entry with prefix {prefix} in {}: {matches:?}",
        preserved_dir.display()
    );
    matches.into_iter().next().unwrap()
}

fn assert_dir_empty_or_absent(dir: &Path) {
    assert!(
        !dir.exists() || fs::read_dir(dir).unwrap().count() == 0,
        "expected empty dir: {}",
        dir.display()
    );
}

fn install_replacement(
    target: &Path,
    kind: ReplacementKind,
    outside_target: &Path,
    payload: &[u8],
    preserve_mtime: Option<std::time::SystemTime>,
) -> Option<platform::FileIdentity> {
    match kind {
        ReplacementKind::RegularFile => {
            fs::write(target, payload).unwrap();
            if let Some(mt) = preserve_mtime {
                fs::File::open(target).unwrap().set_modified(mt).unwrap();
            }
            platform::file_identity(target)
        }
        ReplacementKind::Symlink => {
            symlink(outside_target, target).unwrap();
            None
        }
        ReplacementKind::EmptyDir => {
            fs::create_dir(target).unwrap();
            platform::file_identity(target)
        }
    }
}

fn assert_replacement_preserved(
    saved: &Path,
    kind: ReplacementKind,
    expected_id: Option<platform::FileIdentity>,
    outside_secret: &Path,
    expected_payload: &[u8],
    expected_outside: &str,
) {
    match kind {
        ReplacementKind::RegularFile => {
            assert_eq!(fs::read(saved).unwrap(), expected_payload);
            assert_eq!(platform::file_identity(saved), expected_id);
        }
        ReplacementKind::Symlink => {
            assert!(saved.symlink_metadata().unwrap().file_type().is_symlink());
            assert_eq!(
                fs::read_to_string(outside_secret).unwrap(),
                expected_outside
            );
        }
        ReplacementKind::EmptyDir => {
            assert!(saved.is_dir());
            assert_eq!(platform::file_identity(saved), expected_id);
            assert_eq!(fs::read_dir(saved).unwrap().count(), 0);
        }
    }
}

fn assert_survives_next_rounds(lab: &Lab, saved: &Path) {
    assert_eq!(lab.disk(&["clean", "--now", "--json"]).code, 0);
    assert_eq!(lab.sweep().code, 0);
    assert_eq!(lab.disk(&["prune", "--expire", "now", "--json"]).code, 0);
    assert!(
        saved.symlink_metadata().is_ok(),
        "preserved entry disappeared"
    );
}

#[test]
fn leaf_replaced_right_before_quarantine_is_preserved_for_file_symlink_and_empty_dir() {
    for (tag, kind) in ReplacementKind::ALL {
        let lab = Lab::new(&format!("qbar-leaf-{tag}"));
        make_tagged_cache(&lab.repo(), "target", 20_000, 4096);
        let staging = lab.data_dir().join("disk/staging");
        let quarantine = lab.data_dir().join("disk/quarantine");
        let preserved = lab.data_dir().join("disk/preserved");
        let outside = lab.root.join("outside-leaf.txt");
        fs::write(&outside, "leaf-outside-secret").unwrap();
        let payload = vec![b'r'; 4096];

        let (out, repl_id) = paused_at(
            &lab,
            &["clean", "--now", "--json"],
            "before_leaf_quarantine",
            || {
                let staged = single_child(&staging);
                let leaf = staged.join("debug/artifact.bin");
                // 保持与原文件相同的长度和 mtime，确保必须靠隔离后的 dev/ino 核验抓出替换。
                let orig_mtime = fs::metadata(&leaf).unwrap().modified().unwrap();
                fs::remove_file(&leaf).unwrap();
                install_replacement(&leaf, kind, &outside, &payload, Some(orig_mtime))
            },
        );

        assert_busy_not_cleaned(&out, &lab);
        assert_dir_empty_or_absent(&staging);
        assert_dir_empty_or_absent(&quarantine);
        let saved = find_preserved_with_prefix(&preserved, "replaced-leaf-");
        assert_replacement_preserved(
            &saved,
            kind,
            repl_id,
            &outside,
            &payload,
            "leaf-outside-secret",
        );
        assert_survives_next_rounds(&lab, &saved);
    }
}

#[test]
fn subdir_replaced_right_before_quarantine_is_preserved_for_file_symlink_and_empty_dir() {
    for (tag, kind) in ReplacementKind::ALL {
        let lab = Lab::new(&format!("qbar-subdir-{tag}"));
        make_tagged_cache(&lab.repo(), "target", 20_000, 4096);
        let staging = lab.data_dir().join("disk/staging");
        let quarantine = lab.data_dir().join("disk/quarantine");
        let preserved = lab.data_dir().join("disk/preserved");
        let outside_dir = lab.root.join("outside-subdir-victim");
        fs::create_dir_all(&outside_dir).unwrap();
        let outside_secret = outside_dir.join("keep.txt");
        fs::write(&outside_secret, "subdir-outside-secret").unwrap();
        let payload = b"replaced-subdir-as-file";

        let (out, repl_id) = paused_at(
            &lab,
            &["clean", "--now", "--json"],
            "before_subdir_quarantine",
            || {
                let staged = single_child(&staging);
                let subdir = staged.join("debug");
                // 用 remove_dir 而非 rename，刻意施压内核 inode 号复用，验证 pinned_dir 能阻止复用。
                fs::remove_dir(&subdir).unwrap();
                install_replacement(&subdir, kind, &outside_dir, payload, None)
            },
        );

        assert_busy_not_cleaned(&out, &lab);
        assert_dir_empty_or_absent(&staging);
        assert_dir_empty_or_absent(&quarantine);
        let saved = find_preserved_with_prefix(&preserved, "replaced-dir-");
        assert_replacement_preserved(
            &saved,
            kind,
            repl_id,
            &outside_secret,
            payload,
            "subdir-outside-secret",
        );
        assert_survives_next_rounds(&lab, &saved);
    }
}

#[test]
fn staging_root_replaced_right_before_quarantine_is_preserved_for_file_symlink_and_empty_dir() {
    for (tag, kind) in ReplacementKind::ALL {
        let lab = Lab::new(&format!("qbar-root-{tag}"));
        make_tagged_cache(&lab.repo(), "target", 20_000, 4096);
        let staging = lab.data_dir().join("disk/staging");
        let quarantine = lab.data_dir().join("disk/quarantine");
        let preserved = lab.data_dir().join("disk/preserved");
        let outside_dir = lab.root.join("outside-root-victim");
        fs::create_dir_all(&outside_dir).unwrap();
        let outside_secret = outside_dir.join("keep.txt");
        fs::write(&outside_secret, "root-outside-secret").unwrap();
        let payload = b"replaced-staging-root-as-file";

        let (out, repl_id) = paused_at(
            &lab,
            &["clean", "--now", "--json"],
            "before_root_quarantine",
            || {
                let staged = single_child(&staging);
                // 用 remove_dir 施压内核 inode 号复用，验证 pinned_dir 阻止根目录 inode 复用。
                fs::remove_dir(&staged).unwrap();
                install_replacement(&staged, kind, &outside_dir, payload, None)
            },
        );

        assert_busy_not_cleaned(&out, &lab);
        assert_dir_empty_or_absent(&staging);
        assert_dir_empty_or_absent(&quarantine);
        let saved = find_preserved_with_prefix(&preserved, "replaced-root-");
        assert_replacement_preserved(
            &saved,
            kind,
            repl_id,
            &outside_secret,
            payload,
            "root-outside-secret",
        );
        assert_survives_next_rounds(&lab, &saved);
    }
}

#[test]
fn cache_root_replaced_in_same_parent_before_staging_rename_is_preserved() {
    for (tag, kind) in ReplacementKind::ALL {
        let lab = Lab::new(&format!("qbar-cache-{tag}"));
        let wt = lab.connect("worker");
        let cache = make_tagged_cache(&wt, "target", 20_000, 4096);
        let staging = lab.data_dir().join("disk/staging");
        let preserved = lab.data_dir().join("disk/preserved");
        let outside_dir = lab.root.join("outside-cache-victim");
        fs::create_dir_all(&outside_dir).unwrap();
        let outside_secret = outside_dir.join("keep.txt");
        fs::write(&outside_secret, "cache-outside-secret").unwrap();
        let payload = b"replaced-cache-in-same-parent";

        let (out, repl_id) = paused_at(
            &lab,
            &["clean", "--now", "--json"],
            "before_cache_rename",
            || {
                let backup = lab.root.join("moved-orig-cache");
                fs::rename(&cache, &backup).unwrap();
                install_replacement(&cache, kind, &outside_dir, payload, None)
            },
        );

        assert_busy_not_cleaned(&out, &lab);
        assert_dir_empty_or_absent(&staging);
        let saved = find_preserved_with_prefix(&preserved, "replaced-cache-");
        assert_replacement_preserved(
            &saved,
            kind,
            repl_id,
            &outside_secret,
            payload,
            "cache-outside-secret",
        );
        assert_survives_next_rounds(&lab, &saved);
    }
}

#[test]
fn interrupted_item_in_quarantine_is_preserved_durably_across_subsequent_rounds() {
    let lab = Lab::new("qbar-crash-recover");
    lab.config_set("aigit-disk.minFree", "0%");
    let wt = lab.connect("worker");
    make_tagged_cache(&wt, "target", 20_000, 4096);
    let staging = lab.data_dir().join("disk/staging");
    let quarantine = lab.data_dir().join("disk/quarantine");
    let preserved = lab.data_dir().join("disk/preserved");

    let killed = lab.exec(
        DISK,
        &lab.repo(),
        &["clean", "--now"],
        &[
            ("AIGIT_EXE", lab.aigit.to_str().unwrap()),
            ("AIGIT_DISK_FAILPOINT", "after_item_quarantine"),
        ],
        None,
    );
    assert_eq!(killed.code, 99, "{} {}", killed.out, killed.err);
    assert_eq!(fs::read_dir(&quarantine).unwrap().count(), 1);
    assert!(!lab.data_dir().join("disk/state.json").exists());

    // 下一轮 sweep 必须将中断留在 quarantine/ 和 staging/ 中的条目全数迁入 preserved/，不得删除。
    assert_eq!(lab.sweep().code, 0);
    assert_dir_empty_or_absent(&staging);
    assert_dir_empty_or_absent(&quarantine);
    let saved_q = find_preserved_with_prefix(&preserved, "quarantined-");
    let quarantined_leaf = single_child(&saved_q);
    assert_eq!(fs::metadata(&quarantined_leaf).unwrap().len(), 4096);
    assert_survives_next_rounds(&lab, &quarantined_leaf);
}

#[test]
fn quarantine_symlink_and_unwritable_quarantine_fail_closed_and_record_state() {
    // 1. disk/quarantine 为软链接时，clean 与 prune 均失败关闭且外部目录无损。
    let lab = Lab::new("qbar-link-fail");
    let wt = lab.connect("worker");
    let cache = make_tagged_cache(&wt, "target", 20_000, 4096);
    let outside = lab.root.join("outside-q");
    fs::create_dir_all(&outside).unwrap();
    fs::write(outside.join("keep.txt"), "keep-q").unwrap();
    let disk_dir = lab.data_dir().join("disk");
    fs::create_dir_all(&disk_dir).unwrap();
    symlink(&outside, disk_dir.join("quarantine")).unwrap();

    for args in [
        &["clean", "--now", "--json"][..],
        &["prune", "--expire", "now", "--json"][..],
    ] {
        let out = lab.disk(args);
        assert_ne!(out.code, 0, "{args:?}: {} {}", out.out, out.err);
        assert_eq!(out.json["ok"], false, "{args:?}: {}", out.out);
        assert_eq!(out.json["error"], "unsafe_path", "{args:?}: {}", out.out);
    }
    assert_eq!(
        fs::read_to_string(outside.join("keep.txt")).unwrap(),
        "keep-q"
    );
    assert!(cache.join("debug/artifact.bin").is_file());

    // 2. disk/quarantine 只读（0500）导致隔离创建失败时，源缓存回滚保留并准确写入 state.json。
    let lab2 = Lab::new("qbar-ro-fail");
    let wt2 = lab2.connect("worker");
    let cache2 = make_tagged_cache(&wt2, "target", 20_000, 4096);
    let qdir = lab2.data_dir().join("disk/quarantine");
    fs::create_dir_all(&qdir).unwrap();
    fs::set_permissions(&qdir, fs::Permissions::from_mode(0o500)).unwrap();
    struct RestorePerm(PathBuf);
    impl Drop for RestorePerm {
        fn drop(&mut self) {
            let _ = fs::set_permissions(&self.0, fs::Permissions::from_mode(0o700));
        }
    }
    let _guard = RestorePerm(qdir.clone());
    if fs::create_dir(qdir.join("probe")).is_ok() {
        let _ = fs::remove_dir(qdir.join("probe"));
        return; // root 可绕过 0500 权限限制
    }

    let res = lab2.disk(&["clean", "--now", "--json"]);
    assert_eq!(res.code, 0, "{} {}", res.out, res.err);
    assert!(
        res.json["cleaned"].as_array().unwrap().is_empty(),
        "{}",
        res.out
    );
    assert_eq!(
        res.json["failed"].as_array().unwrap().len(),
        1,
        "{}",
        res.out
    );
    assert!(cache2.join("debug/artifact.bin").is_file());
    let state: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(lab2.data_dir().join("disk/state.json")).unwrap())
            .unwrap();
    assert_eq!(state["last"]["cleaned"], 0, "{state}");
    assert_eq!(state["caches"]["count"], 1, "{state}");
    assert_eq!(state["failures"].as_object().unwrap().len(), 1, "{state}");

    // 3. 回滚遇阻且 preserved/ 只读导致保全失败时，不覆盖原处新文件、不删除 staging 项并准确写入 state.json。
    let lab3 = Lab::new("qbar-rollback-preserve-fail");
    let wt3 = lab3.connect("worker");
    let cache3 = make_tagged_cache(&wt3, "target", 20_000, 4096);
    let staging3 = lab3.data_dir().join("disk/staging");
    let pdir = lab3.data_dir().join("disk/preserved");
    fs::create_dir_all(&pdir).unwrap();
    fs::set_permissions(&pdir, fs::Permissions::from_mode(0o500)).unwrap();
    let _guard3 = RestorePerm(pdir.clone());

    let out3 = paused_at(
        &lab3,
        &["clean", "--now", "--json"],
        "after_cache_rename_before_verify",
        || {
            let staged = single_child(&staging3);
            fs::write(staged.join("debug/artifact.bin"), b"staged-must-stay").unwrap();
            fs::write(&cache3, b"keep-user-file").unwrap();
        },
    )
    .0;
    assert_eq!(out3.code, 0, "{} {}", out3.out, out3.err);
    assert!(
        out3.json["cleaned"].as_array().unwrap().is_empty(),
        "{}",
        out3.out
    );
    assert_eq!(
        out3.json["failed"].as_array().unwrap().len(),
        1,
        "{}",
        out3.out
    );
    assert_eq!(fs::read(&cache3).unwrap(), b"keep-user-file");
    let left_staged = single_child(&staging3);
    assert_eq!(
        fs::read(left_staged.join("debug/artifact.bin")).unwrap(),
        b"staged-must-stay"
    );
    let state3: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(lab3.data_dir().join("disk/state.json")).unwrap())
            .unwrap();
    assert_eq!(state3["last"]["cleaned"], 0, "{state3}");
    assert_eq!(state3["caches"]["count"], 1, "{state3}");
    assert_eq!(state3["failures"].as_object().unwrap().len(), 1, "{state3}");

    // 恢复 preserved/ 权限后再跑一轮：staging 项完整迁入 preserved/，绝不删除。
    fs::set_permissions(&pdir, fs::Permissions::from_mode(0o700)).unwrap();
    assert_eq!(lab3.sweep().code, 0);
    assert_dir_empty_or_absent(&staging3);
    let recovered = find_preserved_with_prefix(&pdir, "interrupted-");
    assert_eq!(
        fs::read(recovered.join("debug/artifact.bin")).unwrap(),
        b"staged-must-stay"
    );
}
