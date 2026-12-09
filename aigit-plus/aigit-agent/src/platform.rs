//! 本插件里唯一允许写操作系统专有调用的文件。

use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

pub use aigit_plugin_kit::platform::detach;

/// 系统级 git 配置文件路径（Unix 为 `/etc/gitconfig`；其余平台返回 `None`）。
pub fn system_git_config() -> Option<PathBuf> {
    imp::system_git_config()
}

/// 当前用户的家目录（优先读 `HOME`，方便测试指向临时目录）。
pub fn home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .filter(|v| !v.is_empty())
        .or_else(imp::fallback_home)
        .map(PathBuf::from)
}

/// 把 `canonicalize()` 得到的路径转为与 `git rev-parse --path-format=absolute` 一致的形式：
/// Windows 上去掉 `\\?\`（含 `\\?\UNC\`）并统一为正斜杠；非 Windows 原样返回。
pub fn git_printed_path(path: &Path) -> Option<PathBuf> {
    imp::git_printed_path(path)
}

/// 去掉 Windows `\\?\` / `\\?\UNC\` 前缀并把反斜杠转为正斜杠，便于跨平台单元测试。
#[cfg(any(not(unix), test))]
pub(crate) fn normalize_windows_verbatim(text: &str) -> String {
    let stripped = match text.strip_prefix(r"\\?\UNC\") {
        Some(rest) => format!(r"\\{rest}"),
        None => text.strip_prefix(r"\\?\").unwrap_or(text).to_string(),
    };
    stripped.replace('\\', "/")
}

/// 探测本机 Unix 域套接字是否真有监听进程（避免把崩溃残留的坏文件当成活着的 daemon）。
/// 非 Unix 平台返回 `false`。
pub fn local_socket_connectable(path: &Path, timeout: Duration) -> bool {
    imp::local_socket_connectable(path, timeout)
}

/// 连接本机 Unix 域套接字，写入 `bytes` 后关闭连接；连接和写入各自以 `timeout` 为超时上限。
/// 非 Unix 平台返回 `io::ErrorKind::Unsupported`。
pub fn send_local_socket(path: &Path, bytes: &[u8], timeout: Duration) -> io::Result<()> {
    imp::send_local_socket(path, bytes, timeout)
}

#[cfg(test)]
pub(crate) fn sleep_command(secs: u32) -> (std::ffi::OsString, Vec<String>) {
    imp::sleep_command(secs)
}

#[cfg(test)]
pub(crate) struct TestLocalSocket {
    _inner: imp::TestLocalSocket,
}

#[cfg(test)]
pub(crate) fn bind_test_local_socket(path: &Path) -> Option<TestLocalSocket> {
    imp::bind_test_local_socket(path).map(|_inner| TestLocalSocket { _inner })
}

#[cfg(unix)]
mod imp {
    use std::ffi::OsString;
    use std::io::{self, Write};
    use std::net::Shutdown;
    use std::os::unix::net::UnixStream;
    use std::path::{Path, PathBuf};
    use std::sync::mpsc;
    use std::time::Duration;

    pub fn system_git_config() -> Option<PathBuf> {
        Some(PathBuf::from("/etc/gitconfig"))
    }

    pub fn fallback_home() -> Option<OsString> {
        None
    }

    pub fn git_printed_path(path: &Path) -> Option<PathBuf> {
        Some(path.to_path_buf())
    }

    fn connect_local_socket(path: &Path, timeout: Duration) -> io::Result<UnixStream> {
        let target = path.to_path_buf();
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(UnixStream::connect(target));
        });
        match rx.recv_timeout(timeout) {
            Ok(res) => res,
            Err(mpsc::RecvTimeoutError::Timeout) => {
                Err(io::Error::new(io::ErrorKind::TimedOut, "连接超时"))
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => Err(io::Error::other("连接线程意外退出")),
        }
    }

    pub fn local_socket_connectable(path: &Path, timeout: Duration) -> bool {
        if !path.exists() {
            return false;
        }
        connect_local_socket(path, timeout).is_ok()
    }

    pub fn send_local_socket(path: &Path, bytes: &[u8], timeout: Duration) -> io::Result<()> {
        let mut stream = connect_local_socket(path, timeout)?;
        stream.set_write_timeout(Some(timeout))?;
        stream.write_all(bytes)?;
        stream.flush()?;
        let _ = stream.shutdown(Shutdown::Write);
        Ok(())
    }

    #[cfg(test)]
    pub fn sleep_command(secs: u32) -> (OsString, Vec<String>) {
        (
            OsString::from("sh"),
            vec!["-c".into(), format!("sleep {secs}")],
        )
    }

    #[cfg(test)]
    pub struct TestLocalSocket {
        _listener: std::os::unix::net::UnixListener,
        path: PathBuf,
    }

    #[cfg(test)]
    impl Drop for TestLocalSocket {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.path);
        }
    }

    #[cfg(test)]
    pub fn bind_test_local_socket(path: &Path) -> Option<TestLocalSocket> {
        let _ = std::fs::remove_file(path);
        let listener = std::os::unix::net::UnixListener::bind(path).ok()?;
        Some(TestLocalSocket {
            _listener: listener,
            path: path.to_path_buf(),
        })
    }
}

#[cfg(not(unix))]
mod imp {
    use std::ffi::OsString;
    use std::io;
    use std::path::{Path, PathBuf};
    use std::time::Duration;

    pub fn system_git_config() -> Option<PathBuf> {
        None
    }

    pub fn fallback_home() -> Option<OsString> {
        std::env::var_os("USERPROFILE").filter(|v| !v.is_empty())
    }

    pub fn git_printed_path(path: &Path) -> Option<PathBuf> {
        let text = path.to_str()?;
        Some(PathBuf::from(super::normalize_windows_verbatim(text)))
    }

    pub fn local_socket_connectable(_path: &Path, _timeout: Duration) -> bool {
        false
    }

    pub fn send_local_socket(_path: &Path, _bytes: &[u8], _timeout: Duration) -> io::Result<()> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "这个平台还不支持 Unix 域套接字",
        ))
    }

    #[cfg(test)]
    pub fn sleep_command(secs: u32) -> (OsString, Vec<String>) {
        (
            OsString::from("cmd"),
            vec!["/C".into(), format!("ping -n {} 127.0.0.1 >nul", secs + 1)],
        )
    }

    #[cfg(test)]
    pub struct TestLocalSocket;

    #[cfg(test)]
    pub fn bind_test_local_socket(_path: &Path) -> Option<TestLocalSocket> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_windows_verbatim_strips_prefixes_and_slashes() {
        assert_eq!(
            normalize_windows_verbatim(r"\\?\C:\Users\dev\repo"),
            "C:/Users/dev/repo"
        );
        assert_eq!(
            normalize_windows_verbatim(r"\\?\UNC\wsl.localhost\Ubuntu\srv\aigit"),
            "//wsl.localhost/Ubuntu/srv/aigit"
        );
        assert_eq!(normalize_windows_verbatim(r"C:\work\wt"), "C:/work/wt");
    }

    #[test]
    fn local_socket_connectable_rejects_missing_and_stale_files() {
        let dir = std::env::temp_dir().join(format!("aigit-agent-sock-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("ctrl.sock");
        assert!(!local_socket_connectable(&path, Duration::from_millis(200)));

        // Regular stale file at the socket path must not count as connectable.
        std::fs::write(&path, "").unwrap();
        assert!(!local_socket_connectable(&path, Duration::from_millis(200)));
        let _ = std::fs::remove_file(&path);

        if let Some(_guard) = bind_test_local_socket(&path) {
            assert!(local_socket_connectable(&path, Duration::from_millis(200)));
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
