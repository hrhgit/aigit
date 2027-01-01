#[cfg(unix)]
use aigit_plugin_kit::fsutil::{
    self, DirMap, dir_key, lexical, normalize_path, remove_file_with_retry, rename_with_retry,
    same_dir,
};
use aigit_plugin_kit::platform;
#[cfg(unix)]
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::RwLock;
use std::sync::atomic::{AtomicU64, Ordering};
#[cfg(unix)]
use std::time::{Duration, Instant};

/// 防止同进程其它测试在 `fork()`–`execve()` 窗口内继承临时 `UnixListener` 句柄。
static FORK_LOCK: RwLock<()> = RwLock::new(());

fn temp_root(tag: &str) -> PathBuf {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let dir = std::env::temp_dir().join(format!(
        "aigit-kit-platform-{tag}-{}-{}",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn normalize_windows_verbatim_strips_prefixes_and_normalizes_slashes() {
    assert_eq!(
        platform::normalize_windows_verbatim(r"\\?\C:\Users\me\repo"),
        "C:/Users/me/repo"
    );
    assert_eq!(
        platform::normalize_windows_verbatim(r"\\?\UNC\server\share\repo"),
        "//server/share/repo"
    );
    assert_eq!(
        platform::normalize_windows_verbatim("/home/me/repo"),
        "/home/me/repo"
    );
}

#[test]
fn on_path_checks_executable_bit_and_set_executable_preserves_existing_bits() {
    let root = temp_root("exec");
    let non_exec = root.join("tool-a");
    fs::write(&non_exec, "#!/bin/sh\necho ok\n").unwrap();

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;

        fs::set_permissions(&non_exec, fs::Permissions::from_mode(0o640)).unwrap();
        let path_var = OsString::from(root.as_os_str());
        assert_eq!(
            platform::on_path_in("tool-a", &path_var),
            None,
            "Unix 上非可执行文件不得被 on_path 当作可执行程序"
        );

        platform::set_executable(&non_exec).unwrap();
        let mode = fs::metadata(&non_exec).unwrap().permissions().mode() & 0o777;
        assert_eq!(
            mode, 0o751,
            "set_executable 应在原权限 0640 上加 0111 得 0751，不写死 0755"
        );
        assert_eq!(
            platform::on_path_in("tool-a", &path_var).as_deref(),
            Some(non_exec.as_path())
        );

        // 只给 0600 设可执行后保留隐私（不把读权限放给 group/other）。
        let priv_script = root.join("priv-tool");
        fs::write(&priv_script, "#!/bin/sh\n").unwrap();
        fs::set_permissions(&priv_script, fs::Permissions::from_mode(0o600)).unwrap();
        platform::set_executable(&priv_script).unwrap();
        let priv_mode = fs::metadata(&priv_script).unwrap().permissions().mode() & 0o777;
        assert_eq!(priv_mode, 0o711);
    }

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn process_lifecycle_uses_syscalls_and_guards_pid_zero() {
    assert!(!platform::is_process_alive(0));
    assert!(!platform::terminate_pid(0));
    assert!(!platform::kill_pid(0));
    assert!(platform::is_process_alive(std::process::id()));

    let (prog, args) = platform::sleep_command(30);
    let mut child = {
        let _fork = FORK_LOCK.read().unwrap();
        Command::new(prog).args(args).spawn().unwrap()
    };
    let pid = child.id();
    assert!(platform::is_process_alive(pid));
    assert!(platform::kill_pid(pid));
    let _ = child.wait();
    assert!(!platform::is_process_alive(pid));
}

#[cfg(unix)]
#[test]
fn local_socket_sends_and_times_out_without_detached_thread() {
    use std::io::Read;
    use std::os::unix::net::UnixListener;

    let sockets = tempfile::tempdir_in(aigit_test_kit::socket_temp_root()).unwrap();
    let root = sockets.path();
    let sock_path = root.join("wake.sock");
    let listener = UnixListener::bind(&sock_path).unwrap();
    assert!(platform::local_socket_connectable(
        &sock_path,
        Duration::from_millis(200)
    ));

    let reader = std::thread::spawn(move || {
        // 消费上面 local_socket_connectable 的探测连接。
        let _ = listener.accept().unwrap();
        let (mut stream, _) = listener.accept().unwrap();
        let mut buf = String::new();
        stream.read_to_string(&mut buf).unwrap();
        buf
    });

    platform::send_local_socket(&sock_path, b"ring\n", Duration::from_millis(500)).unwrap();
    assert_eq!(reader.join().unwrap(), "ring\n");

    // 无人监听的残留套接字路径应快速失败而不是阻塞；创建和关闭期间禁掉同进程并发 fork，
    // 避免子进程在 execve 前短暂继承监听句柄。
    let dead_sock = root.join("dead.sock");
    {
        let _no_fork = FORK_LOCK.write().unwrap();
        let dead_listener = UnixListener::bind(&dead_sock).unwrap();
        drop(dead_listener);
    }
    let t0 = Instant::now();
    assert!(!platform::local_socket_connectable(
        &dead_sock,
        Duration::from_secs(5)
    ));
    assert!(t0.elapsed() < Duration::from_secs(2));

    // 超长路径报错而不崩溃。
    let too_long = root.join("a".repeat(200));
    let err = platform::send_local_socket(&too_long, b"x", Duration::from_millis(50)).unwrap_err();
    assert_eq!(err.kind(), std::io::ErrorKind::InvalidInput);
}

#[cfg(unix)]
#[test]
fn unix_permission_denied_does_not_sleep_in_sharing_retry() {
    use std::os::unix::fs::PermissionsExt;

    let root = temp_root("noperm");
    let locked_dir = root.join("ro");
    fs::create_dir_all(&locked_dir).unwrap();
    let target = locked_dir.join("file.txt");
    let src = root.join("src.txt");
    fs::write(&target, b"keep").unwrap();
    fs::write(&src, b"new").unwrap();
    fs::set_permissions(&locked_dir, fs::Permissions::from_mode(0o555)).unwrap();

    // 若当前以 root 运行（可绕过 0555），跳过权限拒绝耗时检查。
    let can_fail = fs::remove_file(&target).is_err();
    if can_fail {
        let t0 = Instant::now();
        let err = remove_file_with_retry(&target).unwrap_err();
        let elapsed = t0.elapsed();
        assert_eq!(err.kind(), std::io::ErrorKind::PermissionDenied);
        assert!(
            elapsed < Duration::from_millis(50),
            "Unix PermissionDenied 不应退避空睡：{elapsed:?}"
        );

        let t1 = Instant::now();
        let err2 = rename_with_retry(&src, &target).unwrap_err();
        let elapsed2 = t1.elapsed();
        assert_eq!(err2.kind(), std::io::ErrorKind::PermissionDenied);
        assert!(
            elapsed2 < Duration::from_millis(50),
            "Unix rename PermissionDenied 不应退避空睡：{elapsed2:?}"
        );
    }

    // 显式通过 retry_on_sharing_violation 验证 Unix 上 PermissionDenied 仅执行 1 次。
    let mut attempts = 0usize;
    let res: std::io::Result<()> = fsutil::retry_on_sharing_violation(|| {
        attempts += 1;
        Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "eacces",
        ))
    });
    assert!(res.is_err());
    assert_eq!(attempts, 1, "Unix PermissionDenied 只应尝试 1 次");

    let _ = fs::set_permissions(&locked_dir, fs::Permissions::from_mode(0o755));
    let _ = fs::remove_dir_all(&root);
}

#[cfg(unix)]
#[test]
fn same_dir_and_normalize_path_handle_symlink_with_parent_dir() {
    let root = temp_root("symdotdot");
    let target_parent = root.join("deep").join("nested");
    let target = target_parent.join("real");
    fs::create_dir_all(&target).unwrap();
    let link = root.join("link");
    std::os::unix::fs::symlink(&target, &link).unwrap();

    let via_link_parent = link.join("..");
    // 纯词法会把 `root/link/..` 折叠成 `root`，但真实路径是 `root/deep/nested`。
    assert_eq!(lexical(&via_link_parent), root);
    assert!(
        !same_dir(&via_link_parent, &root),
        "symlink/.. 不得与链接所在父目录误判为同一目录"
    );
    assert!(
        same_dir(&via_link_parent, &target_parent),
        "symlink/.. 应与软链目标的父目录判为同一目录"
    );
    assert_eq!(
        normalize_path(&via_link_parent),
        target_parent.canonicalize().unwrap()
    );
    // 不存在的子路径穿过 symlink/.. 也应沿真实目标父目录展开。
    assert_eq!(
        normalize_path(&via_link_parent.join("future.rs")),
        target_parent.canonicalize().unwrap().join("future.rs")
    );
    assert!(same_dir(
        &via_link_parent.join("future"),
        &target_parent.join("future")
    ));
    assert!(!same_dir(
        &via_link_parent.join("future"),
        &root.join("future")
    ));

    let _ = fs::remove_dir_all(&root);
}

#[cfg(unix)]
#[test]
fn dir_map_and_same_dir_overwrite_symlink_aliases_and_match_deleted_dirs() {
    let root = temp_root("dirmap-unified");
    let real = root.join("real");
    fs::create_dir_all(&real).unwrap();
    let link = root.join("link");
    std::os::unix::fs::symlink(&real, &link).unwrap();
    assert_eq!(dir_key(&link), dir_key(&real));

    // 1. Register via symlink then real path: both lookup paths return the newer value.
    let mut map1 = DirMap::new();
    map1.insert(&link, "first");
    map1.insert(&real, "second");
    assert_eq!(map1.get(&link), Some(&"second"));
    assert_eq!(map1.get(&real), Some(&"second"));
    assert_eq!(map1.get(&real.join(".")), Some(&"second"));

    // Reverse order: register via real path then symlink: both lookup paths return the newer value.
    let mut map2 = DirMap::new();
    map2.insert(&real, "first");
    map2.insert(&link, "second");
    assert_eq!(map2.get(&real), Some(&"second"));
    assert_eq!(map2.get(&link), Some(&"second"));
    assert_eq!(map2.get(&link.join(".")), Some(&"second"));

    // 2. Deleted directory: `same_dir` and `DirMap` agree via normalized path / live parent symlink.
    let parent_link = root.join("parent-link");
    let box_dir = root.join("box");
    let gone = box_dir.join("gone-wt");
    fs::create_dir_all(&gone).unwrap();
    std::os::unix::fs::symlink(&box_dir, &parent_link).unwrap();
    let gone_via_parent_link = parent_link.join("gone-wt");
    let gone_dot = gone.join(".");

    let mut live_then_deleted = DirMap::new();
    live_then_deleted.insert(&gone, "was-live");
    fs::remove_dir_all(&gone).unwrap();

    assert!(same_dir(&gone, &gone_dot));
    assert!(same_dir(&gone, &gone_via_parent_link));
    assert_eq!(live_then_deleted.get(&gone), Some(&"was-live"));
    assert_eq!(live_then_deleted.get(&gone_dot), Some(&"was-live"));
    assert_eq!(
        live_then_deleted.get(&gone_via_parent_link),
        Some(&"was-live")
    );

    let mut inserted_deleted = DirMap::new();
    inserted_deleted.insert(&gone, "already-gone");
    assert_eq!(inserted_deleted.get(&gone_dot), Some(&"already-gone"));
    assert_eq!(
        inserted_deleted.get(&gone_via_parent_link),
        Some(&"already-gone")
    );

    // Dangling symlink (target deleted): `same_dir` and `DirMap` both distinguish it from target.
    fs::remove_dir_all(&real).unwrap();
    assert!(!same_dir(&real, &link));
    let mut after_rm = DirMap::new();
    after_rm.insert(&real, "gone-real");
    assert_eq!(after_rm.get(&link), None);

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn resolve_program_locates_git() {
    let git = platform::git_program();
    let resolved = platform::resolve_program(git);
    assert!(
        resolved.as_deref().is_some_and(Path::is_file),
        "应能定位 git 可执行文件：{git:?} -> {resolved:?}"
    );
}

#[test]
fn process_group_child_kill_tree_terminates_grandchild() {
    let root = temp_root("pgroup");
    let pid_file = root.join("grandchild.pid");
    let Some((prog, args)) = platform::grandchild_sleep_command(&pid_file, 30) else {
        let _ = fs::remove_dir_all(&root);
        return;
    };
    let mut cmd = Command::new(prog);
    cmd.args(args);
    let mut child = {
        let _fork = FORK_LOCK.read().unwrap();
        platform::ProcessGroupChild::spawn(&mut cmd).unwrap()
    };
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    let pid: u32 = loop {
        if let Ok(text) = fs::read_to_string(&pid_file)
            && let Ok(pid) = text.trim().parse::<u32>()
        {
            break pid;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "timed out waiting for grandchild pid file"
        );
        std::thread::sleep(std::time::Duration::from_millis(10));
    };
    assert!(platform::is_process_alive(pid));
    child.kill_tree().unwrap();
    let dead_deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    while platform::is_process_alive(pid) && std::time::Instant::now() < dead_deadline {
        std::thread::sleep(std::time::Duration::from_millis(15));
    }
    let alive = platform::is_process_alive(pid);
    if alive {
        let _ = platform::kill_pid(pid);
    }
    let _ = fs::remove_dir_all(&root);
    assert!(!alive, "kill_tree must terminate grandchild pid {pid}");
}

#[test]
fn on_path_skips_relative_path_entries() {
    let root = temp_root("rel-path");
    let cwd = std::env::current_dir().unwrap();
    let abs_tool = root.join("abs-tool");
    fs::write(&abs_tool, "#!/bin/sh\necho ok\n").unwrap();
    platform::set_executable(&abs_tool).unwrap();

    let depth = cwd
        .components()
        .filter(|c| matches!(c, std::path::Component::Normal(_)))
        .count();
    let mut rel_to_root = PathBuf::new();
    for _ in 0..depth {
        rel_to_root.push("..");
    }
    for comp in root.components() {
        if let std::path::Component::Normal(s) = comp {
            rel_to_root.push(s);
        }
    }
    if rel_to_root.join("abs-tool").is_file() {
        assert!(!rel_to_root.is_absolute());
        let only_rel = std::env::join_paths([&rel_to_root]).unwrap();
        assert_eq!(
            platform::on_path_in("abs-tool", &only_rel),
            None,
            "on_path_in 不应命中 PATH 里的相对目录"
        );
        let rel_then_abs = std::env::join_paths([&rel_to_root, &root]).unwrap();
        assert_eq!(
            platform::on_path_in("abs-tool", &rel_then_abs).as_deref(),
            Some(abs_tool.as_path())
        );
    }

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn hostname_and_shell_command_work() {
    let host = platform::hostname().expect("hostname should return non-empty value");
    assert!(!host.trim().is_empty());
    assert!(!host.contains(['\n', '\r', '\0']));

    let plain = {
        let _fork = FORK_LOCK.read().unwrap();
        platform::shell_command("printf '%s' ok", &[])
            .output()
            .unwrap()
    };
    assert!(plain.status.success());
    assert_eq!(String::from_utf8_lossy(&plain.stdout), "ok");

    let with_args = {
        let _fork = FORK_LOCK.read().unwrap();
        platform::shell_command("printf '%s:%s'", &["a b", "c"])
            .output()
            .unwrap()
    };
    assert!(with_args.status.success());
    assert_eq!(String::from_utf8_lossy(&with_args.stdout), "a b:c");
}

#[test]
fn disk_entries_match_individual_metadata_across_batches() {
    use std::collections::BTreeMap;
    let root = temp_root("disk-entries");
    let dir = root.join("目录");
    fs::create_dir(&dir).unwrap();
    let file = dir.join("item");
    fs::write(&file, vec![3; 8193]).unwrap();
    fs::hard_link(&file, root.join("twin")).unwrap();
    let sparse = fs::File::create(root.join("sparse")).unwrap();
    sparse.set_len(16 * 1024 * 1024).unwrap();
    drop(sparse);
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&file, root.join("link")).unwrap();
        std::os::unix::fs::symlink("missing", root.join("dangling")).unwrap();
    }
    // Even a single directory can take several bulk reads. A second pass
    // through the same reader must see a rewrite inside an existing file.
    for n in 0..800 {
        fs::write(root.join(format!("empty-{n:04}")), []).unwrap();
    }
    let mut reader = platform::DiskReader::default();
    for path in [&root, &dir, &root, &dir] {
        let expected: BTreeMap<_, _> = fs::read_dir(path)
            .unwrap()
            .map(|entry| {
                let entry = entry.unwrap();
                let meta = fs::symlink_metadata(entry.path()).unwrap();
                (entry.file_name(), platform::DiskMetadata::from(&meta))
            })
            .collect();
        let mut observed = reader
            .fold_usage(path, |entries: &mut Vec<_>, dir, info| {
                entries.push((dir, info))
            })
            .unwrap();
        let mut usage: Vec<_> = expected
            .iter()
            .map(|(name, meta)| (meta.is_dir().then(|| name.clone()), meta.disk))
            .collect();
        for entries in [&mut observed, &mut usage] {
            entries.sort_by_key(|(dir, info)| {
                (dir.clone(), info.hardlink, info.fs_id, info.disk_bytes)
            });
        }
        assert_eq!(observed, usage);
        let mut reported = reader
            .fold_metadata(path, |entries: &mut Vec<_>, name, meta| {
                entries.push((name, meta));
            })
            .unwrap();
        let mut want: Vec<_> = expected
            .iter()
            .map(|(name, meta)| {
                let named = meta.is_dir() || meta.kind == platform::EntryType::Symlink;
                (named.then(|| name.clone()), *meta)
            })
            .collect();
        for entries in [&mut reported, &mut want] {
            entries.sort_by_key(|(name, meta)| {
                (name.clone(), meta.disk.hardlink, meta.modified, meta.len)
            });
        }
        assert_eq!(reported, want);
        let mut sorted = reader.read_sorted(path).unwrap();
        for (name, meta) in expected {
            let entry = sorted.next().unwrap().unwrap();
            assert_eq!(entry.name, name);
            assert_eq!(entry.metadata.unwrap(), meta, "{name:?}");
        }
        assert!(sorted.next().is_none());
        if path == &dir {
            fs::write(&file, b"new").unwrap();
        }
    }
    fs::remove_dir_all(&root).unwrap();
    let strict = reader.fold_metadata(&root, |_: &mut (), _, _| {});
    assert_eq!(strict.unwrap_err().kind(), std::io::ErrorKind::NotFound);
    reader.fold_usage(&root, |_: &mut (), _, _| {}).unwrap();
}

#[test]
fn fs_space_and_file_disk_info_report_usage_and_hardlinks() {
    let root = temp_root("space");
    let sp = platform::fs_space(&root).expect("fs_space on temp dir");
    assert!(sp.total > 0, "total should be > 0: {sp:?}");
    assert!(sp.free <= sp.total, "free <= total: {sp:?}");

    let f1 = root.join("data.bin");
    let f2 = root.join("data-link.bin");
    fs::write(&f1, vec![b'x'; 8192]).unwrap();
    fs::hard_link(&f1, &f2).unwrap();

    let m1 = fs::symlink_metadata(&f1).unwrap();
    let m2 = fs::symlink_metadata(&f2).unwrap();
    let info1 = platform::file_disk_info(&m1);
    let info2 = platform::file_disk_info(&m2);
    assert!(info1.disk_bytes >= 8192, "info1={info1:?}");
    assert!(info2.disk_bytes >= 8192, "info2={info2:?}");

    #[cfg(unix)]
    {
        let (dev1, ino1, nlink1) = info1.hardlink.expect("unix hardlink");
        let (dev2, ino2, nlink2) = info2.hardlink.expect("unix hardlink");
        assert_eq!((dev1, ino1), (dev2, ino2));
        assert_eq!(nlink1, 2);
        assert_eq!(nlink2, 2);
        assert_eq!(info1.fs_id, Some(sp.fs_id));
    }

    let _ = fs::remove_dir_all(&root);
}
