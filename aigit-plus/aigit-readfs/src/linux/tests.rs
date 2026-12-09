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
