//! 挂载生命周期、层身份核对与卸载安全回归测试（覆盖 S13–S16）。
//! 没有 FUSE 时跳过。

#![cfg(target_os = "linux")]

mod common;

use common::{
    MountCleanup, Scratch, cow_connect, fuse_or_skip, git, git_env as env, init_cow_repo, mounted,
    parse_json as json, readfs, spawn_cow_mount,
};
use std::io::{Seek, SeekFrom, Write};
use std::os::unix::io::AsRawFd;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// S13：`cp -a` 复制出的层目录副本绝不能换掉或卸掉原活挂载。
#[test]
fn s13_cp_a_layer_cannot_unmount_or_swap_live_original() {
    if !fuse_or_skip("s13_cp_a_layer_cannot_unmount_or_swap_live_original") {
        return;
    }
    let lab = Scratch::new("s13-cp-a");
    lab.write("l1/a.txt", "from-l1\n");
    lab.write("l2/a.txt", "from-l2\n");
    let l1 = lab.path("l1");
    let l2 = lab.path("l2");
    let layer1 = lab.path("layer1");
    let layer2 = lab.path("layer2");
    let mp1 = lab.path("mp1");

    let (mut guard, _ready) = spawn_cow_mount(&l1, &layer1, &mp1);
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
    assert!(cp.success(), "cp -a 失败");

    // 副本执行 cow swap 必须被拒绝，且不能改写原活挂载内容和 layer1/lower。
    let swap_out = readfs()
        .args(["cow", "swap", "--layer"])
        .arg(&layer2)
        .arg("--lower")
        .arg(&l2)
        .args(["--path", "a.txt"])
        .output()
        .unwrap();
    assert!(
        !swap_out.status.success(),
        "S13：cp -a 副本的 cow swap 必须拒绝，实际成功：{}",
        String::from_utf8_lossy(&swap_out.stdout)
    );
    assert_eq!(
        std::fs::read_to_string(mp1_canon.join("a.txt")).unwrap(),
        "from-l1\n",
        "原活挂载内容不能被副本篡改"
    );
    assert_eq!(
        aigit_readfs::read_lower(&layer1).unwrap(),
        Some(l1.canonicalize().unwrap())
    );

    // 副本执行 cow unmount 必须被拒绝，原活挂载必须继续存活。
    let um_out = readfs()
        .args(["cow", "unmount", "--layer"])
        .arg(&layer2)
        .output()
        .unwrap();
    assert!(
        !um_out.status.success(),
        "S13：cp -a 副本的 cow unmount 必须拒绝，实际成功：{}",
        String::from_utf8_lossy(&um_out.stdout)
    );
    assert!(mounted(&mp1_canon), "原活挂载绝不能被副本卸掉");
    assert!(
        guard.child.as_mut().unwrap().try_wait().unwrap().is_none(),
        "原守护进程绝不能被副本停掉"
    );

    // 用原层卸载必须正常成功。
    let real_um = readfs()
        .args(["cow", "unmount", "--layer"])
        .arg(&layer1)
        .output()
        .unwrap();
    assert!(
        real_um.status.success(),
        "原层应可正常卸载：{}",
        String::from_utf8_lossy(&real_um.stderr)
    );
    assert!(guard.child.take().unwrap().wait().unwrap().success());
    assert!(!mounted(&mp1_canon));
}

/// S14：`cow unmount` 遇打开写句柄与脏 `MAP_SHARED` mmap 占用时，默认报 `busy` 并列出占用者，
/// 保持挂载存活不丢数据；释放占用后正常严格卸载；显式 `--lazy` 可按需懒卸载并如实汇报。
#[test]
fn s14_cow_unmount_refuses_busy_mount_and_preserves_dirty_mmap() {
    if !fuse_or_skip("s14_cow_unmount_refuses_busy_mount_and_preserves_dirty_mmap") {
        return;
    }
    let lab = Scratch::new("s14-busy-umount");
    let repo = init_cow_repo(&lab);
    lab.write("repo/f_rw.txt", "init-rw\n");
    lab.write("repo/f_mmap.txt", &"A".repeat(4096));
    git(&lab, &repo, &["add", "-A"]);
    git(&lab, &repo, &["commit", "-q", "-m", "add files"]);
    let mut cleanup = MountCleanup {
        layers: vec![],
        root: lab.root.clone(),
    };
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
    assert_ne!(ptr, libc::MAP_FAILED, "mmap 失败");
    let dirty_marker = b"DIRTY-MMAP-S14-PRESERVED";
    // SAFETY: ptr 指向有效的 4096 字节可写映射。
    unsafe {
        std::ptr::copy_nonoverlapping(dirty_marker.as_ptr(), ptr.cast::<u8>(), dirty_marker.len());
    }

    // 占用存在时默认卸载必须报 busy 且保持挂载与守护进程存活。
    let mut um_cmd = readfs();
    um_cmd
        .current_dir(&repo)
        .args(["cow", "unmount"])
        .arg(&w2.path);
    let um_out = env(&lab, &mut um_cmd).output().unwrap();
    let um_json = json(&um_out);
    assert!(
        !um_out.status.success(),
        "S14：占用存在时默认 cow unmount 必须失败报 busy：{um_json}"
    );
    assert_eq!(
        um_out.status.code(),
        Some(125),
        "busy 退出码应为 125：{um_json}"
    );
    assert_eq!(um_json["ok"], false, "{um_json}");
    assert_eq!(um_json["error"], "busy", "S14：应明确报 busy：{um_json}");
    let holders = um_json["data"]["holders"].as_array();
    assert!(
        holders.is_some_and(|h| !h.is_empty()),
        "S14：busy 响应应列出占用者 data.holders：{um_json}"
    );
    assert!(mounted(&w2.path), "S14：报 busy 后挂载点必须保持存活");

    // 脏 mmap 落盘与打开句柄续写必须完好落到层树中，绝不能 EIO 丢数据。
    // SAFETY: ptr 仍然有效。
    unsafe {
        assert_eq!(libc::msync(ptr, page_len, libc::MS_SYNC), 0, "msync 失败");
        assert_eq!(libc::munmap(ptr, page_len), 0, "munmap 失败");
    }
    drop(mmap_file);
    rw.seek(SeekFrom::End(0)).unwrap();
    rw.write_all(b"appended-after-refused-unmount\n").unwrap();
    rw.sync_all().unwrap();
    drop(rw);

    // 占用全释放后，默认严格卸载应成功（lazy_unmount: false）。
    let mut ok_cmd = readfs();
    ok_cmd
        .current_dir(&repo)
        .args(["cow", "unmount"])
        .arg(&w2.path);
    let ok_out = env(&lab, &mut ok_cmd).output().unwrap();
    let ok_json = json(&ok_out);
    assert!(ok_out.status.success(), "释放占用后应正常卸载：{ok_json}");
    assert_eq!(ok_json["unmounted"], true, "{ok_json}");
    assert_eq!(ok_json["lazy_unmount"], false, "{ok_json}");
    assert!(!mounted(&w2.path));

    let persisted_mmap = std::fs::read(w2.layer.join("tree/f_mmap.txt")).unwrap();
    assert!(
        persisted_mmap.starts_with(dirty_marker),
        "S14：脏 mmap 内容丢失"
    );
    let persisted_rw = std::fs::read_to_string(w2.layer.join("tree/f_rw.txt")).unwrap();
    assert!(
        persisted_rw.contains("appended-after-refused-unmount"),
        "S14：打开句柄写入内容丢失：{persisted_rw:?}"
    );

    // 显式 `--lazy`：有占用时按用户要求执行懒卸载并如实汇报 `lazy_unmount: true`。
    let w3 = cow_connect(&lab, &repo, &lab.path("w3"), &mut cleanup);
    let held_fd = std::fs::File::open(w3.path.join("f_rw.txt")).unwrap();
    let mut lazy_cmd = readfs();
    lazy_cmd
        .current_dir(&repo)
        .args(["cow", "unmount", "--lazy"])
        .arg(&w3.path);
    let lazy_out = env(&lab, &mut lazy_cmd).output().unwrap();
    let lazy_json = json(&lazy_out);
    drop(held_fd);
    assert!(lazy_out.status.success(), "S14 --lazy 应成功：{lazy_json}");
    assert_eq!(lazy_json["unmounted"], true, "{lazy_json}");
    assert_eq!(lazy_json["lazy_unmount"], true, "{lazy_json}");
    assert!(!mounted(&w3.path));
}

/// S15：并发 `clean --mountpoint` 与重挂同一显式挂载点之间不能出现 TOCTOU 窗口误卸新活挂载。
#[test]
fn s15_concurrent_clean_cannot_unmount_freshly_remounted_explicit_mount() {
    if !fuse_or_skip("s15_concurrent_clean_cannot_unmount_freshly_remounted_explicit_mount") {
        return;
    }
    let lab = Scratch::new("s15-clean-race");
    lab.write("lower/a.txt", "alive\n");
    let lower = lab.path("lower");
    let layer = lab.path("layer");
    let mp = lab.path("mp");

    let (mut first, _) = spawn_cow_mount(&lower, &layer, &mp);
    let mp_canon = first.mp.clone();
    let mut child = first.child.take().unwrap();
    child.kill().unwrap();
    child.wait().unwrap();
    aigit_plugin_kit::testing::wait_until("dead mount", Duration::from_secs(5), || {
        std::fs::read_dir(&mp_canon).is_err()
    });

    let pause_dir = lab.path("pause-s15");
    struct PauseGuard {
        go: std::path::PathBuf,
    }
    impl Drop for PauseGuard {
        fn drop(&mut self) {
            let _ = std::fs::write(&self.go, "go\n");
        }
    }
    let _pause_guard = PauseGuard {
        go: pause_dir.join("go"),
    };
    let clean_child = readfs()
        .args(["clean", "--mountpoint"])
        .arg(&mp_canon)
        .env(
            "AIGIT_READFS_TEST_PAUSE",
            format!("clean_before_force_unmount:{}", pause_dir.display()),
        )
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();

    aigit_plugin_kit::testing::wait_until(
        "clean reached pause point",
        Duration::from_secs(10),
        || pause_dir.join("reached").exists(),
    );

    let (l_c, lay_c, mp_c) = (lower.clone(), layer.clone(), mp_canon.clone());
    let remount_handle = std::thread::spawn(move || spawn_cow_mount(&l_c, &lay_c, &mp_c));
    std::thread::sleep(Duration::from_millis(250));
    std::fs::write(pause_dir.join("go"), "go\n").unwrap();

    let clean_out = clean_child.wait_with_output().unwrap();
    assert!(
        clean_out.status.success(),
        "clean 失败：{}",
        String::from_utf8_lossy(&clean_out.stderr)
    );
    let (guard2, _ready2) = remount_handle.join().unwrap();

    assert!(
        mounted(&mp_canon),
        "S15：新重挂的活挂载被并发 clean 误卸掉了！"
    );
    assert_eq!(
        std::fs::read_to_string(mp_canon.join("a.txt")).unwrap(),
        "alive\n",
        "S15：新重挂的活挂载应完全可读"
    );
    drop(guard2);
    assert!(!mounted(&mp_canon));
}

/// S16：控制套接字连不上、但挂载仍活着时，`cow unmount` 绝不能返回 `ok: true, unmounted: false`。
#[test]
fn s16_cow_unmount_errors_when_control_missing_and_mount_still_alive() {
    if !fuse_or_skip("s16_cow_unmount_errors_when_control_missing_and_mount_still_alive") {
        return;
    }
    let lab = Scratch::new("s16-no-lie");
    let repo = init_cow_repo(&lab);
    let mut cleanup = MountCleanup {
        layers: vec![],
        root: lab.root.clone(),
    };
    let w2 = cow_connect(&lab, &repo, &lab.path("w2"), &mut cleanup);

    let _ = std::fs::remove_file(w2.layer.join("control"));
    let _ = std::fs::remove_file(w2.layer.join("run/ctl"));

    let mut um_cmd = readfs();
    um_cmd
        .current_dir(&repo)
        .args(["cow", "unmount"])
        .arg(&w2.path);
    let out = env(&lab, &mut um_cmd).output().unwrap();
    let said = json(&out);

    let pid_s = w2.pid.to_string();
    let _ = Command::new("kill").args(["-TERM", &pid_s]).status();
    let deadline = Instant::now() + Duration::from_secs(3);
    while mounted(&w2.path) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(30));
    }
    if mounted(&w2.path) {
        let _ = Command::new("kill").args(["-9", &pid_s]).status();
        std::thread::sleep(Duration::from_millis(100));
        let _ = aigit_readfs::clean_mountpoint(&w2.path);
    }

    assert!(
        !out.status.success(),
        "S16：挂载仍活而控制套接字不可达时绝不能退出码 0：{said}"
    );
    assert_eq!(said["ok"], false, "S16：{said}");
    assert_eq!(said["error"], "unmount", "S16：{said}");
}
