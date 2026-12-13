//! Local loopback TCP and test directories for built-in hosts.

#[cfg(test)]
use std::fs;
use std::io::{self, Write};
use std::net::{SocketAddr, TcpStream};
#[cfg(test)]
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Default connect/read/write timeout for local loopback wake endpoints.
pub(crate) const LOCAL_TCP_TIMEOUT: Duration = Duration::from_secs(3);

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
