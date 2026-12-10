//! Shared host adapter utilities: bounded sorted directory scanning, local
//! loopback TCP client, and test temporary directories.

use std::fs;
use std::io::{self, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

/// Default connect/read/write timeout for local loopback wake endpoints.
pub(crate) const LOCAL_TCP_TIMEOUT: Duration = Duration::from_secs(3);

/// Whether an I/O error represents a socket timeout (`SO_RCVTIMEO` /
/// `SO_SNDTIMEO` surfaces as `WouldBlock` on Linux and `TimedOut` on
/// macOS/Windows).
pub(crate) fn is_io_timeout(err: &io::Error) -> bool {
    matches!(
        err.kind(),
        io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock
    )
}

/// Error returned by [`send_local_tcp`].
pub(crate) enum LocalTcpError {
    Connect(io::Error),
    Write(io::Error),
}

/// Connect to `127.0.0.1:port` with [`LOCAL_TCP_TIMEOUT`] for connect, read,
/// and write, send `payload`, flush, and return the open stream for reading
/// the response.
pub(crate) fn send_local_tcp(port: u16, payload: &[u8]) -> Result<TcpStream, LocalTcpError> {
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    let mut stream =
        TcpStream::connect_timeout(&addr, LOCAL_TCP_TIMEOUT).map_err(LocalTcpError::Connect)?;
    let _ = stream.set_read_timeout(Some(LOCAL_TCP_TIMEOUT));
    let _ = stream.set_write_timeout(Some(LOCAL_TCP_TIMEOUT));
    stream
        .write_all(payload)
        .and_then(|()| stream.flush())
        .map_err(LocalTcpError::Write)?;
    Ok(stream)
}

/// Scan regular files in `dir` matching `accept(file_name, &metadata)`, sorted
/// by `(mtime, name)` newest-first (`newest_first = true`) or oldest-first,
/// optionally truncated to `limit`.
pub(crate) fn scan_dir_sorted(
    dir: &Path,
    newest_first: bool,
    limit: Option<usize>,
    mut accept: impl FnMut(&str, &fs::Metadata) -> bool,
) -> io::Result<Vec<PathBuf>> {
    let entries = fs::read_dir(dir)?;
    let mut files: Vec<(SystemTime, String, PathBuf)> = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if !meta.is_file() || !accept(&name, &meta) {
            continue;
        }
        let modified = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
        files.push((modified, name, entry.path()));
    }
    if newest_first {
        files.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)));
    } else {
        files.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    }
    if let Some(cap) = limit {
        files.truncate(cap);
    }
    Ok(files.into_iter().map(|(_, _, p)| p).collect())
}

#[cfg(test)]
pub(crate) struct TestTempDir(pub(crate) PathBuf);

#[cfg(test)]
impl TestTempDir {
    pub(crate) fn new(label: &str) -> Self {
        use std::sync::atomic::{AtomicU64, Ordering};
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "aigit-agent-host-{label}-{}-{n}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    pub(crate) fn path(&self) -> &Path {
        &self.0
    }
}

#[cfg(test)]
impl Drop for TestTempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
