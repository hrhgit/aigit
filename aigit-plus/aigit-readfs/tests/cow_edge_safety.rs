//! 边界故障与防御回归测试：跨 `$TMPDIR`/无锁清理、信号中断回滚、`SIGSTOP` 冻结防卡死、
//! 移动层报错、悬空软链/已挂目录/握手超时、`EOPNOTSUPP` 套接字回退与死 `.ctl` 清理、异层顶替拦截
//! （覆盖 M1、M10、M13、M14、M15、M17、M18）。没有 FUSE 时跳过。

#![cfg(target_os = "linux")]

mod common;

use common::{
    MountCleanup, Scratch, cow_connect, cow_unmount, fuse_or_skip, git_env as env, init_cow_repo,
    mounted, mounts_under, parse_json as json, readfs, spawn_cow_mount,
};
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant};

static GLOBAL_CLEAN_LOCK: Mutex<()> = Mutex::new(());

/// M1：统一清理不靠目录名猜——不同 `$TMPDIR` 下以及 `.lock` 文件被删掉后的断连槽位挂载，
/// 均能被全局 `aigit-readfs clean` 识别并卸掉。
#[test]
fn m1_clean_removes_dead_mounts_across_tmpdir_and_without_lock_file() {
    if !fuse_or_skip("m1_clean_removes_dead_mounts_across_tmpdir_and_without_lock_file") {
        return;
    }
    let _g = GLOBAL_CLEAN_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let lab = Scratch::new("m1-cross-tmp");
    lab.write("src/a.txt", "a\n");
    let src = lab.path("src");
    let tmp_a = lab.path("tmp-a");
    let tmp_b = lab.path("tmp-b");
    std::fs::create_dir_all(&tmp_a).unwrap();
    std::fs::create_dir_all(&tmp_b).unwrap();

    let note = lab.path("mp.txt");
    let script = format!(
        "echo \"$AIGIT_READFS_MOUNT\" > '{}'; exec sleep 30",
        note.display()
    );
    let mut child = readfs()
        .env("TMPDIR", &tmp_a)
        .args(["run", "--dir"])
        .arg(&src)
        .args(["--", "sh", "-c", &script])
        .spawn()
        .unwrap();
    aigit_plugin_kit::testing::wait_until("mp written", Duration::from_secs(10), || {
        std::fs::read_to_string(&note).is_ok_and(|s| s.ends_with('\n'))
    });
    let mp = PathBuf::from(std::fs::read_to_string(&note).unwrap().trim());
    assert!(mounted(&mp));

    // 删除该槽位旁的 `.lock` 文件后强杀进程：旧实现会因不同 `$TMPDIR` 和缺少 `.lock` 漏清。
    let lock_file = mp.with_extension("lock");
    let _ = std::fs::remove_file(&lock_file);
    child.kill().unwrap();
    child.wait().unwrap();
    aigit_plugin_kit::testing::wait_until("dead mount", Duration::from_secs(5), || {
        std::fs::read_dir(&mp).is_err()
    });

    // 从完全不同的 `TMPDIR=tmp_b` 调全局 `aigit-readfs clean`，必须能清掉 `tmp_a` 下无 `.lock` 的死挂载。
    let out = readfs()
        .env("TMPDIR", &tmp_b)
        .arg("clean")
        .output()
        .unwrap();
    let said = json(&out);
    assert!(out.status.success(), "{said}");
    assert!(
        !mounted(&mp),
        "M1：跨 TMPDIR 且无 .lock 的死挂载必须被 clean 卸掉：{said}"
    );
    let cleaned = said["cleaned"].as_array().unwrap();
    assert!(
        cleaned
            .iter()
            .any(|v| v.as_str() == Some(mp.to_str().unwrap())),
        "M1：cleaned 应包含 {mp:?}：{said}"
    );
}

/// M10：`cow connect` 中途收到 `SIGTERM` 时自动回滚挂载、工作树与分支，重跑原命令可恢复成功。
#[test]
fn m10_sigterm_during_cow_connect_rolls_back_and_retry_succeeds() {
    if !fuse_or_skip("m10_sigterm_during_cow_connect_rolls_back_and_retry_succeeds") {
        return;
    }
    let lab = Scratch::new("m10-sigterm-connect");
    let repo = init_cow_repo(&lab);
    let real_aigit = aigit_plugin_kit::testing::aigit_bin(env!("CARGO_BIN_EXE_aigit-readfs"));
    let arrived = lab.path("sync-arrived");
    let slow_aigit = lab.path("slow-aigit.sh");
    std::fs::write(
        &slow_aigit,
        format!(
            "#!/bin/sh\nfor a in \"$@\"; do\n  if [ \"$a\" = \"sync\" ]; then\n    touch '{}'\n    sleep 30\n    exit 0\n  fi\ndone\nexec '{}' \"$@\"\n",
            arrived.display(),
            real_aigit.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&slow_aigit, std::fs::Permissions::from_mode(0o755)).unwrap();

    let w2 = lab.path("w2");
    let mut cmd = readfs();
    cmd.current_dir(&repo)
        .args(["cow", "connect"])
        .arg(&w2)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    env(&lab, &mut cmd);
    cmd.env("AIGIT_EXE", &slow_aigit);
    let child = cmd.spawn().unwrap();
    let pid = child.id();

    aigit_plugin_kit::testing::wait_until("reached sync stage", Duration::from_secs(15), || {
        arrived.exists()
    });
    let _ = Command::new("kill")
        .args(["-TERM", &pid.to_string()])
        .status();
    let out = child.wait_with_output().unwrap();
    assert_eq!(
        out.status.code(),
        Some(143),
        "M10：SIGTERM 中断应返回 128+15"
    );
    assert!(!mounted(&w2), "M10：SIGTERM 回滚后不应留下挂载点");
    assert!(!w2.exists(), "M10：SIGTERM 回滚后不应留下新建目录");
    assert!(mounts_under(&lab.root).is_empty());

    // 同一路径、同一分支名重跑 `cow connect` 必须直接成功。
    let mut cleanup = MountCleanup {
        layers: vec![],
        root: lab.root.clone(),
    };
    let ok_w2 = cow_connect(&lab, &repo, &w2, &mut cleanup);
    assert!(mounted(&ok_w2.path));
    cow_unmount(&lab, &ok_w2.layer);
}

/// M13：被 `SIGSTOP` 冻结的 FUSE 挂载绝不能卡死 `aigit-readfs clean`，且 `clean` 不得误卸冻结的活挂载。
#[test]
fn m13_frozen_sigstop_mount_does_not_hang_clean() {
    if !fuse_or_skip("m13_frozen_sigstop_mount_does_not_hang_clean") {
        return;
    }
    let _g = GLOBAL_CLEAN_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let lab = Scratch::new("m13-sigstop-clean");
    lab.write("lower/a.txt", "a\n");
    let lower = lab.path("lower");
    let layer = lab.path("layer");
    let mp = lab.path("mp");

    let (guard, ready) = spawn_cow_mount(&lower, &layer, &mp);
    let pid = ready["pid"].as_u64().unwrap().to_string();
    let mp_canon = guard.mp.clone();

    let _ = Command::new("kill").args(["-STOP", &pid]).status();
    let start = Instant::now();
    let out = readfs()
        .args(["clean", "--mountpoint"])
        .arg(&mp_canon)
        .output()
        .unwrap();
    let elapsed = start.elapsed();
    let _ = Command::new("kill").args(["-CONT", &pid]).status();

    let still_mounted = mounted(&mp_canon);
    drop(guard);

    assert!(
        out.status.success(),
        "clean 失败：{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        elapsed < Duration::from_secs(3),
        "M13：遇到 SIGSTOP 冻结的挂载时 clean 必须在超时内返回，实际耗时 {elapsed:?}"
    );
    assert!(still_mounted, "M13：冻结中的活挂载不能被当成死挂载误卸");
    assert!(!mounted(&mp_canon));
}

/// M14：层目录被 `mv` 走或不存在时，`cow status` 明确报错而非静默返回空改动；
/// 用被 `mv` 走的层重新 `cow mount` 会因与工作树登记路径不符被拒。
#[test]
fn m14_moved_layer_errors_instead_of_silent_empty_or_mismatch() {
    if !fuse_or_skip("m14_moved_layer_errors_instead_of_silent_empty_or_mismatch") {
        return;
    }
    let lab = Scratch::new("m14-moved-layer");
    let repo = init_cow_repo(&lab);

    // 1. 不存在的层目录调用 `cow status` 必须报错。
    let missing_status = readfs()
        .args(["cow", "status", "--layer"])
        .arg(lab.path("nonexistent-layer"))
        .output()
        .unwrap();
    assert!(
        !missing_status.status.success(),
        "M14：不存在的层目录 cow status 不能静默返回 ok:true"
    );

    // 2. 正常 `cow connect` -> `cow unmount` -> `mv` 走层目录 -> `cow mount --layer <moved>` 必须被拒。
    let mut cleanup = MountCleanup {
        layers: vec![],
        root: lab.root.clone(),
    };
    let custom = lab.path("orig-layer");
    let w2 = lab.path("w2");
    let mut conn = readfs();
    conn.current_dir(&repo)
        .args(["cow", "connect"])
        .arg(&w2)
        .arg("--layer")
        .arg(&custom);
    let out = env(&lab, &mut conn).output().unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let said = json(&out);
    let layer_canon = PathBuf::from(said["layer"].as_str().unwrap());
    cleanup.layers.push(layer_canon.clone());
    cow_unmount(&lab, &layer_canon);

    let moved = lab.path("moved-layer");
    std::fs::rename(&layer_canon, &moved).unwrap();

    // 经工作目录路径重挂应发现登记的层目录已失踪。
    let mut remount_path = readfs();
    remount_path
        .current_dir(&repo)
        .args(["cow", "mount"])
        .arg(&w2);
    let rp_out = env(&lab, &mut remount_path).output().unwrap();
    assert!(
        !rp_out.status.success(),
        "M14：层目录已移走，按路径重挂应报错"
    );

    // 直接用移动后的 `--layer` 挂载，也因与 `tree/.git` 指向的工作树登记路径不符被拒。
    let mut remount_moved = readfs();
    remount_moved
        .current_dir(&repo)
        .args(["cow", "mount", "--layer"])
        .arg(&moved);
    let rm_out = env(&lab, &mut remount_moved).output().unwrap();
    let rm_json = json(&rm_out);
    assert!(
        !rm_out.status.success(),
        "M14：用 mv 走的层挂回原工作树必须拒绝：{rm_json}"
    );
    assert_eq!(rm_json["error"], "conflict", "{rm_json}");
    assert!(!mounted(&w2));
}

/// M15：悬空符号链接目标拒绝、已挂空目录目标拒绝、守护握手超时可配置且不死等。
#[test]
fn m15_dangling_symlink_already_mounted_and_handshake_timeout() {
    if !fuse_or_skip("m15_dangling_symlink_already_mounted_and_handshake_timeout") {
        return;
    }
    let lab = Scratch::new("m15-edge-connect");
    let repo = init_cow_repo(&lab);

    // 1. 悬空符号链接作为 `cow connect` 目标路径：必须拒绝且不破坏符号链接。
    let dangling = lab.path("dangling-target");
    std::os::unix::fs::symlink(lab.path("nowhere-target"), &dangling).unwrap();
    let mut cmd_sym = readfs();
    cmd_sym
        .current_dir(&repo)
        .args(["cow", "connect"])
        .arg(&dangling);
    let out_sym = env(&lab, &mut cmd_sym).output().unwrap();
    let json_sym = json(&out_sym);
    assert!(
        !out_sym.status.success(),
        "M15：悬空符号链接目标必须拒绝：{json_sym}"
    );
    assert!(
        std::fs::symlink_metadata(&dangling)
            .unwrap()
            .file_type()
            .is_symlink(),
        "M15：悬空符号链接不应被误删或改写"
    );

    // 2. 已经挂着空目录的目标路径：即使目录看起来是空的，也必须报 busy 拒绝（不叠加挂载）。
    let empty_lower = lab.path("empty-lower");
    std::fs::create_dir_all(&empty_lower).unwrap();
    let busy_mp = lab.path("already-mounted-empty");
    let (guard, _) = spawn_cow_mount(&empty_lower, &lab.path("busy-layer"), &busy_mp);
    let mut cmd_busy = readfs();
    cmd_busy
        .current_dir(&repo)
        .args(["cow", "connect"])
        .arg(&busy_mp);
    let out_busy = env(&lab, &mut cmd_busy).output().unwrap();
    let json_busy = json(&out_busy);
    drop(guard);
    assert!(
        !out_busy.status.success(),
        "M15：已挂着的空目录必须拒绝：{json_busy}"
    );
    assert_eq!(json_busy["error"], "busy", "{json_busy}");

    // 3. 握手超时保护：将 `AIGIT_READFS_MOUNT_TIMEOUT_MS=1` 设为 1ms，必然快速超时并干净回滚。
    let wt_to = lab.path("wt-timeout");
    let mut cmd_to = readfs();
    cmd_to
        .current_dir(&repo)
        .env("AIGIT_READFS_MOUNT_TIMEOUT_MS", "1")
        .args(["cow", "connect"])
        .arg(&wt_to);
    let out_to = env(&lab, &mut cmd_to).output().unwrap();
    let json_to = json(&out_to);
    // 极快机器上 1ms 也可能来不及超时；若失败则必为超时且完全回滚，若偶发成功则正常卸载。
    if !out_to.status.success() {
        assert_eq!(json_to["error"], "mount", "{json_to}");
        assert!(!mounted(&wt_to), "M15：握手超时回滚后不应留挂载");
        assert!(!wt_to.exists(), "M15：握手超时回滚后不应留目录");
    } else if let Some(l) = json_to["layer"].as_str() {
        cow_unmount(&lab, &PathBuf::from(l));
    }
}

/// M17：文件系统不支持 Unix 套接字（`EOPNOTSUPP`）时自动回退到私有短目录；
/// `SIGKILL` 遗留的外部 `*.ctl` 套接字会被 `aigit-readfs clean` 清理。
#[test]
fn m17_socket_eopnotsupp_fallback_and_dead_ctl_cleanup() {
    if !fuse_or_skip("m17_socket_eopnotsupp_fallback_and_dead_ctl_cleanup") {
        return;
    }
    let _g = GLOBAL_CLEAN_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let lab = Scratch::new("m17-sock-fallback");
    lab.write("lower/a.txt", "a\n");
    let lower = lab.path("lower");
    let layer = lab.path("layer");
    let mp = lab.path("mp");
    let custom_tmp = lab.path("sock-tmp");
    std::fs::create_dir_all(&custom_tmp).unwrap();

    // 模拟层目录所在文件系统不支持 Unix 套接字：强制回退到 `custom_tmp` 下的私有短目录。
    let mut child = readfs()
        .env("TMPDIR", &custom_tmp)
        .env("AIGIT_READFS_TEST_SOCKET_UNSUPPORTED_PREFIX", &layer)
        .args(["cow", "mount", "--lower"])
        .arg(&lower)
        .arg("--layer")
        .arg(&layer)
        .arg("--mountpoint")
        .arg(&mp)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    use std::io::BufRead;
    let mut line = String::new();
    std::io::BufReader::new(child.stdout.take().unwrap())
        .read_line(&mut line)
        .unwrap();
    let ready: serde_json::Value = serde_json::from_str(&line).unwrap();
    assert_eq!(ready["ok"], true, "M17：EOPNOTSUPP 回退应挂载成功：{ready}");
    let mp_canon = PathBuf::from(ready["mountpoint"].as_str().unwrap());

    // 验证实际套接字确实回退到了 `custom_tmp` 下（而非 `layer/run/ctl`）。
    let ctl_rec = std::fs::read_to_string(layer.join("control")).unwrap();
    let ctl_json: serde_json::Value = serde_json::from_str(&ctl_rec).unwrap();
    let sock_path = PathBuf::from(ctl_json["socket"].as_str().unwrap());
    assert!(
        sock_path.starts_with(custom_tmp.canonicalize().unwrap()),
        "M17：应回退到 TMPDIR 私有目录，实际：{}",
        sock_path.display()
    );
    assert!(sock_path.exists());

    // SIGKILL 守护进程后，死套接字残留；执行 `clean` 后死挂载和死 `.ctl` 都被清理。
    child.kill().unwrap();
    child.wait().unwrap();
    aigit_plugin_kit::testing::wait_until("dead mount", Duration::from_secs(5), || {
        std::fs::read_dir(&mp_canon).is_err()
    });
    assert!(sock_path.exists(), "SIGKILL 后外部 .ctl 应暂时残留");

    let clean_out = readfs()
        .env("TMPDIR", &custom_tmp)
        .arg("clean")
        .output()
        .unwrap();
    assert!(clean_out.status.success());
    assert!(!mounted(&mp_canon), "M17：死挂载应被清掉");
    assert!(
        !sock_path.exists(),
        "M17：SIGKILL 遗留的死 .ctl 套接字应被 clean 清理"
    );
}

/// M18：卸载或被杀后的写时复制工作树挂载点，绝不能被另一个无关层顶替挂载。
#[test]
fn m18_foreign_layer_cannot_steal_worktree_mountpoint() {
    if !fuse_or_skip("m18_foreign_layer_cannot_steal_worktree_mountpoint") {
        return;
    }
    let lab = Scratch::new("m18-hijack");
    let repo = init_cow_repo(&lab);
    let mut cleanup = MountCleanup {
        layers: vec![],
        root: lab.root.clone(),
    };
    let w1 = cow_connect(&lab, &repo, &lab.path("w1"), &mut cleanup);
    cow_unmount(&lab, &w1.layer);
    assert!(!mounted(&w1.path));

    // 另一无关层尝试直接挂到 w1 的挂载点上：必须被 `verify_worktree_mount_identity` 拒绝。
    lab.write("foreign-lower/evil.txt", "hijack\n");
    let foreign_layer = lab.path("foreign-layer");
    std::fs::create_dir_all(&foreign_layer).unwrap();
    let mut steal = readfs();
    steal
        .current_dir(&repo)
        .args(["cow", "mount", "--lower"])
        .arg(lab.path("foreign-lower"))
        .arg("--layer")
        .arg(&foreign_layer)
        .arg("--mountpoint")
        .arg(&w1.path);
    let out = env(&lab, &mut steal).output().unwrap();
    let said = json(&out);
    assert!(
        !out.status.success(),
        "M18：无关层绝不能顶替挂到已登记工作树的挂载点：{said}"
    );
    assert_eq!(said["error"], "conflict", "{said}");
    assert!(!mounted(&w1.path));
}
