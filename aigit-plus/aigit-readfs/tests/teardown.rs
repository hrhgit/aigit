//! 统一收场（`teardown`）、遇忙策略（`Polite` / `Lazy`）、`stop` 唤醒、`clean` 会话/锁清理、
//! 信号退出与建工作树回滚测试（C2、C5、C13、S13/S14/S16/S17/S19/M10）。没有 FUSE 时跳过。

#![cfg(target_os = "linux")]

mod common;

use aigit_readfs::Mount;
use common::{
    MountCleanup, Scratch, WAIT_LIMIT, cow_connect, cow_unmount, fuse_or_skip, git, git_env as env,
    global_clean_lock, init_cow_repo, mounted, mounts_under, parse_json as json, readfs,
    run_timeout, send_sig, spawn_cow_mount, wait_child_output, wait_dead_mount, wait_for_file,
    wait_for_ok,
};
use std::io::{Seek, SeekFrom, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::io::AsRawFd;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// S13：`cp -a` 复制出的层目录副本绝不能换掉或卸掉原活挂载。
#[test]
fn cp_a_layer_cannot_unmount_or_swap_live_original() {
    if !fuse_or_skip("cp_a_layer_cannot_unmount_or_swap_live_original") {
        return;
    }
    let lab = Scratch::new("teardown-cp-a");
    lab.write("l1/a.txt", "from-l1\n");
    lab.write("l2/a.txt", "from-l2\n");
    let (l1, l2) = (lab.path("l1"), lab.path("l2"));
    let (layer1, layer2, mp1) = (lab.path("layer1"), lab.path("layer2"), lab.path("mp1"));

    let (mut guard, _) = spawn_cow_mount(&l1, &layer1, &mp1);
    let mp1_canon = guard.mp.clone();
    assert_eq!(
        std::fs::read_to_string(mp1_canon.join("a.txt")).unwrap(),
        "from-l1\n"
    );

    let cp = Command::new("cp")
        .args(["-a"])
        .arg(&layer1)
        .arg(&layer2)
        .status()
        .unwrap();
    assert!(cp.success());

    let swap_out = readfs()
        .args(["cow", "swap", "--layer"])
        .arg(&layer2)
        .arg("--lower")
        .arg(&l2)
        .args(["--path", "a.txt"])
        .output()
        .unwrap();
    assert!(!swap_out.status.success(), "副本 swap 必须拒绝");
    assert_eq!(
        std::fs::read_to_string(mp1_canon.join("a.txt")).unwrap(),
        "from-l1\n"
    );

    let um_out = readfs()
        .args(["cow", "unmount", "--layer"])
        .arg(&layer2)
        .output()
        .unwrap();
    assert!(!um_out.status.success(), "副本 unmount 必须拒绝");
    assert!(mounted(&mp1_canon));
    assert!(guard.child.as_mut().unwrap().try_wait().unwrap().is_none());

    let real_um = readfs()
        .args(["cow", "unmount", "--layer"])
        .arg(&layer1)
        .output()
        .unwrap();
    assert!(real_um.status.success());
    assert!(guard.child.take().unwrap().wait().unwrap().success());
    assert!(!mounted(&mp1_canon));
}

/// S14 / C2：`cow unmount` 默认 `Polite` 遇打开写句柄与脏 `MAP_SHARED` mmap 报 `busy` 并列出 `holders`，
/// 保持挂载存活且不丢脏数据；释放后正常严格卸载。
#[test]
fn polite_unmount_refuses_busy_mount_and_preserves_dirty_mmap() {
    if !fuse_or_skip("polite_unmount_refuses_busy_mount_and_preserves_dirty_mmap") {
        return;
    }
    let lab = Scratch::new("teardown-busy-mmap");
    let repo = init_cow_repo(&lab);
    lab.write("repo/f_rw.txt", "init-rw\n");
    lab.write("repo/f_mmap.txt", &"A".repeat(4096));
    git(&lab, &repo, &["add", "-A"]);
    git(&lab, &repo, &["commit", "-q", "-m", "add files"]);
    let mut cleanup = MountCleanup::new(lab.root.clone());
    let w2 = cow_connect(&lab, &repo, &lab.path("w2"), &mut cleanup);

    let mut rw = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(w2.path.join("f_rw.txt"))
        .unwrap();
    let mmap_file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(w2.path.join("f_mmap.txt"))
        .unwrap();
    let page_len = 4096usize;
    // SAFETY: mmap_file 大小至少 4096 字节，测试结束前 msync + munmap。
    let ptr = unsafe {
        libc::mmap(
            std::ptr::null_mut(),
            page_len,
            libc::PROT_READ | libc::PROT_WRITE,
            libc::MAP_SHARED,
            mmap_file.as_raw_fd(),
            0,
        )
    };
    assert_ne!(ptr, libc::MAP_FAILED);
    let dirty_marker = b"DIRTY-MMAP-S14-PRESERVED";
    // SAFETY: ptr 指向有效的 4096 字节可写映射。
    unsafe {
        std::ptr::copy_nonoverlapping(dirty_marker.as_ptr(), ptr.cast::<u8>(), dirty_marker.len());
    }

    let mut um_cmd = readfs();
    um_cmd
        .current_dir(&repo)
        .args(["cow", "unmount"])
        .arg(&w2.path);
    let um_out = env(&lab, &mut um_cmd).output().unwrap();
    let um_json = json(&um_out);
    assert_eq!(um_out.status.code(), Some(125), "{um_json}");
    assert_eq!(um_json["error"], "busy", "{um_json}");
    assert!(
        um_json["data"]["holders"]
            .as_array()
            .is_some_and(|h| !h.is_empty()),
        "应列出 data.holders：{um_json}"
    );
    assert!(mounted(&w2.path));

    // SAFETY: ptr 仍然有效。
    unsafe {
        assert_eq!(libc::msync(ptr, page_len, libc::MS_SYNC), 0);
        assert_eq!(libc::munmap(ptr, page_len), 0);
    }
    drop(mmap_file);
    rw.seek(SeekFrom::End(0)).unwrap();
    rw.write_all(b"appended-after-refused\n").unwrap();
    rw.sync_all().unwrap();
    drop(rw);

    let mut ok_cmd = readfs();
    ok_cmd
        .current_dir(&repo)
        .args(["cow", "unmount"])
        .arg(&w2.path);
    let ok_out = env(&lab, &mut ok_cmd).output().unwrap();
    let ok_json = json(&ok_out);
    assert!(ok_out.status.success(), "{ok_json}");
    assert_eq!(ok_json["lazy_unmount"], false, "{ok_json}");
    assert!(!mounted(&w2.path));
    assert!(
        std::fs::read(w2.layer.join("tree/f_mmap.txt"))
            .unwrap()
            .starts_with(dirty_marker)
    );
    assert!(
        std::fs::read_to_string(w2.layer.join("tree/f_rw.txt"))
            .unwrap()
            .contains("appended-after-refused")
    );
}

/// S14 / C2 / C13：`cow unmount --lazy` 显式懒卸载；删掉的 `--force` 别名必须被拒；
/// 正常 `cow unmount` 的守护退出 JSON 写 `"stopped": "unmount", "signal": null`，与外部 `SIGTERM` 区分。
#[test]
fn lazy_unmount_rejects_removed_force_and_distinguishes_stop_reason() {
    if !fuse_or_skip("lazy_unmount_rejects_removed_force_and_distinguishes_stop_reason") {
        return;
    }
    // C13：未文档化的 `--force` 别名已删，必须被 clap 拒绝。
    let force_out = readfs()
        .args(["cow", "unmount", "--force", "/tmp/nonexistent"])
        .output()
        .unwrap();
    assert!(!force_out.status.success(), "已删除的 --force 必须报错");

    let lab = Scratch::new("teardown-stop-reason");
    lab.write("lower/a.txt", "a\n");
    let lower = lab.path("lower");

    // 1. 经控制端 `cow unmount` 停止：守护退出 JSON 为 stopped="unmount", signal=null（不自发 SIGTERM，C2 #5）。
    let layer1 = lab.path("layer1");
    let (mut g1, _) = spawn_cow_mount(&lower, &layer1, &lab.path("mp1"));
    let um1 = readfs()
        .args(["cow", "unmount", "--layer"])
        .arg(&layer1)
        .output()
        .unwrap();
    assert!(um1.status.success(), "{um1:?}");
    let exit1 = g1.read_exit_json();
    assert!(g1.child.take().unwrap().wait().unwrap().success());
    assert_eq!(exit1["stopped"], "unmount", "{exit1}");
    assert!(exit1["signal"].is_null(), "{exit1}");
    assert_eq!(exit1["lazy_unmount"], false, "{exit1}");

    // 2. 经外部 SIGTERM 停止（同时有打开句柄）：守护退出 JSON 为 stopped="signal", signal=15, lazy_unmount=true。
    let layer2 = lab.path("layer2");
    let (mut g2, ready2) = spawn_cow_mount(&lower, &layer2, &lab.path("mp2"));
    let held = std::fs::File::open(g2.mp.join("a.txt")).unwrap();
    assert!(send_sig(ready2["pid"].as_u64().unwrap() as u32, "-TERM"));
    let exit2 = g2.read_exit_json();
    assert!(g2.child.take().unwrap().wait().unwrap().success());
    drop(held);
    assert_eq!(exit2["stopped"], "signal", "{exit2}");
    assert_eq!(exit2["signal"], 15, "{exit2}");
    assert_eq!(exit2["lazy_unmount"], true, "{exit2}");

    // 3. 显式 `cow unmount --lazy`：遇占用强制懒卸载并汇报 lazy_unmount=true。
    let layer3 = lab.path("layer3");
    let (mut g3, _) = spawn_cow_mount(&lower, &layer3, &lab.path("mp3"));
    let held3 = std::fs::File::open(g3.mp.join("a.txt")).unwrap();
    let lazy_out = readfs()
        .args(["cow", "unmount", "--lazy", "--layer"])
        .arg(&layer3)
        .output()
        .unwrap();
    let lazy_json = json(&lazy_out);
    drop(held3);
    assert!(lazy_out.status.success(), "{lazy_json}");
    assert_eq!(lazy_json["lazy_unmount"], true, "{lazy_json}");
    assert!(g3.child.take().unwrap().wait().unwrap().success());
}

/// S16 / S17：控制套接字缺失且挂载仍活时报 `unmount` 不撒谎；删套接字或移走层目录后 `SIGTERM` 不卡死。
#[test]
fn missing_control_errors_and_sigterm_never_deadlocks_after_socket_or_layer_move() {
    if !fuse_or_skip(
        "missing_control_errors_and_sigterm_never_deadlocks_after_socket_or_layer_move",
    ) {
        return;
    }
    let lab = Scratch::new("teardown-s16-s17");
    let repo = init_cow_repo(&lab);
    let mut cleanup = MountCleanup::new(lab.root.clone());
    let w2 = cow_connect(&lab, &repo, &lab.path("w2"), &mut cleanup);

    let _ = std::fs::remove_file(w2.layer.join("control"));
    let _ = std::fs::remove_file(w2.layer.join("run/ctl"));
    let mut um_cmd = readfs();
    um_cmd
        .current_dir(&repo)
        .args(["cow", "unmount"])
        .arg(&w2.path);
    let out = run_timeout("s16 cow unmount", env(&lab, &mut um_cmd));
    let said = json(&out);
    send_sig(w2.pid, "-TERM");
    wait_for_ok("s16 daemon exits", || {
        if !mounted(&w2.path) {
            Ok(())
        } else {
            Err(format!("mp={} 仍挂着", w2.path.display()))
        }
    });
    assert!(!out.status.success(), "S16 绝不能返回 ok=true：{said}");
    assert_eq!(said["error"], "unmount", "{said}");

    // S17：删套接字与 mv 走层目录后发 SIGTERM 必须在 3 秒内退出并卸载。
    lab.write("lower/a.txt", "a\n");
    let lower = lab.path("lower");
    for move_layer in [false, true] {
        let tag = if move_layer { "mv" } else { "rmsock" };
        let layer = lab.path(&format!("layer-{tag}"));
        let mp = lab.path(&format!("mp-{tag}"));
        let (mut guard, _) = spawn_cow_mount(&lower, &layer, &mp);
        let mp_canon = guard.mp.clone();
        if move_layer {
            std::fs::rename(&layer, lab.path("layer-moved")).unwrap();
        } else {
            std::fs::remove_file(layer.join("run/ctl")).unwrap();
        }
        let child = guard.child.as_mut().unwrap();
        send_sig(child.id(), "-TERM");
        let deadline = Instant::now() + Duration::from_secs(3);
        let exited = loop {
            if let Some(st) = child.try_wait().unwrap() {
                break Some(st);
            }
            if Instant::now() >= deadline {
                break None;
            }
            std::thread::sleep(Duration::from_millis(20));
        };
        let still = mounted(&mp_canon);
        drop(guard);
        assert!(exited.is_some(), "S17({tag})：SIGTERM 超 3 秒卡死");
        assert!(!still, "S17({tag})：SIGTERM 必须完成卸载");
    }
}

/// C2 #2 & #4 & C5 #1：SIGKILL 后先跑全局 `clean` 再跑 `clean --layer <L>`，即使挂载早已不在也清干净
/// `<layer>/control` 与 `run/ctl`；`clean` 同步回收过期 `clean-locks/`；`wait_unmounted` 不建 `<layer>/lock`。
#[test]
fn clean_layer_clears_stale_session_files_sweeps_locks_and_wait_is_readonly() {
    if !fuse_or_skip("clean_layer_clears_stale_session_files_sweeps_locks_and_wait_is_readonly") {
        return;
    }
    let _lock = global_clean_lock();
    let lab = Scratch::new("teardown-clean-session");
    lab.write("lower/a.txt", "a\n");
    let lower = lab.path("lower");
    let layer = lab.path("layer");
    let mp = lab.path("mp");

    let (mut guard, _) = spawn_cow_mount(&lower, &layer, &mp);
    let mp_canon = guard.mp.clone();
    let mut child = guard.child.take().unwrap();
    child.kill().unwrap();
    child.wait().unwrap();
    wait_dead_mount("dead fuse", &mp_canon);
    assert!(layer.join("control").exists());
    assert!(layer.join("run/ctl").exists());

    // 先跑全局 clean 卸掉死挂载，再跑 `clean --layer <L>`：即使无需再卸，仍必须清掉残留会话文件（C2 #2）。
    let mut global_cmd = readfs();
    global_cmd.arg("clean");
    let global = run_timeout("c2 global clean", &mut global_cmd);
    assert!(global.status.success());
    assert!(!mounted(&mp_canon));

    let mut by_layer_cmd = readfs();
    by_layer_cmd.args(["clean", "--layer"]).arg(&layer);
    let by_layer = run_timeout("c2 clean --layer", &mut by_layer_cmd);
    assert!(by_layer.status.success(), "{by_layer:?}");
    assert!(
        !layer.join("control").exists(),
        "C2 #2：clean --layer 必须清掉残留 control"
    );
    assert!(
        !layer.join("run/ctl").exists(),
        "C2 #2：clean --layer 必须清掉残留 run/ctl"
    );

    // C5 #1：对未建过锁的空层目录调 `wait_unmounted`，绝不能副作用建出 `<layer>/lock`。
    let empty_layer = lab.path("empty-layer");
    std::fs::create_dir_all(&empty_layer).unwrap();
    aigit_readfs::wait_unmounted(&empty_layer, None, Duration::from_millis(200)).unwrap();
    assert!(
        !empty_layer.join("lock").exists(),
        "C5 #1：wait_unmounted 探测绝不能建出 <layer>/lock"
    );
}

/// S19 & M10：`cow connect` 保护活层不被破坏、失败回滚清干净自定义 `--layer`、中途 `SIGTERM` 回滚后重跑成功。
#[test]
fn connect_protects_live_layer_and_rolls_back_on_failure_or_sigterm() {
    if !fuse_or_skip("connect_protects_live_layer_and_rolls_back_on_failure_or_sigterm") {
        return;
    }
    let lab = Scratch::new("teardown-rollback");
    let repo = init_cow_repo(&lab);

    // S19a：活层传入 `--layer` 被拒且不截断 mount.log 或写入 tree/.git。
    lab.write("s-lower/f.txt", "f\n");
    let live_layer = lab.path("live-layer");
    let live_mount = Mount::cow_at(lab.path("s-lower"), &live_layer, lab.path("live-mp")).unwrap();
    std::fs::write(live_layer.join("mount.log"), "KEEP-LOG\n").unwrap();
    let mut bad = readfs();
    bad.current_dir(&repo)
        .args(["cow", "connect"])
        .arg(lab.path("wt-bad"))
        .arg("--layer")
        .arg(&live_layer);
    let out_a = env(&lab, &mut bad).output().unwrap();
    let log_after = std::fs::read_to_string(live_layer.join("mount.log")).unwrap_or_default();
    let polluted = live_layer.join("tree/.git").exists();
    live_mount.unmount().unwrap();
    assert!(!out_a.status.success());
    assert_eq!(log_after, "KEEP-LOG\n");
    assert!(!polluted);

    // S19b：`aigit connect` 注入失败时回滚清干净自定义 `--layer`。
    let real_aigit = aigit_plugin_kit::testing::aigit_bin(env!("CARGO_BIN_EXE_aigit-readfs"));
    let fake_fail = lab.path("fake-fail.sh");
    std::fs::write(
        &fake_fail,
        format!(
            "#!/bin/sh\nfor a in \"$@\"; do\n  if [ \"$a\" = \"connect\" ]; then\n    echo '{{\"ok\":false,\"error\":\"conflict\",\"message\":\"injected\"}}'\n    exit 1\n  fi\ndone\nexec '{}' \"$@\"\n",
            real_aigit.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&fake_fail, std::fs::Permissions::from_mode(0o755)).unwrap();

    let custom_layer = lab.path("custom-rollback");
    let wt_fail = lab.path("wt-fail");
    let mut cmd_fail = readfs();
    cmd_fail
        .current_dir(&repo)
        .args(["cow", "connect"])
        .arg(&wt_fail)
        .arg("--layer")
        .arg(&custom_layer);
    env(&lab, &mut cmd_fail);
    cmd_fail.env("AIGIT_EXE", &fake_fail);
    let out_b = cmd_fail.output().unwrap();
    assert!(!out_b.status.success());
    assert_eq!(json(&out_b)["error"], "conflict", "C10：应原样透传错误码");
    assert!(!custom_layer.exists());
    assert!(!mounted(&wt_fail));

    // M10：中途 SIGTERM 立刻回滚，同路径重跑成功。
    let arrived = lab.path("connect-arrived");
    let slow = lab.path("slow-aigit.sh");
    std::fs::write(
        &slow,
        format!(
            "#!/bin/sh\nfor a in \"$@\"; do\n  if [ \"$a\" = \"connect\" ]; then\n    touch '{}'\n    sleep 30\n    exit 0\n  fi\ndone\nexec '{}' \"$@\"\n",
            arrived.display(),
            real_aigit.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&slow, std::fs::Permissions::from_mode(0o755)).unwrap();

    let w2 = lab.path("w2");
    let mut cmd_sig = readfs();
    cmd_sig
        .current_dir(&repo)
        .args(["cow", "connect"])
        .arg(&w2)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    env(&lab, &mut cmd_sig);
    cmd_sig.env("AIGIT_EXE", &slow);
    let child = cmd_sig.spawn().unwrap();
    let pid = child.id();
    wait_for_file(&arrived, "reached connect stage");
    send_sig(pid, "-TERM");
    let out_sig = wait_child_output("m10 cow connect after SIGTERM", child, WAIT_LIMIT);
    assert_eq!(out_sig.status.code(), Some(143));
    assert!(!mounted(&w2) && !w2.exists());

    let mut cleanup = MountCleanup::new(lab.root.clone());
    let ok_w2 = cow_connect(&lab, &repo, &w2, &mut cleanup);
    assert!(mounted(&ok_w2.path));
    cow_unmount(&lab, &ok_w2.layer);
    assert!(mounts_under(&lab.root).is_empty());
}
