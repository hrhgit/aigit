//! 控制套接字客户端、安全校验（S18）与断连残留套接字清理（M17）。

use crate::{Error, Result};
use serde_json::Value;
use std::io::{BufRead, BufReader, ErrorKind, Write};
use std::os::unix::fs::{FileTypeExt, MetadataExt};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::time::Duration;

/// 照 OpenSSH/tmux 规则校验控制套接字与父目录：拒绝符号链接、非套接字、异属主及组/其他用户可访问（S18）。
fn verify_socket_safe(path: &Path) -> Result<bool> {
    let meta = match std::fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(crate::slots::io_error(path, e)),
    };
    if meta.file_type().is_symlink() || !meta.file_type().is_socket() {
        return Err(Error::new(
            "io",
            format!(
                "控制套接字 {} 类型非法（符号链接或非套接字），拒绝连接",
                path.display()
            ),
        ));
    }
    // SAFETY: geteuid 不会失败。
    let uid = unsafe { libc::geteuid() };
    if meta.uid() != uid {
        return Err(Error::new(
            "io",
            format!(
                "控制套接字 {} 属主（uid={}）不是当前用户（uid={uid}），拒绝连接",
                path.display(),
                meta.uid()
            ),
        ));
    }
    if let Some(parent) = path.parent() {
        let pmeta =
            std::fs::symlink_metadata(parent).map_err(|e| crate::slots::io_error(parent, e))?;
        if pmeta.file_type().is_symlink() || !pmeta.is_dir() || pmeta.uid() != uid {
            return Err(Error::new(
                "io",
                format!("控制套接字所在目录 {} 不安全，拒绝连接", parent.display()),
            ));
        }
        if (pmeta.mode() & 0o077) != 0 {
            return Err(Error::new(
                "io",
                format!(
                    "控制套接字所在目录 {} 权限过宽（mode={:o}，要求 0700），拒绝连接",
                    parent.display(),
                    pmeta.mode() & 0o7777
                ),
            ));
        }
    }
    Ok(true)
}

/// 问挂着层的进程。没有人在收（没挂着）时是 `None`。
pub fn request(path: &Path, req: &Value) -> Result<Option<Value>> {
    if !verify_socket_safe(path)? {
        return Ok(None);
    }
    let conn = match UnixStream::connect(path) {
        Ok(conn) => conn,
        Err(e) if matches!(e.kind(), ErrorKind::NotFound | ErrorKind::ConnectionRefused) => {
            return Ok(None);
        }
        Err(e) => return Err(crate::slots::io_error(path, e)),
    };
    let io = |e: std::io::Error| crate::slots::io_error(path, e);
    conn.set_read_timeout(Some(Duration::from_secs(60)))
        .map_err(io)?;
    (&conn)
        .write_all(format!("{req}\n").as_bytes())
        .map_err(io)?;
    let mut line = String::new();
    BufReader::new(&conn).read_line(&mut line).map_err(io)?;
    serde_json::from_str(&line)
        .map(Some)
        .map_err(|e| Error::new("io", format!("挂着的进程回的不是 JSON：{e}")))
}

/// 清理私有临时目录中已无人监听的死 `*.ctl` 套接字（如 `SIGKILL` 遗留，M17）。
pub fn cleanup_dead_sockets(dir: &Path) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    // SAFETY: geteuid 不会失败。
    let uid = unsafe { libc::geteuid() };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("ctl") {
            continue;
        }
        remove_if_dead_socket(&path, uid);
    }
}

/// 清理单个已断连控制套接字文件（仅当它确为无监听进程的本用户套接字）。
pub fn cleanup_dead_socket_file(path: &Path) {
    // SAFETY: geteuid 不会失败。
    let uid = unsafe { libc::geteuid() };
    remove_if_dead_socket(path, uid);
}

fn remove_if_dead_socket(path: &Path, uid: u32) {
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return;
    };
    if !meta.file_type().is_socket() || meta.uid() != uid {
        return;
    }
    if let Err(e) = UnixStream::connect(path)
        && e.kind() == ErrorKind::ConnectionRefused
    {
        let _ = std::fs::remove_file(path);
    }
}
