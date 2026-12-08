//! 本插件里唯一允许写操作系统专有调用的文件。

use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// 创建一个只有当前用户能读写的文件（Unix 上权限 0600），已存在时清空重写。
pub fn create_private_file(path: &Path) -> io::Result<File> {
    imp::create_private_file(path)
}

/// 当前用户的家目录（优先读 `HOME`，方便测试指向临时目录）。
pub fn home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .filter(|v| !v.is_empty())
        .or_else(imp::fallback_home)
        .map(PathBuf::from)
}

/// 连接本机 Unix 域套接字，写入 `bytes` 后关闭连接；连接和写入各自以 `timeout` 为超时上限。
/// 非 Unix 平台返回 `io::ErrorKind::Unsupported`。
pub fn send_local_socket(path: &Path, bytes: &[u8], timeout: Duration) -> io::Result<()> {
    imp::send_local_socket(path, bytes, timeout)
}

/// Let a process started from a hook outlive it: out of the host's process
/// group, so what the host does to the hook's group does not reach it.
pub fn detach(cmd: &mut std::process::Command) {
    imp::detach(cmd);
}

#[cfg(unix)]
mod imp {
    use std::ffi::OsString;
    use std::fs::{File, OpenOptions, Permissions};
    use std::io::{self, Write};
    use std::net::Shutdown;
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    use std::os::unix::net::UnixStream;
    use std::path::Path;
    use std::sync::mpsc;
    use std::time::Duration;

    pub fn create_private_file(path: &Path) -> io::Result<File> {
        let file = OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .mode(0o600)
            .open(path)?;
        file.set_permissions(Permissions::from_mode(0o600))?;
        Ok(file)
    }

    pub fn fallback_home() -> Option<OsString> {
        None
    }

    pub fn detach(cmd: &mut std::process::Command) {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }

    pub fn send_local_socket(path: &Path, bytes: &[u8], timeout: Duration) -> io::Result<()> {
        let target = path.to_path_buf();
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(UnixStream::connect(target));
        });
        let mut stream = match rx.recv_timeout(timeout) {
            Ok(res) => res?,
            Err(mpsc::RecvTimeoutError::Timeout) => {
                return Err(io::Error::new(io::ErrorKind::TimedOut, "连接超时"));
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                return Err(io::Error::other("连接线程意外退出"));
            }
        };
        stream.set_write_timeout(Some(timeout))?;
        stream.write_all(bytes)?;
        stream.flush()?;
        let _ = stream.shutdown(Shutdown::Write);
        Ok(())
    }
}

#[cfg(not(unix))]
mod imp {
    use std::ffi::OsString;
    use std::fs::{File, OpenOptions};
    use std::io;
    use std::path::Path;
    use std::time::Duration;

    pub fn create_private_file(path: &Path) -> io::Result<File> {
        OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open(path)
    }

    pub fn fallback_home() -> Option<OsString> {
        std::env::var_os("USERPROFILE").filter(|v| !v.is_empty())
    }

    #[cfg(windows)]
    pub fn detach(cmd: &mut std::process::Command) {
        use std::os::windows::process::CommandExt;
        // CREATE_NEW_PROCESS_GROUP | DETACHED_PROCESS
        cmd.creation_flags(0x0000_0200 | 0x0000_0008);
    }

    #[cfg(not(windows))]
    pub fn detach(_cmd: &mut std::process::Command) {}

    pub fn send_local_socket(_path: &Path, _bytes: &[u8], _timeout: Duration) -> io::Result<()> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "这个平台还不支持 Unix 域套接字",
        ))
    }
}
