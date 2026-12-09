//! 库：挂载点放哪、边跑边拿记录、进程被杀后残留的挂载点能清掉。没有 FUSE 时跳过。

mod common;

use aigit_readfs::Mount;
use common::{Scratch, fuse_or_skip, mounted, readfs};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// 全局 `aigit-readfs clean` 跨 `$TMPDIR` 清理全部断连挂载（M1）；同二进制内并行测试串行跑 `clean`。
static CLEAN_LOCK: Mutex<()> = Mutex::new(());

#[test]
fn same_dir_same_mountpoint_and_parallel_mounts_get_their_own() {
    if !fuse_or_skip("same_dir_same_mountpoint_and_parallel_mounts_get_their_own") {
        return;
    }
    let lab = Scratch::new("slots");
    lab.write("f.txt", "f\n");
    let first = Mount::new(&lab.root).unwrap();
    let mp = first.mountpoint().to_path_buf();
    let second = Mount::new(&lab.root).unwrap();
    assert_ne!(second.mountpoint(), mp);
    assert_eq!(
        std::fs::read_to_string(second.mountpoint().join("f.txt")).unwrap(),
        "f\n"
    );
    // 边跑边拿：没卸载也看得到。
    assert!(second.record().read.contains("f.txt"));
    assert!(first.record().read.is_empty());
    drop(second);
    let done = first.unmount().unwrap();
    assert!(!done.lazy && done.record.read.is_empty());
    assert!(!mounted(&mp));
    // 再挂还是同一个地方：构建工具记的绝对路径不会变。
    let again = Mount::new(&lab.root).unwrap();
    assert_eq!(again.mountpoint(), mp);
}

#[test]
fn refuses_a_file_and_keeps_errors_visible() {
    if !fuse_or_skip("refuses_a_file_and_keeps_errors_visible") {
        return;
    }
    let lab = Scratch::new("notdir");
    lab.write("f.txt", "f\n");
    let err = Mount::new(lab.path("f.txt")).err().unwrap();
    assert_eq!(err.code, "io");
    let err = Mount::new(lab.path("missing")).err().unwrap();
    assert_eq!(err.code, "io");
}

/// `run` 被 SIGKILL 以后挂载点还挂着（残留）；下次起来（或 `clean`）把它卸掉。
#[test]
fn killed_mount_is_cleaned_next_time() {
    if !fuse_or_skip("killed_mount_is_cleaned_next_time") {
        return;
    }
    let lab = Scratch::new("kill");
    let src = lab.path("src");
    lab.write("src/a.txt", "a\n");
    let note = lab.path("mountpoint.txt");
    let pid = lab.path("pid.txt");
    let script = format!(
        "echo $$ > '{}'; echo \"$AIGIT_READFS_MOUNT\" > '{}'; exec sleep 30",
        pid.display(),
        note.display()
    );
    let mut child = readfs()
        .arg("run")
        .arg("--dir")
        .arg(&src)
        .args(["--", "sh", "-c", &script])
        .spawn()
        .unwrap();
    let start = Instant::now();
    let mp = loop {
        if let Ok(text) = std::fs::read_to_string(&note)
            && text.ends_with('\n')
        {
            break std::path::PathBuf::from(text.trim());
        }
        assert!(start.elapsed() < Duration::from_secs(20), "命令没起来");
        std::thread::sleep(Duration::from_millis(20));
    };
    assert!(mounted(&mp));
    let _clean_guard = CLEAN_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    child.kill().unwrap();
    child.wait().unwrap();
    // 挂着的进程死了，挂载点还在，只是断了。
    assert!(mounted(&mp), "进程被杀后挂载点应该还在");
    assert!(std::fs::read_dir(&mp).is_err());

    let out = readfs().arg("clean").output().unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(!mounted(&mp));
    drop(_clean_guard);
    let again = Mount::new(&src).unwrap();
    assert_eq!(again.mountpoint(), mp);
    assert_eq!(std::fs::read_to_string(mp.join("a.txt")).unwrap(), "a\n");
    // `sleep` 是孤儿，还拿着旧挂载点当当前目录；懒卸载不等它。
    let pid = std::fs::read_to_string(&pid).unwrap();
    let _ = std::process::Command::new("kill")
        .args(["-9", pid.trim()])
        .status();
}

/// 收到 `SIGTERM` 时，`aigit-readfs run` 应先转发信号给子进程再干净卸载，不留下残留挂载点。
#[test]
fn sigterm_unmounts_cleanly_without_dangling_mount() {
    if !fuse_or_skip("sigterm_unmounts_cleanly_without_dangling_mount") {
        return;
    }
    let lab = Scratch::new("sigterm");
    let src = lab.path("src");
    lab.write("src/a.txt", "a\n");
    let note = lab.path("mountpoint.txt");
    let script = format!(
        "echo \"$AIGIT_READFS_MOUNT\" > '{}'; exec sleep 30",
        note.display()
    );
    let mut child = readfs()
        .arg("run")
        .arg("--dir")
        .arg(&src)
        .args(["--", "sh", "-c", &script])
        .spawn()
        .unwrap();
    let start = Instant::now();
    let mp = loop {
        if let Ok(text) = std::fs::read_to_string(&note)
            && text.ends_with('\n')
        {
            break std::path::PathBuf::from(text.trim());
        }
        assert!(start.elapsed() < Duration::from_secs(20), "命令没起来");
        std::thread::sleep(Duration::from_millis(20));
    };
    assert!(mounted(&mp));
    let _ = std::process::Command::new("kill")
        .args(["-TERM", &child.id().to_string()])
        .status();
    let status = child.wait().unwrap();
    assert_eq!(status.code(), Some(143), "应返回 128+SIGTERM：{status:?}");
    assert!(!mounted(&mp), "SIGTERM 后必须干净卸载，不应残留挂载点");
}

/// `$TMPDIR` 含符号链接时，`base_dir()` 必须规范化，使挂载点与 `/proc/self/mountinfo` 对得上，
/// 进程被强杀后 `clean` 能识别并卸掉残留挂载点。
#[cfg(unix)]
#[test]
fn symlinked_tmpdir_cleans_stale_mounts() {
    if !fuse_or_skip("symlinked_tmpdir_cleans_stale_mounts") {
        return;
    }
    let lab = Scratch::new("symtmp");
    let src = lab.path("src");
    lab.write("src/a.txt", "a\n");
    let real_tmp = lab.path("real-tmp");
    std::fs::create_dir_all(&real_tmp).unwrap();
    let link_tmp = lab.path("link-tmp");
    std::os::unix::fs::symlink(&real_tmp, &link_tmp).unwrap();
    let canon_tmp = std::fs::canonicalize(&real_tmp).unwrap();

    let note = lab.path("mountpoint.txt");
    let pid = lab.path("pid.txt");
    let script = format!(
        "echo $$ > '{}'; echo \"$AIGIT_READFS_MOUNT\" > '{}'; exec sleep 30",
        pid.display(),
        note.display()
    );
    let mut child = readfs()
        .env("TMPDIR", &link_tmp)
        .arg("run")
        .arg("--dir")
        .arg(&src)
        .args(["--", "sh", "-c", &script])
        .spawn()
        .unwrap();
    let start = Instant::now();
    let mp = loop {
        if let Ok(text) = std::fs::read_to_string(&note)
            && text.ends_with('\n')
        {
            break std::path::PathBuf::from(text.trim());
        }
        assert!(start.elapsed() < Duration::from_secs(20), "命令没起来");
        std::thread::sleep(Duration::from_millis(20));
    };
    assert!(
        mp.starts_with(&canon_tmp),
        "挂载点应落在规范路径 {} 下，实际为 {}",
        canon_tmp.display(),
        mp.display()
    );
    assert!(mounted(&mp));
    let _clean_guard = CLEAN_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    child.kill().unwrap();
    child.wait().unwrap();
    assert!(mounted(&mp));

    let out = readfs()
        .env("TMPDIR", &link_tmp)
        .arg("clean")
        .output()
        .unwrap();
    drop(_clean_guard);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let json: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let cleaned = json["cleaned"].as_array().unwrap();
    assert!(
        cleaned
            .iter()
            .any(|v| v.as_str() == Some(mp.to_str().unwrap())),
        "符号链接 TMPDIR 下的残留挂载点必须被 clean 卸掉：{json}"
    );
    assert!(!mounted(&mp));

    if let Ok(pid) = std::fs::read_to_string(&pid) {
        let _ = std::process::Command::new("kill")
            .args(["-9", pid.trim()])
            .status();
    }
}
