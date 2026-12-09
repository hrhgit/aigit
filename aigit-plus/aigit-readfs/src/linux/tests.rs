use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

fn rename_exchange(a: &Path, b: &Path) -> std::io::Result<()> {
    let a = std::ffi::CString::new(a.as_os_str().as_bytes()).unwrap();
    let b = std::ffi::CString::new(b.as_os_str().as_bytes()).unwrap();
    // SAFETY: 两个路径都是以 0 结尾的有效 C 字符串。
    let rc = unsafe {
        libc::renameat2(
            libc::AT_FDCWD,
            a.as_ptr(),
            libc::AT_FDCWD,
            b.as_ptr(),
            libc::RENAME_EXCHANGE,
        )
    };
    if rc == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

#[test]
fn concurrent_rename_exchange_over_fuse() {
    use std::sync::Barrier;
    use std::sync::atomic::{AtomicBool, Ordering};

    if let Err(e) = crate::check() {
        eprintln!("跳过 concurrent_rename_exchange_over_fuse：{}", e.message);
        return;
    }
    struct TempDir(PathBuf);
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    let dir = TempDir(
        std::env::temp_dir().join(format!("aigit-readfs-p0-exchange-{}", std::process::id())),
    );
    let _ = std::fs::remove_dir_all(&dir.0);
    for (rel, body) in [
        ("c1/a", "C1_A"),
        ("c1/b", "C1_B"),
        ("c2/c", "C2_C"),
        ("c2/d", "C2_D"),
        ("d1/f1", "F1"),
        ("d2/f2", "F2"),
        ("same.txt", "SAME"),
    ] {
        let p = dir.0.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(&p, body).unwrap();
    }

    let mount = crate::Mount::new(&dir.0).unwrap();
    let mp = mount.mountpoint().to_path_buf();
    let read = |rel: &str| std::fs::read_to_string(mp.join(rel)).unwrap();

    // 同路径改名不该把节点从编号表里解绑；带子文件的目录对调后子路径跟着换。
    assert_eq!(read("same.txt"), "SAME");
    std::fs::rename(mp.join("same.txt"), mp.join("same.txt")).unwrap();
    assert_eq!(read("same.txt"), "SAME");
    assert_eq!((read("d1/f1"), read("d2/f2")), ("F1".into(), "F2".into()));
    rename_exchange(&mp.join("d1"), &mp.join("d2")).unwrap();
    assert_eq!((read("d1/f2"), read("d2/f1")), ("F2".into(), "F1".into()));

    // 多线程并发跨目录 RENAME_EXCHANGE + 并发读：绝不串目录、不报 ENOENT/EIO。
    let start = Arc::new(Barrier::new(4));
    let done = Arc::new(AtomicBool::new(false));
    let spawn_ex = |a: &'static str, b: &'static str| {
        let (mp, start) = (mp.clone(), Arc::clone(&start));
        std::thread::spawn(move || {
            start.wait();
            for _ in 0..1000 {
                rename_exchange(&mp.join(a), &mp.join(b)).unwrap();
            }
        })
    };
    let spawn_rd = |paths: [&'static str; 2], ok: [&'static str; 2]| {
        let (mp, start, done) = (mp.clone(), Arc::clone(&start), Arc::clone(&done));
        std::thread::spawn(move || {
            start.wait();
            while !done.load(Ordering::Relaxed) {
                for p in paths {
                    let s = std::fs::read_to_string(mp.join(p))
                        .unwrap_or_else(|e| panic!("read {p} failed: {e}"));
                    assert!(ok.contains(&s.as_str()), "cross-dir read on {p}: {s:?}");
                }
            }
        })
    };

    let ex1 = spawn_ex("c1/a", "c1/b");
    let ex2 = spawn_ex("c2/c", "c2/d");
    let rd1 = spawn_rd(["c1/a", "c1/b"], ["C1_A", "C1_B"]);
    let rd2 = spawn_rd(["c2/c", "c2/d"], ["C2_C", "C2_D"]);
    ex1.join().unwrap();
    ex2.join().unwrap();
    done.store(true, Ordering::Relaxed);
    rd1.join().unwrap();
    rd2.join().unwrap();
    mount.unmount().unwrap();
}

#[test]
fn classifies_hardlink_errors_accurately() {
    use std::io::ErrorKind;
    assert!(super::is_hardlink_benign_fallback(&std::io::Error::from(
        ErrorKind::NotFound
    )));
    assert!(super::is_hardlink_degraded(&std::io::Error::from(
        ErrorKind::Unsupported
    )));
    assert!(super::is_hardlink_degraded(&std::io::Error::from(
        ErrorKind::PermissionDenied
    )));
    assert!(super::is_hardlink_benign_fallback(
        &std::io::Error::from_raw_os_error(libc::EMLINK)
    ));
    assert!(super::is_hardlink_degraded(
        &std::io::Error::from_raw_os_error(libc::EXDEV)
    ));
    assert!(super::is_hardlink_degraded(
        &std::io::Error::from_raw_os_error(libc::EOPNOTSUPP)
    ));
    assert!(!super::is_hardlink_degraded(
        &std::io::Error::from_raw_os_error(libc::ENOSPC)
    ));
    assert!(!super::is_hardlink_benign_fallback(
        &std::io::Error::from_raw_os_error(libc::ENOSPC)
    ));
}

#[test]
fn unified_security_rejects_0500_and_world_writable_parent() {
    use std::os::unix::fs::PermissionsExt;
    use std::os::unix::net::UnixListener;

    let root = std::env::temp_dir().join(format!("aigit-readfs-sec-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();

    // 1. 0500 目录：create_private_dir 与 verify_socket_safe 均拒绝。
    let d500 = root.join("d500");
    std::fs::create_dir_all(&d500).unwrap();
    let sock500 = d500.join("ctl");
    let _l1 = UnixListener::bind(&sock500).unwrap();
    std::fs::set_permissions(&d500, std::fs::Permissions::from_mode(0o500)).unwrap();
    assert!(super::security::create_private_dir(&d500).is_err());
    assert!(super::security::verify_socket_safe(&sock500).is_err());
    std::fs::set_permissions(&d500, std::fs::Permissions::from_mode(0o700)).unwrap();

    // 2. 父目录 0777 无 sticky：create_private_dir、verify_socket_safe 均拒绝，remove_if_dead_socket 不删。
    let world = root.join("world");
    let child = world.join("priv");
    std::fs::create_dir_all(&child).unwrap();
    std::fs::set_permissions(&child, std::fs::Permissions::from_mode(0o700)).unwrap();
    let dead_sock = child.join("dead.ctl");
    let listener = UnixListener::bind(&dead_sock).unwrap();
    // SAFETY: 显式 shutdown 监听套接字，避免并行测试线程 `fork` 继承 fd 的极窄窗口让 `connect` 误连成功。
    unsafe {
        libc::shutdown(std::os::fd::AsRawFd::as_raw_fd(&listener), libc::SHUT_RDWR);
    }
    drop(listener);
    std::fs::set_permissions(&world, std::fs::Permissions::from_mode(0o777)).unwrap();
    assert!(super::security::create_private_dir(&child).is_err());
    assert!(super::security::verify_socket_safe(&dead_sock).is_err());
    super::cleanup_dead_socket_file(&dead_sock);
    assert!(
        dead_sock.exists(),
        "不安全父目录下的死套接字绝不能被连接或删除"
    );

    // 恢复父目录 0755 后，verify_socket_safe 通过且死套接字可被清理。
    std::fs::set_permissions(&world, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert!(matches!(
        super::security::verify_socket_safe(&dead_sock),
        Ok(true)
    ));
    super::cleanup_dead_socket_file(&dead_sock);
    assert!(!dead_sock.exists());

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn create_with_releases_cow_op_lock_before_opening_existing_fifo() {
    let root = std::env::temp_dir().join(format!("aigit-readfs-fifo-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let lower = root.join("lower");
    let layer = root.join("layer");
    std::fs::create_dir_all(&lower).unwrap();
    std::fs::write(lower.join("a.txt"), "a\n").unwrap();
    let layers = crate::layers::Layers::cow(&lower, &layer).unwrap();
    let fifo = layer.join(crate::layers::TREE).join("pipe");
    let c = std::ffi::CString::new(fifo.as_os_str().as_bytes()).unwrap();
    // SAFETY: `c` 是有效 C 字符串，建一个命名管道用于测试 `create_with` 放锁行为。
    assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o644) }, 0);

    let lock_was_free = layers
        .create_with(
            Path::new("pipe"),
            false,
            true,
            false,
            |e| e,
            |_p, existed, on_upper, _| {
                assert!(existed && on_upper);
                let cow = layers.cow.as_ref().unwrap();
                Ok(cow.op.try_write().is_ok())
            },
        )
        .unwrap();
    assert!(
        lock_was_free,
        "C8：FUSE_CREATE 打开已有 FIFO 前必须放开 cow.op 锁"
    );
    let _ = std::fs::remove_dir_all(&root);
}
