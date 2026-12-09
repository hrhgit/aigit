//! 补充的写时复制高危并发重度测试（M23、M4、`AIGIT_TEST_LONG=1` 才跑）：
//! - 双 `cow prune --expire 0` 并发 + 并发 `lower::build`；
//! - 持打开文件/目录 fd 跨多次 `swap` + 并发 `cow prune --expire 0`；
//! - 文件与目录反复互换期间旧句柄持续读写/fstat 无 `EIO`；
//! - `swap` + `prune --expire 0` 期间多线程并发 `open`/`readlink`/`create(O_EXCL)` 读写（M4）；
//! - 反复 `aigit sync` 更新跟踪文件与目录后再自动 `follow`（S5/S12）。

#![cfg(target_os = "linux")]

mod common;

use aigit_readfs::{Mount, lower};
use common::{
    MountCleanup, Scratch, aigit, cow_connect, expensive, fuse_or_skip, git, mounts_under,
};
use std::fs::{File, OpenOptions};
use std::io::ErrorKind;
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

fn build_many_commits(lab: &Scratch, n: usize, files: usize) -> (PathBuf, Vec<String>) {
    let repo = lab.path("repo");
    std::fs::create_dir_all(&repo).unwrap();
    git(lab, &repo, &["init", "-q", "-b", "main"]);
    for f in 0..files {
        lab.write(&format!("repo/d{}/f{f}.txt", f % 4), &format!("init-{f}\n"));
    }
    std::os::unix::fs::symlink("f0.txt", repo.join("d0/link0")).unwrap();
    git(lab, &repo, &["add", "-A"]);
    git(lab, &repo, &["commit", "-q", "-m", "c0"]);
    let mut commits = vec![git(lab, &repo, &["rev-parse", "HEAD"])];
    for i in 1..n {
        let idx = i % files;
        lab.write(
            &format!("repo/d{}/f{idx}.txt", idx % 4),
            &format!("r{i}-{idx}\n"),
        );
        lab.write("repo/shared.txt", &format!("round-{i}\n"));
        git(lab, &repo, &["add", "-A"]);
        git(lab, &repo, &["commit", "-q", "-m", &format!("c{i}")]);
        commits.push(git(lab, &repo, &["rev-parse", "HEAD"]));
    }
    aigit(lab, &repo, &["init"]);
    (repo, commits)
}

/// 两个 `cow prune --expire 0` 并发 + 并发建下层 + 活挂载持续读：
/// 零报错、零残缺下层、零残留 `.tmp`/`.trash`。
#[test]
fn stress_two_prunes_and_concurrent_lower_builds() {
    if !expensive() || !fuse_or_skip("stress_two_prunes_and_concurrent_lower_builds") {
        return;
    }
    let lab = Scratch::new("stress-2prune-build");
    let (repo, commits) = build_many_commits(&lab, 14, 60);
    let store = lab.path("store");
    let first = lower::build_held(&repo, &store, &commits[0], None).unwrap();
    let mount = Mount::cow_at(&first.built.lower, lab.path("layer"), lab.path("mp")).unwrap();
    drop(first);
    let mp = mount.mountpoint().to_path_buf();

    let stop = Arc::new(AtomicBool::new(false));
    let mut pruners = Vec::new();
    for _ in 0..2 {
        let (stop, store, repo) = (Arc::clone(&stop), store.clone(), repo.clone());
        pruners.push(std::thread::spawn(move || {
            while !stop.load(Ordering::Relaxed) {
                let rep = lower::prune(&lower::PruneOptions {
                    store: store.clone(),
                    repo: Some(repo.clone()),
                    expire: Duration::ZERO,
                    extra_layers: vec![],
                    dry_run: false,
                })
                .expect("concurrent prune must succeed");
                let _ = rep;
            }
        }));
    }

    let mut prev = commits[0].as_str();
    for c in &commits[1..] {
        let b = lower::build_held(&repo, &store, c, Some(prev)).unwrap();
        // 核对活挂载与刚建出的下层均完好。
        assert_eq!(
            std::fs::read_to_string(mp.join("d0/f0.txt")).unwrap(),
            "init-0\n"
        );
        assert!(b.built.lower.join("d0/f0.txt").is_file());
        prev = c.as_str();
    }

    stop.store(true, Ordering::Relaxed);
    for p in pruners {
        p.join().unwrap();
    }
    mount.unmount().unwrap();
    let final_rep = lower::prune(&lower::PruneOptions {
        store: store.clone(),
        repo: Some(repo.clone()),
        expire: Duration::ZERO,
        extra_layers: vec![],
        dry_run: false,
    })
    .unwrap();
    let _ = final_rep;
    let leftovers: Vec<_> = std::fs::read_dir(&store)
        .unwrap()
        .flatten()
        .filter(|e| {
            let n = e.file_name().to_string_lossy().into_owned();
            n.starts_with(".tmp-") || n.starts_with(".trash-")
        })
        .collect();
    assert!(leftovers.is_empty(), "{leftovers:?}");
    assert!(mounts_under(&lab.root).is_empty());
}

/// 持打开的旧 fd 跨多次 `swap` + 并发 `cow prune --expire 0`，以及文件↔目录反复互换。
#[test]
fn stress_held_fds_across_swaps_prune_and_file_dir_toggles() {
    if !expensive() || !fuse_or_skip("stress_held_fds_across_swaps_prune_and_file_dir_toggles") {
        return;
    }
    let lab = Scratch::new("stress-fd-toggle");
    let repo = lab.path("repo");
    std::fs::create_dir_all(&repo).unwrap();
    git(&lab, &repo, &["init", "-q", "-b", "main"]);
    let mut commits = Vec::new();
    for i in 0..10 {
        let morph = repo.join("morph");
        if morph.is_dir() {
            std::fs::remove_dir_all(&morph).unwrap();
        } else {
            let _ = std::fs::remove_file(&morph);
        }
        if i % 2 == 0 {
            std::fs::write(&morph, format!("file-gen-{i}\n")).unwrap();
        } else {
            std::fs::create_dir_all(&morph).unwrap();
            std::fs::write(morph.join("inner.txt"), format!("dir-gen-{i}\n")).unwrap();
        }
        lab.write("repo/val.txt", &format!("val-{i}\n"));
        git(&lab, &repo, &["add", "-A"]);
        git(&lab, &repo, &["commit", "-q", "-m", &format!("t{i}")]);
        commits.push(git(&lab, &repo, &["rev-parse", "HEAD"]));
    }
    aigit(&lab, &repo, &["init"]);

    let store = lab.path("store");
    let b0 = lower::build(&repo, &store, &commits[0], None).unwrap();
    let layer = lab.path("layer");
    let mp = lab.path("mp");
    let mount = Mount::cow_at(&b0.lower, &layer, &mp).unwrap();

    let stop = Arc::new(AtomicBool::new(false));
    let pruner = {
        let (stop, store, repo) = (Arc::clone(&stop), store.clone(), repo.clone());
        std::thread::spawn(move || {
            while !stop.load(Ordering::Relaxed) {
                let _ = lower::prune(&lower::PruneOptions {
                    store: store.clone(),
                    repo: Some(repo.clone()),
                    expire: Duration::ZERO,
                    extra_layers: vec![],
                    dry_run: false,
                });
            }
        })
    };

    let mut held_files: Vec<(File, String)> = Vec::new();
    let mut held_dirs: Vec<File> = Vec::new();
    held_files.push((File::open(mp.join("val.txt")).unwrap(), "val-0\n".into()));
    held_files.push((File::open(mp.join("morph")).unwrap(), "file-gen-0\n".into()));

    for i in 1..commits.len() {
        let bi = lower::build_held(&repo, &store, &commits[i], Some(&commits[i - 1])).unwrap();
        let paths = [
            PathBuf::from("val.txt"),
            PathBuf::from("morph"),
            PathBuf::from("morph/inner.txt"),
        ];
        aigit_readfs::swap(&layer, &bi.built.lower, None, &paths).unwrap();
        drop(bi);
        assert_eq!(
            std::fs::read_to_string(mp.join("val.txt")).unwrap(),
            format!("val-{i}\n")
        );
        if i % 2 == 0 {
            assert_eq!(
                std::fs::read_to_string(mp.join("morph")).unwrap(),
                format!("file-gen-{i}\n")
            );
            held_files.push((
                File::open(mp.join("morph")).unwrap(),
                format!("file-gen-{i}\n"),
            ));
        } else {
            assert_eq!(
                std::fs::read_to_string(mp.join("morph/inner.txt")).unwrap(),
                format!("dir-gen-{i}\n")
            );
            held_dirs.push(File::open(mp.join("morph")).unwrap());
        }
        // 所有历史上打开的旧文件/目录 fd 均可读且元数据正确，绝不报 EIO！
        for (f, expect) in &held_files {
            let mut buf = vec![0u8; 64];
            let n = f.read_at(&mut buf, 0).unwrap();
            assert_eq!(std::str::from_utf8(&buf[..n]).unwrap(), expect);
            assert_eq!(f.metadata().unwrap().len(), expect.len() as u64);
        }
        for d in &held_dirs {
            assert!(d.metadata().unwrap().is_dir());
        }
    }

    stop.store(true, Ordering::Relaxed);
    pruner.join().unwrap();
    drop((held_files, held_dirs));
    mount.unmount().unwrap();
    assert!(mounts_under(&lab.root).is_empty());
}

/// M4 & M23：`swap` + 并发 `cow prune --expire 0` 期间多线程高频 `open`/`readlink`/`create(O_EXCL)`，
/// 核对未改动文件绝不偶发 `ENOENT`，`O_EXCL` 绝不被绕过。
#[test]
fn stress_concurrent_open_readlink_create_during_swaps_and_prune() {
    if !expensive()
        || !fuse_or_skip("stress_concurrent_open_readlink_create_during_swaps_and_prune")
    {
        return;
    }
    let lab = Scratch::new("stress-m4-rw");
    let (repo, commits) = build_many_commits(&lab, 12, 40);
    let store = lab.path("store");
    let b0 = lower::build(&repo, &store, &commits[0], None).unwrap();
    let layer = lab.path("layer");
    let mp = lab.path("mp");
    let mount = Mount::cow_at(&b0.lower, &layer, &mp).unwrap();

    let stop = Arc::new(AtomicBool::new(false));
    let reader = {
        let (stop, mp) = (Arc::clone(&stop), mp.clone());
        std::thread::spawn(move || {
            while !stop.load(Ordering::Relaxed) {
                // `d0/f0.txt` 和 `d0/link0` 在所有提交中都存在，绝不该因 swap+prune 偶发 ENOENT。
                let text = std::fs::read_to_string(mp.join("d0/f0.txt"))
                    .expect("d0/f0.txt must never ENOENT during swap+prune");
                assert!(!text.is_empty());
                let target = std::fs::read_link(mp.join("d0/link0"))
                    .expect("d0/link0 readlink must never ENOENT during swap+prune");
                assert_eq!(target, Path::new("f0.txt"));
                // `O_EXCL` 对已存在的 `d0/f0.txt` 必须始终报 AlreadyExists。
                let err = OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(mp.join("d0/f0.txt"))
                    .unwrap_err();
                assert_eq!(err.kind(), ErrorKind::AlreadyExists);
            }
        })
    };

    let pruner = {
        let (stop, store, repo) = (Arc::clone(&stop), store.clone(), repo.clone());
        std::thread::spawn(move || {
            while !stop.load(Ordering::Relaxed) {
                let _ = lower::prune(&lower::PruneOptions {
                    store: store.clone(),
                    repo: Some(repo.clone()),
                    expire: Duration::ZERO,
                    extra_layers: vec![],
                    dry_run: false,
                });
            }
        })
    };

    for i in 1..commits.len() {
        let bi = lower::build_held(&repo, &store, &commits[i], Some(&commits[i - 1])).unwrap();
        let idx = i % 40;
        let paths = [
            PathBuf::from(format!("d{}/f{idx}.txt", idx % 4)),
            PathBuf::from("shared.txt"),
        ];
        aigit_readfs::swap(&layer, &bi.built.lower, None, &paths).unwrap();
        drop(bi);
    }

    stop.store(true, Ordering::Relaxed);
    reader.join().unwrap();
    pruner.join().unwrap();
    mount.unmount().unwrap();
    assert!(mounts_under(&lab.root).is_empty());
}

/// M23 & S5/S12：反复 `aigit hold` + `aigit sync` 吸进更新后再放开自动 `follow`。
#[test]
fn stress_repeated_sync_updates_followed_by_auto_follow() {
    if !expensive() || !fuse_or_skip("stress_repeated_sync_updates_followed_by_auto_follow") {
        return;
    }
    let lab = Scratch::new("stress-sync-follow");
    let mut cleanup = MountCleanup {
        layers: Vec::new(),
        root: lab.root.clone(),
    };
    let (repo, _) = build_many_commits(&lab, 1, 20);
    let w1 = lab.path("w1");
    aigit(&lab, &repo, &["connect", w1.to_str().unwrap()]);
    let w2 = cow_connect(&lab, &repo, &lab.path("w2"), &mut cleanup);
    let w2_path = w2.path;
    let w2_layer = w2.layer;

    for round in 1..=6 {
        aigit(&lab, &w2_path, &["hold", "--key", "s", "--for", "60"]);
        let synced_file = format!("d{}/f{round}.txt", round % 4);
        lab.write(&format!("w1/{synced_file}"), &format!("synced-{round}\n"));
        aigit(&lab, &w1, &["land"]);
        aigit(&lab, &w2_path, &["sync"]);
        aigit(&lab, &w2_path, &["hold", "--key", "s", "--release"]);

        lab.write("w1/shared.txt", &format!("follow-{round}\n"));
        aigit(&lab, &w1, &["land"]);
        let main = git(&lab, &repo, &["rev-parse", "refs/aigit/main"]);
        aigit_plugin_kit::testing::wait_until("follow after sync", Duration::from_secs(30), || {
            git(&lab, &w2_path, &["rev-parse", "HEAD"]) == main
        });
        assert_eq!(
            std::fs::read_to_string(w2_path.join(&synced_file)).unwrap(),
            format!("synced-{round}\n")
        );
        assert_eq!(
            std::fs::read_to_string(w2_path.join("shared.txt")).unwrap(),
            format!("follow-{round}\n")
        );
        let ch = aigit_readfs::changes(&w2_layer).unwrap();
        assert_eq!(ch.changed, vec![".git"], "round {round}: {ch:?}");
        assert!(ch.deleted.is_empty(), "round {round}: {ch:?}");
    }

    drop(cleanup);
    assert!(mounts_under(&lab.root).is_empty());
}
