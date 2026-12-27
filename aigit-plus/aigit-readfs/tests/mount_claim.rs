//! 统一挂载点认领、唯一死挂载清理器、目标校验错误码与 S18 私有目录/套接字安全校验测试
//! （C3、C11、M1/M13/M15/M17/S15/S18）。没有 FUSE 时跳过。
//! 每条测试均隔离在自己的临时根目录并通过 `run_bounded_test` 施加 120 秒总时限，互不干扰。

#![cfg(target_os = "linux")]

mod common;

use common::{
    CLEAN_PREFIX_ENV, MountCleanup, PauseGuard, TEST_DEADLINE, WAIT_LIMIT, cow_unmount,
    fuse_or_skip, git_env as env, init_cow_repo, mounted, parse_json as json, readfs,
    run_bounded_test, run_timeout, send_sig, spawn_cow_mount, spawn_cow_mount_opts,
    wait_child_output, wait_dead_mount, wait_for_ok,
};
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

struct ResumeOnDrop(u32);
impl Drop for ResumeOnDrop {
    fn drop(&mut self) {
        let _ = send_sig(self.0, "-CONT");
    }
}

/// M1 / C3 #1：无参 `clean` 跨 `$TMPDIR`、无 `.lock` 仍统一走 `clean-locks/` 清理死挂载，且限定在本测试根目录内。
#[test]
fn clean_removes_dead_mounts_across_tmpdir_without_lock_file() {
    if !fuse_or_skip("clean_removes_dead_mounts_across_tmpdir_without_lock_file") {
        return;
    }
    run_bounded_test("claim-m1", TEST_DEADLINE, |lab, scope| {
        scope.step("启动 run 挂载并等待挂载点就绪");
        lab.write("src/a.txt", "a\n");
        let (src, tmp_a, tmp_b) = (lab.path("src"), lab.path("tmp-a"), lab.path("tmp-b"));
        std::fs::create_dir_all(&tmp_a).unwrap();
        std::fs::create_dir_all(&tmp_b).unwrap();

        let note = lab.path("mp.txt");
        let pid_file = lab.path("sleep.pid");
        let script = format!(
            "echo $$ > '{}'; echo \"$AIGIT_READFS_MOUNT\" > '{}'; exec sleep 30",
            pid_file.display(),
            note.display()
        );
        let mut child = readfs()
            .env("TMPDIR", &tmp_a)
            .args(["run", "--dir"])
            .arg(&src)
            .args(["--", "sh", "-c", &script])
            .spawn()
            .unwrap();
        scope.track_pid(child.id());
        wait_for_ok("mp written", || match std::fs::read_to_string(&note) {
            Ok(s) if s.ends_with('\n') => Ok(()),
            other => Err(format!("note={} content={other:?}", note.display())),
        });
        if let Ok(raw) = std::fs::read_to_string(&pid_file)
            && let Ok(sleep_pid) = raw.trim().parse::<u32>()
        {
            scope.track_pid(sleep_pid);
        }
        let mp = PathBuf::from(std::fs::read_to_string(&note).unwrap().trim());
        assert!(mounted(&mp));

        scope.step("强杀 run 进程制造无 .lock 死挂载");
        let _ = std::fs::remove_file(mp.with_extension("lock"));
        child.kill().unwrap();
        child.wait().unwrap();
        wait_dead_mount("dead mount", &mp);

        scope.step("在另一 TMPDIR 下执行隔离 clean 清理死挂载");
        let mut clean_cmd = scope.clean_cmd();
        clean_cmd.env("TMPDIR", &tmp_b);
        let out = run_timeout("m1 clean", &mut clean_cmd);
        let said = json(&out);
        scope.force_cleanup();
        assert!(out.status.success(), "{said}");
        assert!(!mounted(&mp), "跨 TMPDIR 死挂载必须被清：{said}");
        assert!(
            said["cleaned"]
                .as_array()
                .unwrap()
                .iter()
                .any(|v| v.as_str() == Some(mp.to_str().unwrap()))
        );
    });
}

/// S15：并发 `clean --mountpoint` 与重挂同一挂载点走同一把清理锁，绝不误卸新活挂载。
#[test]
fn concurrent_clean_cannot_unmount_freshly_remounted_mount() {
    if !fuse_or_skip("concurrent_clean_cannot_unmount_freshly_remounted_mount") {
        return;
    }
    run_bounded_test("claim-s15", TEST_DEADLINE, |lab, scope| {
        scope.step("挂起初始 cow mount 并强杀制造死挂载");
        lab.write("lower/a.txt", "alive\n");
        let (lower, layer, mp) = (lab.path("lower"), lab.path("layer"), lab.path("mp"));

        let (mut first, ready1) = spawn_cow_mount(&lower, &layer, &mp);
        scope.track_pid(ready1["pid"].as_u64().unwrap() as u32);
        let mp_canon = first.mp.clone();
        let mut child = first.child.take().unwrap();
        child.kill().unwrap();
        child.wait().unwrap();
        wait_dead_mount("dead mount", &mp_canon);

        scope.step("启动 clean --mountpoint 并在强卸前暂停");
        let pause = PauseGuard::new(lab.path("pause-s15"));
        let clean_child = readfs()
            .args(["clean", "--mountpoint"])
            .arg(&mp_canon)
            .env(
                "AIGIT_READFS_TEST_PAUSE",
                pause.env_val("clean_before_force_unmount"),
            )
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        scope.track_pid(clean_child.id());
        pause.wait_reached("clean reached pause point");

        scope.step("并发起同一挂载点重挂并等其拿到层锁");
        let (l_c, lay_c, mp_c) = (lower.clone(), layer.clone(), mp_canon.clone());
        let (remount_tx, remount_rx) = mpsc::channel();
        let remount_handle = std::thread::spawn(move || {
            let res = spawn_cow_mount(&l_c, &lay_c, &mp_c);
            let _ = remount_tx.send(res);
        });
        // 等重挂进程拿到层锁并排队等同一把清理锁（规则 2：不用固定 sleep）。
        wait_for_ok("remount acquired layer lock", || {
            if aigit_readfs::is_layer_locked(&layer).unwrap_or(false) {
                Ok(())
            } else {
                Err(format!(
                    "layer_locked=false remount_finished={}",
                    remount_handle.is_finished()
                ))
            }
        });
        pause.release();

        scope.step("等待 clean 与重挂各自收尾");
        let clean_out = wait_child_output("s15 clean --mountpoint", clean_child, WAIT_LIMIT);
        assert!(clean_out.status.success(), "{clean_out:?}");
        let (guard2, ready2) = remount_rx
            .recv_timeout(WAIT_LIMIT)
            .expect("s15 重挂线程超时未返回");
        scope.track_pid(ready2["pid"].as_u64().unwrap() as u32);
        remount_handle.join().unwrap();
        assert!(mounted(&mp_canon), "新活挂载绝不能被并发 clean 误卸");
        assert_eq!(
            std::fs::read_to_string(mp_canon.join("a.txt")).unwrap(),
            "alive\n"
        );
        drop(guard2);
        assert!(!mounted(&mp_canon));
    });
}

/// M13：被 `SIGSTOP` 冻结的活挂载不会卡死 `clean --mountpoint` 或无参 `clean`，也不会被误判为死挂载。
#[test]
fn frozen_sigstop_mount_does_not_hang_clean() {
    if !fuse_or_skip("frozen_sigstop_mount_does_not_hang_clean") {
        return;
    }
    run_bounded_test("claim-m13", TEST_DEADLINE, |lab, scope| {
        scope.step("启动 cow mount");
        lab.write("lower/a.txt", "a\n");
        let (guard, ready) =
            spawn_cow_mount(&lab.path("lower"), &lab.path("layer"), &lab.path("mp"));
        let pid = ready["pid"].as_u64().unwrap() as u32;
        scope.track_pid(pid);
        let mp_canon = guard.mp.clone();

        scope.step("向 cow mount 发送 SIGSTOP 并运行 clean --mountpoint");
        send_sig(pid, "-STOP");
        let resume = ResumeOnDrop(pid);
        let start = Instant::now();
        let mut clean_cmd = readfs();
        clean_cmd.args(["clean", "--mountpoint"]).arg(&mp_canon);
        let out = run_timeout("m13 clean --mountpoint", &mut clean_cmd);
        let elapsed = start.elapsed();

        scope.step("对冻结挂载运行隔离无参 clean");
        let start_all = Instant::now();
        let mut clean_all_cmd = scope.clean_cmd();
        let out_all = run_timeout("m13 scoped clean", &mut clean_all_cmd);
        let elapsed_all = start_all.elapsed();
        drop(resume);

        scope.step("核对冻结挂载仍在并清理卸载");
        let still = mounted(&mp_canon);
        drop(guard);
        assert!(out.status.success(), "{out:?}");
        assert!(out_all.status.success(), "{out_all:?}");
        assert!(elapsed < Duration::from_secs(3), "elapsed={elapsed:?}");
        assert!(
            elapsed_all < Duration::from_secs(3),
            "elapsed_all={elapsed_all:?}"
        );
        assert!(still, "冻结中的活挂载不能被误卸");
    });
}

/// C3 #2：挂载点经符号链接指向断连 `ENOTCONN` FUSE 时，规范化父目录拼末段仍与 `mountinfo` 对齐并清理。
#[test]
fn symlink_to_enotconn_mountpoint_cleaned_and_matched() {
    if !fuse_or_skip("symlink_to_enotconn_mountpoint_cleaned_and_matched") {
        return;
    }
    run_bounded_test("claim-sym-enotconn", TEST_DEADLINE, |lab, scope| {
        scope.step("挂起挂载点并强杀制造 ENOTCONN");
        lab.write("lower/a.txt", "a\n");
        let real_parent = lab.path("real-dir");
        std::fs::create_dir_all(&real_parent).unwrap();
        let real_mp = real_parent.join("mp");
        let link_parent = lab.path("link-dir");
        std::os::unix::fs::symlink(&real_parent, &link_parent).unwrap();
        let sym_mp = link_parent.join("mp");
        let layer = lab.path("layer");

        let (mut guard, ready) = spawn_cow_mount(&lab.path("lower"), &layer, &real_mp);
        scope.track_pid(ready["pid"].as_u64().unwrap() as u32);
        let mp_canon = guard.mp.clone();
        let mut child = guard.child.take().unwrap();
        child.kill().unwrap();
        child.wait().unwrap();
        wait_dead_mount("enotconn", &mp_canon);

        scope.step("经符号链接父目录路径调 clean --mountpoint");
        let mut clean_cmd = readfs();
        clean_cmd.args(["clean", "--mountpoint"]).arg(&sym_mp);
        let out = run_timeout("symlink clean --mountpoint", &mut clean_cmd);
        assert!(out.status.success(), "{out:?}");
        assert!(
            !mounted(&mp_canon),
            "经符号链接路径应成功清掉 ENOTCONN 挂载"
        );
    });
}

/// C3 #3：异层 A 的死挂载在目标目录上时，`cow connect`、`cow init` 与 `clean --layer B` 均走唯一死挂载清理器，
/// 全部拒收（报 `busy`），绝不绕过 M18 强卸层 A。
#[test]
fn foreign_dead_mount_refused_by_connect_init_and_clean_layer() {
    if !fuse_or_skip("foreign_dead_mount_refused_by_connect_init_and_clean_layer") {
        return;
    }
    run_bounded_test("claim-c3-m18", TEST_DEADLINE, |lab, scope| {
        scope.step("准备仓库并在共享目标上制造层 A 死挂载");
        let _cleanup = MountCleanup::new(lab.root.clone());
        let repo = init_cow_repo(lab);
        lab.write("la/a.txt", "a\n");
        let layer_a = lab.path("layer-a");
        let layer_b = lab.path("layer-b");
        std::fs::create_dir_all(&layer_b).unwrap();
        let mp = lab.path("shared-target");

        let (mut guard_a, ready_a) = spawn_cow_mount(&lab.path("la"), &layer_a, &mp);
        scope.track_pid(ready_a["pid"].as_u64().unwrap() as u32);
        let mp_canon = guard_a.mp.clone();
        let mut child = guard_a.child.take().unwrap();
        child.kill().unwrap();
        child.wait().unwrap();
        wait_dead_mount("dead mount A", &mp_canon);

        scope.step("验证 cow connect 拒绝异层死挂载");
        let mut conn = readfs();
        conn.current_dir(&repo)
            .args(["cow", "connect"])
            .arg(&mp_canon);
        let out_conn = run_timeout("foreign cow connect", env(lab, &mut conn));
        assert_eq!(json(&out_conn)["error"], "busy", "{out_conn:?}");
        assert!(mounted(&mp_canon), "cow connect 绝不能静默强卸层 A 死挂载");

        scope.step("验证 cow init 拒绝异层死挂载");
        let mut init = readfs();
        init.current_dir(&repo)
            .args(["cow", "init", "--layer"])
            .arg(&layer_b)
            .args(["--branch", "aigit/b", "--mountpoint"])
            .arg(&mp_canon);
        let out_init = run_timeout("foreign cow init", env(lab, &mut init));
        assert_eq!(json(&out_init)["error"], "busy", "{out_init:?}");
        assert!(mounted(&mp_canon), "cow init 绝不能静默强卸层 A 死挂载");

        scope.step("显式 clean --mountpoint 清理死挂载");
        let mut clean_cmd = readfs();
        clean_cmd.args(["clean", "--mountpoint"]).arg(&mp_canon);
        let clean = run_timeout("foreign clean --mountpoint", &mut clean_cmd);
        assert!(clean.status.success());
        assert!(!mounted(&mp_canon));
    });
}

/// C3 #4 / M15：统一目标校验错误码——普通文件 `usage`、悬空软链 `usage`、非空 `busy`、已挂 `busy`、握手超时回滚。
#[test]
fn target_validation_returns_unified_usage_and_busy_codes() {
    if !fuse_or_skip("target_validation_returns_unified_usage_and_busy_codes") {
        return;
    }
    run_bounded_test("claim-m15", TEST_DEADLINE, |lab, scope| {
        scope.step("准备仓库并校验普通文件与悬空软链目标");
        let _cleanup = MountCleanup::new(lab.root.clone());
        let repo = init_cow_repo(lab);

        // 1. 普通文件目标：`cow connect` 与 `Mount::cow_at` 统一报 `usage`。
        let file_target = lab.path("file-target");
        std::fs::write(&file_target, "not-a-dir").unwrap();
        let mut cmd_file = readfs();
        cmd_file
            .current_dir(&repo)
            .args(["cow", "connect"])
            .arg(&file_target);
        let out_file = run_timeout("m15 file target", env(lab, &mut cmd_file));
        assert_eq!(json(&out_file)["error"], "usage", "{out_file:?}");
        assert_eq!(out_file.status.code(), Some(124));

        // 2. 悬空符号链接目标：统一报 `usage` 且不破坏符号链接。
        let dangling = lab.path("dangling-target");
        std::os::unix::fs::symlink(lab.path("nowhere"), &dangling).unwrap();
        let mut cmd_sym = readfs();
        cmd_sym
            .current_dir(&repo)
            .args(["cow", "connect"])
            .arg(&dangling);
        let out_sym = run_timeout("m15 dangling target", env(lab, &mut cmd_sym));
        assert_eq!(json(&out_sym)["error"], "usage", "{out_sym:?}");
        assert!(
            std::fs::symlink_metadata(&dangling)
                .unwrap()
                .file_type()
                .is_symlink()
        );

        scope.step("校验已挂空目录报 busy");
        let empty_lower = lab.path("empty-lower");
        std::fs::create_dir_all(&empty_lower).unwrap();
        let busy_mp = lab.path("mounted-empty");
        let (guard, ready) = spawn_cow_mount(&empty_lower, &lab.path("busy-layer"), &busy_mp);
        scope.track_pid(ready["pid"].as_u64().unwrap() as u32);
        let mut cmd_busy = readfs();
        cmd_busy
            .current_dir(&repo)
            .args(["cow", "connect"])
            .arg(&busy_mp);
        let out_busy = run_timeout("m15 busy mountpoint", env(lab, &mut cmd_busy));
        drop(guard);
        assert_eq!(json(&out_busy)["error"], "busy", "{out_busy:?}");
        assert_eq!(out_busy.status.code(), Some(125));

        scope.step("校验 1ms 握手超时回滚");
        let wt_to = lab.path("wt-timeout");
        let mut cmd_to = readfs();
        cmd_to
            .current_dir(&repo)
            .env("AIGIT_READFS_MOUNT_TIMEOUT_MS", "1")
            .args(["cow", "connect"])
            .arg(&wt_to);
        let out_to = run_timeout("m15 handshake timeout", env(lab, &mut cmd_to));
        let json_to = json(&out_to);
        if !out_to.status.success() {
            assert_eq!(json_to["error"], "mount", "{json_to}");
            assert!(!mounted(&wt_to) && !wt_to.exists());
        } else if let Some(l) = json_to["layer"].as_str() {
            cow_unmount(lab, &PathBuf::from(l));
        }
    });
}

/// M17 & S18 & C11 #1：套接字 `EOPNOTSUPP` 回退与死 `.ctl` 清理；私有目录与套接字共用同一安全校验。
#[test]
fn socket_fallback_cleanup_and_s18_private_dir_security() {
    if !fuse_or_skip("socket_fallback_cleanup_and_s18_private_dir_security") {
        return;
    }
    run_bounded_test("claim-m17-s18", TEST_DEADLINE, |lab, scope| {
        scope.step("测试套接字 EOPNOTSUPP 回退与死 .ctl 清理");
        lab.write("lower/a.txt", "a\n");
        lab.write("l2/a.txt", "b\n");
        // 路径放不下套接字时程序会另选目录，这里要测的是放得下的情形，所以不用 lab 里的长路径。
        let short = tempfile::tempdir_in(aigit_plugin_kit::testing::socket_temp_root()).unwrap();
        let short_root = short.path().canonicalize().unwrap();
        let (lower, layer, mp) = (lab.path("lower"), lab.path("layer"), short_root.join("mp"));
        let custom_tmp = short_root.join("tmp");
        std::fs::create_dir_all(&custom_tmp).unwrap();

        let (mut guard, ready) = spawn_cow_mount_opts(
            Some(&lower),
            &layer,
            Some(&mp),
            &[
                ("TMPDIR", custom_tmp.as_os_str()),
                (
                    "AIGIT_READFS_TEST_SOCKET_UNSUPPORTED_PREFIX",
                    layer.as_os_str(),
                ),
            ],
        );
        scope.track_pid(ready["pid"].as_u64().unwrap() as u32);
        let mp_canon = guard.mp.clone();
        let ctl_json: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(layer.join("control")).unwrap()).unwrap();
        let sock_path = PathBuf::from(ctl_json["socket"].as_str().unwrap());
        assert!(sock_path.starts_with(custom_tmp.canonicalize().unwrap()));
        let mut child = guard.child.take().unwrap();
        child.kill().unwrap();
        child.wait().unwrap();
        wait_dead_mount("dead mount", &mp_canon);
        assert!(sock_path.exists());
        let mut clean_sock = scope.clean_cmd();
        clean_sock
            .env("TMPDIR", &custom_tmp)
            .env(CLEAN_PREFIX_ENV, &short_root);
        assert!(run_timeout("m17 clean", &mut clean_sock).status.success());
        assert!(!mounted(&mp_canon) && !sock_path.exists());

        scope.step("校验 S18 私有目录软链与错误权限拒绝");
        // SAFETY: geteuid 不会失败。
        let uid = unsafe { libc::geteuid() };
        let tmp_sym = lab.path("tmp-sym");
        let attacker = lab.path("attacker");
        std::fs::create_dir_all(&tmp_sym).unwrap();
        std::fs::create_dir_all(&attacker).unwrap();
        std::os::unix::fs::symlink(&attacker, tmp_sym.join(format!("aigit-readfs-{uid}"))).unwrap();
        let mut cmd_sym = readfs();
        cmd_sym
            .env("TMPDIR", &tmp_sym)
            .args(["run", "--dir"])
            .arg(&lower)
            .args(["--", "true"]);
        let out_sym = run_timeout("s18 symlink priv dir", &mut cmd_sym);
        assert!(!out_sym.status.success());
        assert!(std::fs::read_dir(&attacker).unwrap().next().is_none());

        for (tag, mode) in [("t777", 0o777u32), ("t755", 0o755u32), ("t500", 0o500u32)] {
            let tmp_bad = lab.path(tag);
            let priv_dir = tmp_bad.join(format!("aigit-readfs-{uid}"));
            std::fs::create_dir_all(&priv_dir).unwrap();
            std::fs::set_permissions(&priv_dir, std::fs::Permissions::from_mode(mode)).unwrap();
            let mut cmd_bad = readfs();
            cmd_bad
                .env("TMPDIR", &tmp_bad)
                .args(["run", "--dir"])
                .arg(&lower)
                .args(["--", "true"]);
            let out_bad = run_timeout(&format!("s18 bad mode {mode:o}"), &mut cmd_bad);
            let _ = std::fs::set_permissions(&priv_dir, std::fs::Permissions::from_mode(0o700));
            assert!(!out_bad.status.success(), "mode {mode:o} 必须拒绝");
        }

        scope.step("校验控制套接字父目录 0755 时拒绝连接");
        let layer2 = lab.path("s18-layer");
        let (guard2, ready2) = spawn_cow_mount(&lower, &layer2, &lab.path("s18-mp"));
        scope.track_pid(ready2["pid"].as_u64().unwrap() as u32);
        let run_dir = layer2.join("run");
        std::fs::set_permissions(&run_dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        let mut cmd_swap = readfs();
        cmd_swap
            .args(["cow", "swap", "--layer"])
            .arg(&layer2)
            .arg("--lower")
            .arg(lab.path("l2"))
            .args(["--path", "a.txt"]);
        let bad_swap = run_timeout("s18 bad socket dir swap", &mut cmd_swap);
        std::fs::set_permissions(&run_dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        drop(guard2);
        assert!(!bad_swap.status.success());
    });
}

/// 守卫自检：测试卡住且子进程被 `SIGSTOP` 冻结时，到限时必须先 `SIGKILL` 再卸载挂载点，并报出卡在哪一步。
#[test]
fn bounded_watchdog_kills_sigstop_daemon_and_unmounts_on_timeout() {
    if !fuse_or_skip("bounded_watchdog_kills_sigstop_daemon_and_unmounts_on_timeout") {
        return;
    }
    let observed = Arc::new(Mutex::new(None::<(u32, PathBuf)>));
    let observed_worker = Arc::clone(&observed);
    let err = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
        run_bounded_test(
            "claim-watchdog",
            Duration::from_millis(700),
            move |lab, scope| {
                scope.step("挂起测试守护并发送 SIGSTOP");
                lab.write("lower/a.txt", "a\n");
                let (guard, ready) =
                    spawn_cow_mount(&lab.path("lower"), &lab.path("layer"), &lab.path("mp"));
                let pid = ready["pid"].as_u64().unwrap() as u32;
                let mp = guard.mp.clone();
                scope.track_pid(pid);
                *observed_worker.lock().unwrap() = Some((pid, mp));
                send_sig(pid, "-STOP");

                scope.step("模拟卡在冻结挂载");
                // 等待被守卫 SIGKILL + 卸载（模拟无限卡住）。
                let _ = guard.child.as_ref().map(|_| {
                    let wait_end = Instant::now() + Duration::from_secs(10);
                    while Instant::now() < wait_end {
                        std::thread::sleep(Duration::from_millis(50));
                    }
                });
            },
        );
    }))
    .expect_err("超时守卫必须触发 panic");
    let msg = err
        .downcast_ref::<String>()
        .map(String::as_str)
        .or_else(|| err.downcast_ref::<&str>().copied())
        .unwrap_or("");
    assert!(
        msg.contains("模拟卡在冻结挂载") && msg.contains("已 SIGKILL 子进程并卸载本测试挂载点"),
        "超时报错必须指明卡住步骤与强制清理动作：{msg}"
    );
    let (pid, mp) = observed
        .lock()
        .unwrap()
        .clone()
        .expect("daemon pid recorded");
    assert!(!mounted(&mp), "超限时必须已卸掉挂载点 {}", mp.display());
    // 确认被 SIGSTOP 停住的守护进程已被 SIGKILL 杀掉（非存活）。
    let alive = std::fs::read_to_string(format!("/proc/{pid}/stat"))
        .ok()
        .and_then(|s| s.rsplit_once(')').map(|(_, r)| r.to_string()))
        .and_then(|r| r.split_whitespace().next().map(str::to_string))
        .is_some_and(|st| !matches!(st.as_str(), "Z" | "X" | "x"));
    assert!(!alive, "被 SIGSTOP 停住的守护 pid={pid} 必须已被 SIGKILL");
}
