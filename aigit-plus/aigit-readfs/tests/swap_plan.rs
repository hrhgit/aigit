//! 统一换下层规划、FUSE 锁边界、崩溃自愈、忽略文件对称拦截与每 inode 元数据测试
//! （C1 #5①②、C6 #2、C8、C12、S2/S5–S9/S11/S12/S20/M6/M19–M21/M24/L6）。没有 FUSE 时跳过。

#![cfg(target_os = "linux")]

mod common;

use aigit_readfs::{Mount, lower};
use common::{
    MountCleanup, PauseGuard, Scratch, WAIT_LIMIT, aigit, cow_connect, cow_unmount, fuse_or_skip,
    git, git_env as env, init_cow_repo, mounted, parse_json as json, readfs, repo_with_commits,
    run_timeout, spawn_cow_mount_opts, wait_for_ok, wait_head,
};
use std::ffi::OsStr;
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{FileExt, MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::mpsc;

/// 通过 `FUSE_SETATTR(fh=None)` 同步触发不改内容和权限的 `copy_up`，
/// 避免 `OpenOptions::append().open()` 立刻关闭后内核异步 `FUSE_RELEASE` 尚未到达导致 `active_writes` 竞态误拒换。
fn copy_up_unchanged(path: &Path) {
    let perms = std::fs::metadata(path).unwrap().permissions();
    std::fs::set_permissions(path, perms).unwrap();
}

fn wait_swap_reached<T: std::fmt::Debug>(
    pause: &PauseGuard,
    layer: &Path,
    guard: &mut common::DaemonGuard,
    swap_rx: &mpsc::Receiver<T>,
) {
    let reached = pause.reached_path();
    wait_for_ok("swap_after_commit", || {
        if reached.exists() {
            return Ok(());
        }
        if let Ok(res) = swap_rx.try_recv() {
            panic!("swap 提前结束而未到达 swap_after_commit：{res:?}");
        }
        let daemon = guard
            .child
            .as_mut()
            .and_then(|c| c.try_wait().ok().flatten());
        Err(format!(
            "reached={} pending={} lower={:?} daemon={daemon:?}",
            reached.exists(),
            layer.join("swap.pending").exists(),
            aigit_readfs::read_lower(layer).ok().flatten()
        ))
    });
}

fn wait_spread_or_error(lab: &Scratch, dir: &Path, main_gen: &str) {
    wait_for_ok("s11 spread", || {
        let st = aigit(lab, dir, &["status"]);
        let head = git(lab, dir, &["rev-parse", "HEAD"]);
        if st["catch_up_error"].is_string() || head == main_gen {
            Ok(())
        } else {
            Err(format!("head={head} want={main_gen} status={st}"))
        }
    });
}

/// S2 & S7 & S8：显式 `--old` 缺失拒换不复活已删文件；保护活跃写句柄与 `chmod` 权限修改。
#[test]
fn swap_rejects_missing_old_and_protects_active_writes_and_chmod() {
    if !fuse_or_skip("swap_rejects_missing_old_and_protects_active_writes_and_chmod") {
        return;
    }
    let lab = Scratch::new("swap-s2-s7-s8");
    let (repo, commits) = repo_with_commits(&lab, 3);
    let store = lab.path("store");
    let b0 = lower::build(&repo, &store, &commits[0], None).unwrap();
    let b2 = lower::build(&repo, &store, &commits[2], Some(&commits[0])).unwrap();

    let layer = lab.path("layer");
    let mount = Mount::cow_at(&b0.lower, &layer, lab.path("mp")).unwrap();
    let mp = mount.mountpoint().to_path_buf();

    // S2：删除 foo.txt 后传不存在的 `--old`，拒换且绝不复活。
    std::fs::remove_file(mp.join("foo.txt")).unwrap();
    let err = aigit_readfs::swap(
        &layer,
        &b2.lower,
        Some(&store.join(&commits[1])),
        &[PathBuf::from("foo.txt")],
    )
    .unwrap_err();
    assert_eq!(err.code, "io");
    assert!(!mp.join("foo.txt").exists());

    // S7：O_RDWR|O_APPEND 活跃写句柄未写出字节时拒换，随后写入保留。
    let mut active = OpenOptions::new()
        .read(true)
        .append(true)
        .open(mp.join("f0.txt"))
        .unwrap();
    let err = aigit_readfs::swap(&layer, &b2.lower, None, &[PathBuf::from("f0.txt")]).unwrap_err();
    assert_eq!(err.code, "conflict");
    active.write_all(b"PRECIOUS\n").unwrap();
    drop(active);
    assert!(
        std::fs::read_to_string(mp.join("f0.txt"))
            .unwrap()
            .contains("PRECIOUS")
    );

    // S8：仅 chmod 改权限而内容相同也报 conflict。
    std::fs::set_permissions(mp.join("f0.txt"), std::fs::Permissions::from_mode(0o755)).unwrap();
    let err = aigit_readfs::swap(&layer, &b2.lower, None, &[PathBuf::from("f0.txt")]).unwrap_err();
    assert_eq!(err.code, "conflict");
    assert_eq!(
        std::fs::symlink_metadata(mp.join("f0.txt")).unwrap().mode() & 0o7777,
        0o755
    );
    mount.unmount().unwrap();
}

/// S6 & C1 #5①②：swap 解绑旧 inode 隔离页缓存与文件↔目录互换；按 inode 记目录元数据与脏父目录落盘。
#[test]
fn swap_unbinds_inodes_and_tracks_dir_meta_and_dirty_sync_per_inode() {
    if !fuse_or_skip("swap_unbinds_inodes_and_tracks_dir_meta_and_dirty_sync_per_inode") {
        return;
    }
    let lab = Scratch::new("swap-s6-c1");
    lab.write("l1/eq.txt", "OLD_DATA\n");
    lab.write("l1/grow.txt", "old\n");
    lab.write("l1/f2d", "was-file\n");
    lab.write("l1/d2f/inside.txt", "in-dir\n");
    lab.write("l2/eq.txt", "NEW_DATA\n");
    lab.write("l2/grow.txt", "much longer new content\n");
    lab.write("l2/f2d/child.txt", "now-dir\n");
    lab.write("l2/d2f", "now-file\n");

    let mount = Mount::cow_at(lab.path("l1"), lab.path("layer"), lab.path("mp")).unwrap();
    let mp = mount.mountpoint().to_path_buf();
    let fd_eq = File::open(mp.join("eq.txt")).unwrap();
    let fd_grow = File::open(mp.join("grow.txt")).unwrap();
    let fd_f2d = File::open(mp.join("f2d")).unwrap();
    let dfd_d2f = File::open(mp.join("d2f")).unwrap();
    let mut tmp = [0u8; 64];
    assert_eq!(fd_eq.read_at(&mut tmp, 0).unwrap(), 9);
    assert_eq!(fd_grow.read_at(&mut tmp, 0).unwrap(), 4);
    assert_eq!(fd_f2d.read_at(&mut tmp, 0).unwrap(), 9);
    let _ = std::fs::read_dir(mp.join("d2f")).unwrap().count();

    // C1 #5①：对无关目录 `keepdir` 打开两个句柄期间做 `chmod`，按 inode 记的目录元数据保持一致。
    std::fs::create_dir_all(mp.join("keepdir")).unwrap();
    let dfd_k1 = File::open(mp.join("keepdir")).unwrap();
    std::fs::set_permissions(mp.join("keepdir"), std::fs::Permissions::from_mode(0o700)).unwrap();
    let dfd_k2 = File::open(mp.join("keepdir")).unwrap();
    assert_eq!(dfd_k1.metadata().unwrap().mode() & 0o777, 0o700);
    assert_eq!(dfd_k2.metadata().unwrap().mode() & 0o777, 0o700);
    drop((dfd_k1, dfd_k2));
    let paths: Vec<PathBuf> = [
        "eq.txt",
        "grow.txt",
        "f2d",
        "f2d/child.txt",
        "d2f",
        "d2f/inside.txt",
    ]
    .into_iter()
    .map(PathBuf::from)
    .collect();
    aigit_readfs::swap(&lab.path("layer"), &lab.path("l2"), None, &paths).unwrap();

    let n = fd_eq.read_at(&mut tmp, 0).unwrap();
    assert_eq!(&tmp[..n], b"OLD_DATA\n");
    assert_eq!(
        std::fs::read_to_string(mp.join("eq.txt")).unwrap(),
        "NEW_DATA\n"
    );
    assert_eq!(
        std::fs::read_to_string(mp.join("grow.txt")).unwrap(),
        "much longer new content\n"
    );
    assert_eq!(fd_grow.metadata().unwrap().len(), 4);
    assert_eq!(
        std::fs::read_to_string(mp.join("f2d/child.txt")).unwrap(),
        "now-dir\n"
    );
    assert_eq!(
        std::fs::read_to_string(mp.join("d2f")).unwrap(),
        "now-file\n"
    );
    assert!(fd_f2d.metadata().unwrap().is_file());
    assert!(dfd_d2f.metadata().unwrap().is_dir());

    // C1 #5②：fd1 新建文件关闭后，fd2 重开并 `sync_all` 照常落盘不出错。
    {
        let mut f1 = File::create(mp.join("fresh.txt")).unwrap();
        f1.write_all(b"hi\n").unwrap();
    }
    let f2 = OpenOptions::new()
        .read(true)
        .write(true)
        .open(mp.join("fresh.txt"))
        .unwrap();
    f2.sync_all().unwrap();
    drop((fd_eq, fd_grow, fd_f2d, dfd_d2f, f2));
    mount.unmount().unwrap();
}

/// S9 & C12：运行时 `EACCES` 完整回滚；`swap_after_commit` 暂停点挪到 `cow.op` 写锁外不阻塞并发 FUSE 读；
/// 崩溃前滚自愈与旧态重试自愈。
#[test]
fn swap_transaction_rollback_nonblocking_pause_and_crash_self_heal() {
    if !fuse_or_skip("swap_transaction_rollback_nonblocking_pause_and_crash_self_heal") {
        return;
    }
    let lab = Scratch::new("swap-s9-c12");
    let repo = init_cow_repo(&lab);
    let c0 = git(&lab, &repo, &["rev-parse", "HEAD"]);
    lab.write("repo/d/a.txt", "da1\n");
    lab.write("repo/other.txt", "o1\n");
    git(&lab, &repo, &["commit", "-qam", "c1"]);
    let c1 = git(&lab, &repo, &["rev-parse", "HEAD"]);
    let store = lab.path("store");
    let b0 = lower::build(&repo, &store, &c0, None).unwrap();
    let b1 = lower::build(&repo, &store, &c1, Some(&c0)).unwrap();

    // 1. EACCES 完整回滚不分叉。
    let (layer1, mp1) = (lab.path("layer-err"), lab.path("mp-err"));
    let mount1 = Mount::cow_at(&b0.lower, &layer1, &mp1).unwrap();
    copy_up_unchanged(&mp1.join("d/a.txt"));
    assert!(layer1.join("tree/d/a.txt").is_file());
    std::fs::set_permissions(mp1.join("d"), std::fs::Permissions::from_mode(0o555)).unwrap();
    let err = aigit_readfs::swap(
        &layer1,
        &b1.lower,
        None,
        &[PathBuf::from("d/a.txt"), PathBuf::from("other.txt")],
    )
    .unwrap_err();
    assert_eq!(err.code, "io");
    assert_eq!(
        aigit_readfs::read_lower(&layer1).unwrap(),
        Some(b0.lower.clone())
    );
    assert_eq!(
        std::fs::read_to_string(mp1.join("other.txt")).unwrap(),
        "o0\n"
    );
    std::fs::set_permissions(mp1.join("d"), std::fs::Permissions::from_mode(0o755)).unwrap();
    mount1.unmount().unwrap();

    // 2. C12 + S9：暂停在 `swap_after_commit` 时写锁已放开，并发读不阻塞；SIGKILL 后重挂前滚自愈。
    let (layer2, mp2) = (lab.path("layer-crash"), lab.path("mp-crash"));
    let pause = PauseGuard::new(lab.path("pause-s9"));
    let (mut guard, _) = spawn_cow_mount_opts(
        Some(&b0.lower),
        &layer2,
        Some(&mp2),
        &[(
            "AIGIT_READFS_TEST_PAUSE",
            pause.env_val("swap_after_commit"),
        )],
    );
    let mp2_canon = guard.mp.clone();
    copy_up_unchanged(&mp2_canon.join("d/a.txt"));
    assert!(layer2.join("tree/d/a.txt").is_file());
    let (l2_c, b1_c) = (layer2.clone(), b1.lower.clone());
    let (swap_tx, swap_rx) = mpsc::channel();
    let swapper = std::thread::spawn(move || {
        let res = aigit_readfs::swap(
            &l2_c,
            &b1_c,
            None,
            &[PathBuf::from("d/a.txt"), PathBuf::from("other.txt")],
        );
        let _ = swap_tx.send(res);
    });
    wait_swap_reached(&pause, &layer2, &mut guard, &swap_rx);
    // C12：暂停点在 `cow.op` 写锁外，此时经挂载点读无关文件绝不阻塞！
    assert_eq!(
        std::fs::read_to_string(mp2_canon.join("x")).unwrap(),
        "x0\n"
    );
    assert!(layer2.join("swap.pending").is_file());
    let mut daemon = guard.child.take().unwrap();
    daemon.kill().unwrap();
    daemon.wait().unwrap();
    let _ = swap_rx
        .recv_timeout(WAIT_LIMIT)
        .expect("daemon 强杀后 swap 线程超时未退出");
    let _ = swapper.join();
    let _ = aigit_readfs::clean_mountpoint(&mp2_canon);

    assert_eq!(
        aigit_readfs::read_lower(&layer2).unwrap(),
        Some(b1.lower.clone())
    );
    let recovered = Mount::cow_at(&b1.lower, &layer2, &mp2_canon).unwrap();
    assert!(!layer2.join("swap.pending").exists());
    assert_eq!(
        std::fs::read_to_string(mp2_canon.join("d/a.txt")).unwrap(),
        "da1\n"
    );
    assert!(aigit_readfs::changes(&layer2).unwrap().changed.is_empty());
    recovered.unmount().unwrap();
}

/// M6 / M19 / M20 / M21 / M24 / L6：根失效、空父目录清理、目录换文件、`fsyncdir`、非 UTF-8 路径、
/// `0555` 目录 `copy_up`、`O_TRUNC` 截断与挂载失败不覆写 `<layer>/lower`。
#[test]
fn swap_misc_fuse_semantics_and_non_utf8_regressions() {
    if !fuse_or_skip("swap_misc_fuse_semantics_and_non_utf8_regressions") {
        return;
    }
    let lab = Scratch::new("swap-misc");
    lab.write("l1/d/a.txt", "a1\n");
    lab.write("l1/ro/f.txt", "ro-orig\n");
    std::fs::write(lab.path("l1/big.bin"), vec![b'B'; 4 * 1024 * 1024]).unwrap();
    let non_utf8 = OsStr::from_bytes(b"bad_\xff_name.txt");
    std::fs::write(lab.path("l1").join(non_utf8), "raw1\n").unwrap();
    std::fs::set_permissions(lab.path("l1/ro"), std::fs::Permissions::from_mode(0o555)).unwrap();

    lab.write("l2/d/a.txt", "a2\n");
    lab.write("l2/newtop/child.txt", "top\n");
    lab.write("l2/ro/f.txt", "ro-orig\n");
    std::fs::write(lab.path("l2").join(non_utf8), "raw2\n").unwrap();
    lab.write("l3/d", "d-is-now-file\n");
    lab.write("l3/newtop/child.txt", "top\n");
    lab.write("l3/ro/f.txt", "ro-orig\n");

    let (layer, mp) = (lab.path("layer"), lab.path("mp"));
    let mount = Mount::cow_at(lab.path("l1"), &layer, &mp).unwrap();

    // M24 & M20 & L6
    std::fs::write(mp.join("ro/f.txt"), "ro-edited\n").unwrap();
    assert_eq!(std::fs::read_dir(layer.join("work")).unwrap().count(), 0);
    File::open(mp.join("ro")).unwrap().sync_all().unwrap();
    let mut tf = OpenOptions::new()
        .write(true)
        .truncate(true)
        .open(mp.join("big.bin"))
        .unwrap();
    assert_eq!(tf.metadata().unwrap().len(), 0);
    tf.write_all(b"tiny\n").unwrap();
    drop(tf);

    // M6 & M19 & M21
    assert!(!mp.join("newtop").exists());
    copy_up_unchanged(&mp.join("d/a.txt"));
    assert!(layer.join("tree/d/a.txt").is_file());
    aigit_readfs::swap(
        &layer,
        &lab.path("l2"),
        None,
        &[
            PathBuf::from("d/a.txt"),
            PathBuf::from("newtop/child.txt"),
            PathBuf::from(non_utf8),
        ],
    )
    .unwrap();
    assert_eq!(
        std::fs::read_to_string(mp.join("newtop/child.txt")).unwrap(),
        "top\n"
    );
    assert_eq!(
        std::fs::read_to_string(mp.join(non_utf8)).unwrap(),
        "raw2\n"
    );
    assert!(!layer.join("tree/d").exists());

    aigit_readfs::swap(
        &layer,
        &lab.path("l3"),
        None,
        &[PathBuf::from("d/a.txt"), PathBuf::from("d")],
    )
    .unwrap();
    assert_eq!(
        std::fs::read_to_string(mp.join("d")).unwrap(),
        "d-is-now-file\n"
    );
    mount.unmount().unwrap();

    // 挂载失败不覆写 `<layer>/lower`。
    let expected = aigit_readfs::read_lower(&layer).unwrap();
    lab.write("nonempty/x", "1");
    assert!(Mount::cow_at(lab.path("l1"), &layer, lab.path("nonempty")).is_err());
    assert_eq!(aigit_readfs::read_lower(&layer).unwrap(), expected);

    let _ = std::fs::set_permissions(lab.path("l1/ro"), std::fs::Permissions::from_mode(0o755));
    let _ = std::fs::set_permissions(
        layer.join("tree/ro"),
        std::fs::Permissions::from_mode(0o755),
    );
}

/// S5 & S12：`aigit sync` 更新跟踪文件后跟无关主干；目录白名单、僵尸白名单、sync 后继续编辑全部顺畅跟主干。
#[test]
fn sync_updates_and_dir_or_zombie_whiteouts_all_follow_cleanly() {
    if !fuse_or_skip("sync_updates_and_dir_or_zombie_whiteouts_all_follow_cleanly") {
        return;
    }
    let lab = Scratch::new("swap-s5-s12");
    let mut cleanup = MountCleanup::new(lab.root.clone());
    let repo = init_cow_repo(&lab);
    let w1 = lab.path("w1");
    aigit(&lab, &repo, &["connect", w1.to_str().unwrap()]);
    let w2 = cow_connect(&lab, &repo, &lab.path("w2"), &mut cleanup);

    // S5：sync 吸进更新后再跟无关提交，上层恢复干净。
    aigit(&lab, &w2.path, &["hold", "s5", "--for", "60"]);
    lab.write("w1/run.sh", "#!/bin/sh\necho v1\n");
    aigit(&lab, &w1, &["land"]);
    aigit(&lab, &w2.path, &["sync"]);
    aigit(&lab, &w2.path, &["hold", "--release", "s5"]);
    lab.write("w1/other.txt", "o1\n");
    aigit(&lab, &w1, &["land"]);
    let m1 = git(&lab, &repo, &["rev-parse", "refs/aigit/main"]);
    wait_head(&lab, &w2.path, &m1, "s5 follow");
    assert_eq!(
        aigit_readfs::changes(&w2.layer).unwrap().changed,
        vec![".git"]
    );

    // S12a：删目录落地后再跟主干；S12b：双方删 x 后主干建目录 x/b.txt。
    std::fs::remove_file(w2.path.join("d/a.txt")).unwrap();
    std::fs::remove_dir(w2.path.join("d")).unwrap();
    aigit(&lab, &w2.path, &["land"]);
    common::settle_repo(&lab, &repo);
    std::fs::remove_file(w2.path.join("x")).unwrap();
    std::fs::remove_file(w1.join("x")).unwrap();
    aigit(&lab, &w1, &["land"]);
    let m2 = git(&lab, &repo, &["rev-parse", "refs/aigit/main"]);
    wait_head(&lab, &w2.path, &m2, "s12 delete x");
    assert!(aigit_readfs::changes(&w2.layer).unwrap().deleted.is_empty());

    lab.write("w1/x/b.txt", "xb\n");
    aigit(&lab, &w1, &["land"]);
    let m3 = git(&lab, &repo, &["rev-parse", "refs/aigit/main"]);
    wait_head(&lab, &w2.path, &m3, "s12 dir x/b.txt");
    assert_eq!(
        std::fs::read_to_string(w2.path.join("x/b.txt")).unwrap(),
        "xb\n"
    );
}

/// S11 / M21-3 / S20 / C6 #2 / C8 #4：
/// `cow follow`、`cow swap` 与 `cow connect` 追赶共用同一换下层规划与 `check-ignore` 拦截（且错误传播对称）。
#[test]
fn ignored_files_blocked_symmetrically_across_follow_swap_and_connect_catchup() {
    if !fuse_or_skip("ignored_files_blocked_symmetrically_across_follow_swap_and_connect_catchup") {
        return;
    }
    let lab = Scratch::new("swap-ignore-sym");
    let mut cleanup = MountCleanup::new(lab.root.clone());
    let repo = init_cow_repo(&lab);
    lab.write("repo/.gitignore", "*.gen\n");
    git(&lab, &repo, &["add", ".gitignore"]);
    git(&lab, &repo, &["commit", "-q", "-m", "ignore"]);
    aigit(&lab, &repo, &["sync"]);

    let w1 = lab.path("w1");
    aigit(&lab, &repo, &["connect", w1.to_str().unwrap()]);
    let w2 = cow_connect(&lab, &repo, &lab.path("w2"), &mut cleanup);
    let lower_before = aigit_readfs::read_lower(&w2.layer).unwrap().unwrap();

    // 1. S11：`git add -f a.gen` 落地，w2 的 `cow follow` 换前拦截不脱节，且 `cow swap` 同样拦截（C6 #2 / C8 #4）！
    lab.write("w1/a.gen", "gen\n");
    git(&lab, &w1, &["add", "-f", "a.gen"]);
    aigit(&lab, &w1, &["land"]);
    let main_gen = git(&lab, &repo, &["rev-parse", "refs/aigit/main"]);
    wait_spread_or_error(&lab, &w2.path, &main_gen);
    assert_eq!(
        aigit_readfs::read_lower(&w2.layer).unwrap().unwrap(),
        lower_before
    );

    // 直接跑 `cow swap` 切到含 `a.gen` 的新下层：同样走统一规划被 `check-ignore` 报 conflict 拦截！
    let gen_lower = lower::build(&repo, &w2.store, &main_gen, None)
        .unwrap()
        .lower;
    let mut swap_cmd = readfs();
    swap_cmd
        .current_dir(&repo)
        .args(["cow", "swap", "--layer"])
        .arg(&w2.layer)
        .arg("--lower")
        .arg(&gen_lower)
        .args(["--path", "a.gen"]);
    let swap_out = run_timeout("cow swap a.gen", env(&lab, &mut swap_cmd));
    assert_eq!(
        json(&swap_out)["error"],
        "conflict",
        "C6 #2：cow swap 必须同样拦截 git add -f：{swap_out:?}"
    );

    // `aigit sync` 照常并入。
    aigit(&lab, &w2.path, &["sync"]);
    assert_eq!(
        std::fs::read_to_string(w2.path.join("a.gen")).unwrap(),
        "gen\n"
    );

    // 2. S20 + M11：`cow connect` 直接经 `aigit connect <目录>` 登记、不快进也不开改动；
    // 关闭自动跟主干后即使登记前主干前进，仍干净建好并保持选定基线，随后 `aigit sync` 照常追平。
    git(&lab, &repo, &["config", "aigit.follow", "false"]);
    let real_aigit = aigit_plugin_kit::testing::aigit_bin(env!("CARGO_BIN_EXE_aigit-readfs"));
    let wrapper = lab.path("s20-wrap.sh");
    std::fs::write(
        &wrapper,
        format!(
            "#!/bin/sh\nfor a in \"$@\"; do\n  if [ \"$a\" = \"connect\" ]; then\n    printf 'from-w1\\n' > '{w1}/other.txt'\n    '{real}' -C '{w1}' land --json >/dev/null || exit 1\n    exec '{real}' \"$@\"\n  fi\ndone\nexec '{real}' \"$@\"\n",
            w1 = w1.display(),
            real = real_aigit.display(),
        ),
    )
    .unwrap();
    std::fs::set_permissions(&wrapper, std::fs::Permissions::from_mode(0o755)).unwrap();
    let w3 = lab.path("w3");
    let mut conn = readfs();
    conn.current_dir(&repo).args(["cow", "connect"]).arg(&w3);
    env(&lab, &mut conn);
    conn.env("AIGIT_EXE", &wrapper);
    let out3 = run_timeout("s20 cow connect", &mut conn);
    let j3 = json(&out3);
    assert!(out3.status.success(), "M11：{out3:?}");
    assert_eq!(
        j3["base"],
        main_gen.as_str(),
        "不快进、保留建目录基线：{j3}"
    );
    assert!(mounted(&w3));
    let w3_layer = PathBuf::from(j3["layer"].as_str().unwrap());
    cleanup.layers.push(w3_layer.clone());
    assert_eq!(aigit(&lab, &w3, &["status"])["behind"], true);
    aigit(&lab, &w3, &["sync"]);
    assert_eq!(
        std::fs::read_to_string(w3.join("other.txt")).unwrap(),
        "from-w1\n"
    );
    cow_unmount(&lab, &w3_layer);
}

/// C8 #1：并发 `setattr`（`chmod`）和 `lookup`/`stat` 与高频在线 `swap` 并发不出现 `ENOENT` 或旧下层属性错乱。
#[test]
fn concurrent_setattr_and_lookup_safe_across_online_swap() {
    if !fuse_or_skip("concurrent_setattr_and_lookup_safe_across_online_swap") {
        return;
    }
    let lab = Scratch::new("swap-c8-lock");
    lab.write("l1/target.txt", "same-body\n");
    lab.write("l1/other.txt", "v1\n");
    lab.write("l2/target.txt", "same-body\n");
    lab.write("l2/other.txt", "v2\n");
    let (l1, l2, layer, mp) = (
        lab.path("l1"),
        lab.path("l2"),
        lab.path("layer"),
        lab.path("mp"),
    );
    let mount = Mount::cow_at(&l1, &layer, &mp).unwrap();

    struct SetOnDrop(std::sync::Arc<std::sync::atomic::AtomicBool>);
    impl Drop for SetOnDrop {
        fn drop(&mut self) {
            self.0.store(true, std::sync::atomic::Ordering::Release);
        }
    }

    let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let (stop_t, mp_t) = (std::sync::Arc::clone(&stop), mp.clone());
    let worker = std::thread::spawn(move || {
        // 即使工作线程中途 panic，也通过 Drop 守卫置位 stop，避免主线程死循环并把 panic 露出来。
        let _done = SetOnDrop(stop_t);
        for i in 0..80 {
            let mode = if i % 2 == 0 { 0o644 } else { 0o600 };
            std::fs::set_permissions(
                mp_t.join("target.txt"),
                std::fs::Permissions::from_mode(mode),
            )
            .expect("do_setattr must not race ENOENT with swap");
            let meta = std::fs::metadata(mp_t.join("other.txt"))
                .expect("lookup must not fail during swap");
            assert_eq!(meta.len(), 3);
        }
    });

    let mut toggle = false;
    while !stop.load(std::sync::atomic::Ordering::Acquire) && !worker.is_finished() {
        let next = if toggle { &l1 } else { &l2 };
        toggle = !toggle;
        let _ = aigit_readfs::swap(&layer, next, None, &[PathBuf::from("other.txt")]);
    }
    let worker_res = worker.join();
    mount.unmount().unwrap();
    if let Err(payload) = worker_res {
        std::panic::resume_unwind(payload);
    }
}
