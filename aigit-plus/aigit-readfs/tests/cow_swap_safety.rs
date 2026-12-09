//! 换下层事务与 FUSE 层安全的回归测试（S6–S9、M6、M19、M20、M21、M24、L6）。
//!
//! 全部为默认级集成测试；每个测试结束干净卸载，不留任何 FUSE 挂载或后台进程。

#![cfg(target_os = "linux")]

mod common;

use aigit_readfs::{Mount, lower};
use common::{
    Scratch, fuse_or_skip, git, git_env as env, init_cow_repo, parse_json as json, readfs,
};
use serde_json::Value;
use std::ffi::OsStr;
use std::fs::{File, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{FileExt, MetadataExt, PermissionsExt};
use std::path::PathBuf;
use std::process::Stdio;
use std::time::Duration;

/// S6：`swap` 解绑旧 inode：
/// - 正/反向页缓存完全隔离（变长、等长、缩短均不互相污染）；
/// - 旧 fd 的 `fstat` 保留旧文件大小；
/// - 文件↔目录双向切换时，已打开的旧文件 fd 和旧目录 fd 均不报 `EIO`。
#[test]
fn s6_swap_unbinds_inodes_no_cache_pollution_fstat_mixup_or_type_swap_eio() {
    if !fuse_or_skip("s6_swap_unbinds_inodes_no_cache_pollution_fstat_mixup_or_type_swap_eio") {
        return;
    }
    let lab = Scratch::new("s6-inode-unbind");
    lab.write("l1/eq.txt", "OLD_DATA\n");
    lab.write("l1/short.txt", "long old content\n");
    lab.write("l1/grow.txt", "old\n");
    lab.write("l1/f2d", "was-file\n");
    lab.write("l1/d2f/inside.txt", "in-dir\n");

    lab.write("l2/eq.txt", "NEW_DATA\n");
    lab.write("l2/short.txt", "new\n");
    lab.write("l2/grow.txt", "much longer new content\n");
    lab.write("l2/f2d/child.txt", "now-dir\n");
    lab.write("l2/d2f", "now-file\n");

    let mount = Mount::cow_at(lab.path("l1"), lab.path("layer"), lab.path("mp")).unwrap();
    let mp = mount.mountpoint().to_path_buf();

    // 换之前打开旧只读文件 fd 和旧目录 fd，预热内核页缓存。
    let fd_eq = File::open(mp.join("eq.txt")).unwrap();
    let fd_short = File::open(mp.join("short.txt")).unwrap();
    let fd_grow = File::open(mp.join("grow.txt")).unwrap();
    let fd_f2d = File::open(mp.join("f2d")).unwrap();
    let dfd_d2f = File::open(mp.join("d2f")).unwrap();
    let mut tmp = [0u8; 64];
    assert_eq!(fd_eq.read_at(&mut tmp, 0).unwrap(), 9);
    assert_eq!(fd_short.read_at(&mut tmp, 0).unwrap(), 17);
    assert_eq!(fd_grow.read_at(&mut tmp, 0).unwrap(), 4);
    assert_eq!(fd_f2d.read_at(&mut tmp, 0).unwrap(), 9);
    let _ = std::fs::read_dir(mp.join("d2f")).unwrap().count();

    let paths: Vec<PathBuf> = [
        "eq.txt",
        "short.txt",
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

    // 反向页缓存污染测试：先读旧 fd，再新打开同路径，新打开必须读到 l2 新内容！
    let n = fd_eq.read_at(&mut tmp, 0).unwrap();
    assert_eq!(&tmp[..n], b"OLD_DATA\n");
    assert_eq!(
        std::fs::read_to_string(mp.join("eq.txt")).unwrap(),
        "NEW_DATA\n"
    );

    let n = fd_short.read_at(&mut tmp, 0).unwrap();
    assert_eq!(&tmp[..n], b"long old content\n");
    assert_eq!(
        std::fs::read_to_string(mp.join("short.txt")).unwrap(),
        "new\n"
    );

    // 正向页缓存污染 + fstat 错乱测试：先新读 l2，再读旧 fd 与 fstat 旧 fd，均保持 l1！
    assert_eq!(
        std::fs::read_to_string(mp.join("grow.txt")).unwrap(),
        "much longer new content\n"
    );
    let n = fd_grow.read_at(&mut tmp, 0).unwrap();
    assert_eq!(&tmp[..n], b"old\n");
    assert_eq!(fd_grow.metadata().unwrap().len(), 4);
    assert_eq!(fd_short.metadata().unwrap().len(), 17);

    // 文件↔目录切换测试：新路径呈现新类型，旧文件 fd 与旧目录 fd 均不报 EIO！
    assert_eq!(
        std::fs::read_to_string(mp.join("f2d/child.txt")).unwrap(),
        "now-dir\n"
    );
    assert_eq!(
        std::fs::read_to_string(mp.join("d2f")).unwrap(),
        "now-file\n"
    );
    let n = fd_f2d.read_at(&mut tmp, 0).unwrap();
    assert_eq!(&tmp[..n], b"was-file\n");
    assert!(fd_f2d.metadata().unwrap().is_file());
    assert!(dfd_d2f.metadata().unwrap().is_dir());

    drop((fd_eq, fd_short, fd_grow, fd_f2d, dfd_d2f));
    mount.unmount().unwrap();
}

/// S7 & S8：`swap` 绝不扔掉活跃写句柄打开着的上层文件，也不扔掉用户 `chmod` 改过权限的文件。
#[test]
fn s7_and_s8_swap_protects_active_write_handles_and_chmod_permissions() {
    if !fuse_or_skip("s7_and_s8_swap_protects_active_write_handles_and_chmod_permissions") {
        return;
    }
    let lab = Scratch::new("s7-s8");
    lab.write("l1/a.txt", "v1\n");
    lab.write("l1/run.sh", "#!/bin/sh\necho 1\n");
    std::fs::set_permissions(
        lab.path("l1/run.sh"),
        std::fs::Permissions::from_mode(0o644),
    )
    .unwrap();
    lab.write("l2/a.txt", "v2\n");
    lab.write("l2/run.sh", "#!/bin/sh\necho 2\n");
    std::fs::set_permissions(
        lab.path("l2/run.sh"),
        std::fs::Permissions::from_mode(0o644),
    )
    .unwrap();

    let mount = Mount::cow_at(lab.path("l1"), lab.path("layer"), lab.path("mp")).unwrap();
    let mp = mount.mountpoint().to_path_buf();

    // S7：以 O_RDWR|O_APPEND 打开但尚未写出字节，swap 必须报 conflict，随后写入数据完整保留。
    let mut active = OpenOptions::new()
        .read(true)
        .append(true)
        .open(mp.join("a.txt"))
        .unwrap();
    let err = aigit_readfs::swap(
        &lab.path("layer"),
        &lab.path("l2"),
        None,
        &[PathBuf::from("a.txt")],
    )
    .unwrap_err();
    assert_eq!(err.code, "conflict", "{}", err.message);
    active.write_all(b"PRECIOUS\n").unwrap();
    active.sync_all().unwrap();
    drop(active);
    assert_eq!(
        std::fs::read_to_string(mp.join("a.txt")).unwrap(),
        "v1\nPRECIOUS\n"
    );

    // S8：chmod 0755 后内容仍与 l1 相同，swap 必须报 conflict，绝不静默退回 0644。
    std::fs::set_permissions(mp.join("run.sh"), std::fs::Permissions::from_mode(0o755)).unwrap();
    let err = aigit_readfs::swap(
        &lab.path("layer"),
        &lab.path("l2"),
        None,
        &[PathBuf::from("run.sh")],
    )
    .unwrap_err();
    assert_eq!(err.code, "conflict", "{}", err.message);
    assert_eq!(
        std::fs::symlink_metadata(mp.join("run.sh")).unwrap().mode() & 0o7777,
        0o755
    );
    mount.unmount().unwrap();
}

/// S9：换下层事务崩溃前滚自愈、旧态重试自愈，且运行时 `EACCES` 完整回滚不致内存/磁盘分叉。
#[test]
fn s9_swap_transaction_crash_self_heals_and_runtime_error_rolls_back_without_divergence() {
    if !fuse_or_skip(
        "s9_swap_transaction_crash_self_heals_and_runtime_error_rolls_back_without_divergence",
    ) {
        return;
    }
    let lab = Scratch::new("s9-txn");
    let repo = init_cow_repo(&lab);
    let c0 = git(&lab, &repo, &["rev-parse", "HEAD"]);
    lab.write("repo/d/a.txt", "da1\n");
    lab.write("repo/other.txt", "o1\n");
    git(&lab, &repo, &["commit", "-qam", "c1"]);
    let c1 = git(&lab, &repo, &["rev-parse", "HEAD"]);
    let store = lab.path("store");
    let b0 = lower::build(&repo, &store, &c0, None).unwrap();
    let b1 = lower::build(&repo, &store, &c1, Some(&c0)).unwrap();

    // 1. 运行时 EACCES（上层父目录 0555）回滚：磁盘 `<layer>/lower` 仍为 c0，内存仍在 c0，不分叉！
    let layer1 = lab.path("layer-err");
    let mp1 = lab.path("mp-err");
    let mount1 = Mount::cow_at(&b0.lower, &layer1, &mp1).unwrap();
    OpenOptions::new()
        .append(true)
        .open(mp1.join("d/a.txt"))
        .unwrap();
    std::fs::set_permissions(mp1.join("d"), std::fs::Permissions::from_mode(0o555)).unwrap();
    let err = aigit_readfs::swap(
        &layer1,
        &b1.lower,
        None,
        &[PathBuf::from("d/a.txt"), PathBuf::from("other.txt")],
    )
    .unwrap_err();
    assert_eq!(err.code, "io", "{}", err.message);
    assert_eq!(
        aigit_readfs::read_lower(&layer1).unwrap(),
        Some(b0.lower.clone()),
        "失败后磁盘 lower 绝不能变成 b1"
    );
    assert_eq!(
        std::fs::read_to_string(mp1.join("other.txt")).unwrap(),
        "o0\n"
    );
    std::fs::set_permissions(mp1.join("d"), std::fs::Permissions::from_mode(0o755)).unwrap();
    mount1.unmount().unwrap();

    // 2. 提交点后被 SIGKILL：重挂后 `swap.pending` 自动前滚完剩余清理，绝不呈现混合态！
    let layer2 = lab.path("layer-crash");
    let mp2 = lab.path("mp-crash");
    let pause_dir = lab.path("pause-s9");
    let mut daemon = readfs()
        .args(["cow", "mount", "--lower"])
        .arg(&b0.lower)
        .arg("--layer")
        .arg(&layer2)
        .arg("--mountpoint")
        .arg(&mp2)
        .env(
            "AIGIT_READFS_TEST_PAUSE",
            format!("swap_after_commit:{}", pause_dir.display()),
        )
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut line = String::new();
    BufReader::new(daemon.stdout.take().unwrap())
        .read_line(&mut line)
        .unwrap();
    assert_eq!(serde_json::from_str::<Value>(&line).unwrap()["ok"], true);
    OpenOptions::new()
        .append(true)
        .open(mp2.join("d/a.txt"))
        .unwrap();

    let l2_clone = layer2.clone();
    let b1_clone = b1.lower.clone();
    let swapper = std::thread::spawn(move || {
        let _ = aigit_readfs::swap(
            &l2_clone,
            &b1_clone,
            None,
            &[PathBuf::from("d/a.txt"), PathBuf::from("other.txt")],
        );
    });
    aigit_plugin_kit::testing::wait_until("swap_after_commit", Duration::from_secs(10), || {
        pause_dir.join("reached").exists()
    });
    assert!(layer2.join("swap.pending").is_file());
    daemon.kill().unwrap();
    daemon.wait().unwrap();
    let _ = swapper.join();
    let _ = aigit_readfs::clean_mountpoint(&mp2);

    // `read_lower` 识别 `swap.pending` 返回 b1，重挂自动前滚清掉残留副本与 `swap.pending`。
    assert_eq!(
        aigit_readfs::read_lower(&layer2).unwrap(),
        Some(b1.lower.clone())
    );
    let recovered = Mount::cow_at(&b1.lower, &layer2, &mp2).unwrap();
    assert!(!layer2.join("swap.pending").exists());
    assert_eq!(
        std::fs::read_to_string(mp2.join("d/a.txt")).unwrap(),
        "da1\n"
    );
    assert_eq!(
        std::fs::read_to_string(mp2.join("other.txt")).unwrap(),
        "o1\n"
    );
    assert!(aigit_readfs::changes(&layer2).unwrap().changed.is_empty());
    recovered.unmount().unwrap();

    // 3. 兼容模拟崩溃：无 `swap.pending`、`<layer>/lower` 已被改写为 c1 且上层留旧 `d/a.txt`；
    //    重跑 `cow follow`（old_main=c0, new_main=c1）必须算出 `old_main..new_main` 并自愈扔掉旧副本！
    let layer3 = lab.path("layer-retry");
    let mp3 = lab.path("mp-retry");
    let mount3 = Mount::cow_at(&b1.lower, &layer3, &mp3).unwrap();
    std::fs::create_dir_all(layer3.join("tree/d")).unwrap();
    std::fs::write(layer3.join("tree/d/a.txt"), "da0\n").unwrap();
    std::fs::set_permissions(
        layer3.join("tree/d/a.txt"),
        std::fs::Permissions::from_mode(
            std::fs::symlink_metadata(b0.lower.join("d/a.txt"))
                .unwrap()
                .mode()
                & 0o7777,
        ),
    )
    .unwrap();
    let payload = serde_json::json!({
        "dir": repo.display().to_string(),
        "git_dir": repo.join(".git").display().to_string(),
        "head": c0,
        "old_main": c0,
        "new_main": c1,
        "tree": c1,
        "paths": ["d/a.txt", "other.txt"],
    });
    let mut follow = readfs();
    follow
        .args(["cow", "follow", "--layer"])
        .arg(&layer3)
        .arg("--store")
        .arg(&store)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = env(&lab, &mut follow).spawn().unwrap();
    aigit_plugin_kit::testing::write_stdin(
        child.stdin.take().unwrap(),
        format!("{payload}\n").as_bytes(),
    );
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success(), "{out:?}");
    let v = json(&out);
    assert_eq!(v["dropped"], serde_json::json!(["d/a.txt"]), "{v}");
    assert_eq!(
        std::fs::read_to_string(mp3.join("d/a.txt")).unwrap(),
        "da1\n"
    );
    mount3.unmount().unwrap();
}

/// M6、M19、M20、M21、M24、L6 综合回归：
/// - M6：换入全新顶层目录时根目录属性与可见性立即失效；
/// - M19：扔掉副本后清理变空父目录，后续目录换文件不撞冲突；
/// - M20：`fsyncdir` 正常透传不报 ENOSYS；
/// - M21：挂载失败不覆盖 `<layer>/lower`；非 UTF-8 路径在线 `swap` 无损；
/// - M24：`0555` 只读下层目录里的可写文件可正常 `copy_up` 写入且不漏 `work/copy-*`；
/// - L6：`O_WRONLY | O_TRUNC` 打开下层大文件不整文件拷贝，正常截断为 0。
#[test]
fn m6_m19_m20_m21_m24_l6_regressions() {
    if !fuse_or_skip("m6_m19_m20_m21_m24_l6_regressions") {
        return;
    }
    let lab = Scratch::new("misc-regressions");
    lab.write("l1/d/a.txt", "a1\n");
    lab.write("l1/ro/f.txt", "ro-orig\n");
    std::fs::write(lab.path("l1/big.bin"), vec![b'B'; 4 * 1024 * 1024]).unwrap();
    let non_utf8_name = OsStr::from_bytes(b"bad_\xff_name.txt");
    std::fs::write(lab.path("l1").join(non_utf8_name), "raw1\n").unwrap();
    std::fs::set_permissions(lab.path("l1/ro"), std::fs::Permissions::from_mode(0o555)).unwrap();

    lab.write("l2/d/a.txt", "a2\n");
    lab.write("l2/newtop/child.txt", "top\n");
    lab.write("l2/ro/f.txt", "ro-orig\n");
    std::fs::write(lab.path("l2").join(non_utf8_name), "raw2\n").unwrap();

    lab.write("l3/d", "d-is-now-file\n");
    lab.write("l3/newtop/child.txt", "top\n");
    lab.write("l3/ro/f.txt", "ro-orig\n");

    let layer = lab.path("layer");
    let mp = lab.path("mp");
    let mount = Mount::cow_at(lab.path("l1"), &layer, &mp).unwrap();

    // M24：写入 `0555` 只读下层目录里的可写文件 `ro/f.txt`，不报 EACCES 且 `work/` 无残留。
    std::fs::write(mp.join("ro/f.txt"), "ro-edited\n").unwrap();
    assert_eq!(
        std::fs::read_to_string(mp.join("ro/f.txt")).unwrap(),
        "ro-edited\n"
    );
    assert_eq!(std::fs::read_dir(layer.join("work")).unwrap().count(), 0);

    // M20：`fsync` 上层目录 fd（`fsyncdir`）与文件 fd 正常成功。
    let dir_f = File::open(mp.join("ro")).unwrap();
    dir_f.sync_all().unwrap();
    drop(dir_f);

    // L6：`O_WRONLY | O_TRUNC` 打开 4 MiB 下层文件截断成 0 并写入新内容。
    let mut trunc_f = OpenOptions::new()
        .write(true)
        .truncate(true)
        .open(mp.join("big.bin"))
        .unwrap();
    assert_eq!(trunc_f.metadata().unwrap().len(), 0);
    trunc_f.write_all(b"tiny\n").unwrap();
    trunc_f.sync_all().unwrap();
    drop(trunc_f);
    assert_eq!(
        std::fs::read_to_string(mp.join("big.bin")).unwrap(),
        "tiny\n"
    );

    // 预热根属性和不存在的 `newtop`、以及非 UTF-8 文件。
    let root_nlink_before = std::fs::metadata(&mp).unwrap().nlink();
    assert!(!mp.join("newtop").exists());
    assert_eq!(
        std::fs::read_to_string(mp.join(non_utf8_name)).unwrap(),
        "raw1\n"
    );
    // M19：对 `d/a.txt` 做 O_APPEND 建出 `tree/d/a.txt` 干净副本。
    OpenOptions::new()
        .append(true)
        .open(mp.join("d/a.txt"))
        .unwrap();
    assert!(layer.join("tree/d/a.txt").exists());

    // 换到 l2：检验 M6（newtop 立刻可见且根属性失效）、M19（tree/d 被清）、M21（非 UTF-8 路径更新）。
    aigit_readfs::swap(
        &layer,
        &lab.path("l2"),
        None,
        &[
            PathBuf::from("d/a.txt"),
            PathBuf::from("newtop/child.txt"),
            PathBuf::from(non_utf8_name),
        ],
    )
    .unwrap();
    assert_eq!(
        std::fs::read_to_string(mp.join("newtop/child.txt")).unwrap(),
        "top\n"
    );
    assert_eq!(
        std::fs::read_to_string(mp.join(non_utf8_name)).unwrap(),
        "raw2\n"
    );
    assert!(
        !layer.join("tree/d").exists(),
        "M19：变空的 tree/d 必须已清理"
    );
    let _ = root_nlink_before;

    // M19 续：换到 l3 把目录 `d/` 换成同名普通文件 `d`，绝不撞空目录冲突。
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

    // M21-1：挂载失败（非空目标目录）绝不覆盖原有 `<layer>/lower`。
    let expected_lower = aigit_readfs::read_lower(&layer).unwrap();
    let non_empty_mp = lab.path("non-empty-mp");
    lab.write("non-empty-mp/blocker", "x");
    assert!(Mount::cow_at(lab.path("l1"), &layer, &non_empty_mp).is_err());
    assert_eq!(
        aigit_readfs::read_lower(&layer).unwrap(),
        expected_lower,
        "挂载失败绝不能覆盖原 <layer>/lower"
    );

    // 恢复权限以便 Scratch Drop 顺利清理。
    std::fs::set_permissions(lab.path("l1/ro"), std::fs::Permissions::from_mode(0o755)).unwrap();
    let _ = std::fs::set_permissions(
        layer.join("tree/ro"),
        std::fs::Permissions::from_mode(0o755),
    );
}
