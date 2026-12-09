//! 控制套接字客户端与断连残留套接字清理：全部复用 `security::verify_socket_safe`（S18 / M17 / C11）。

use super::security::verify_socket_safe;
use crate::{Error, Result, timeouts};
use serde_json::Value;
use std::io::{BufRead, BufReader, ErrorKind, Write};
use std::os::unix::net::UnixStream;
use std::path::Path;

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
    conn.set_read_timeout(Some(timeouts::CONTROL_CLIENT_READ))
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
    if super::security::verify_private_dir(dir).is_err() {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("ctl") {
            continue;
        }
        remove_if_dead_socket(&path);
    }
}

/// 清理单个已断连控制套接字文件（先走与连接相同的 S18 安全校验，绝不碰不安全目录里的套接字）。
pub fn cleanup_dead_socket_file(path: &Path) {
    remove_if_dead_socket(path);
}

fn remove_if_dead_socket(path: &Path) {
    if !matches!(verify_socket_safe(path), Ok(true)) {
        return;
    }
    if let Err(e) = UnixStream::connect(path)
        && e.kind() == ErrorKind::ConnectionRefused
    {
        let _ = std::fs::remove_file(path);
    }
}
