//! Linux `DirFd` 的普通文件只读、原子写与排他锁实现（由 `dirfs_linux.rs` 载入）。

use super::super::{DirFd, DirStat, EntryType};
use super::{open_file_at, single_basename, stat_raw_fd};
use crate::fsutil::FileLock;
use std::ffi::{CStr, OsStr, OsString};
use std::fs::{File, TryLockError};
use std::io::{self, ErrorKind, Read, Write};
use std::os::fd::{AsRawFd, RawFd};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

impl DirFd {
    /// 相对当前目录句柄以 `O_NOFOLLOW | O_NONBLOCK` 只读打开单个普通文件（拒绝软链接/目录/FIFO）。
    pub fn open_file_ro(&self, name: &OsStr) -> io::Result<File> {
        let cname = single_basename(name)?;
        let file = open_file_at(
            self.fd.as_raw_fd(),
            &cname,
            libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC,
            0,
        )?;
        let st = stat_raw_fd(file.as_raw_fd())?;
        if st.kind != EntryType::File {
            return Err(io::Error::new(
                ErrorKind::InvalidInput,
                format!("目标不是普通文件：{:?}", name),
            ));
        }
        Ok(file)
    }

    /// 相对当前目录句柄读取单个普通文件的全部字节。
    pub fn read_file(&self, name: &OsStr) -> io::Result<Vec<u8>> {
        let mut file = self.open_file_ro(name)?;
        let mut buf = Vec::new();
        file.read_to_end(&mut buf)?;
        Ok(buf)
    }

    /// 相对当前目录句柄原子写入单个普通文件（同目录唯一 `.tmp` + `renameat`，拒绝软链接目标）。
    pub fn write_file_atomic(&self, name: &OsStr, bytes: &[u8], sync_file: bool) -> io::Result<()> {
        let cname = single_basename(name)?;
        ensure_target_regular_or_missing(self, name)?;

        let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let tmp_name = OsString::from(format!(
            "{}.{}.{seq}.tmp",
            name.to_string_lossy(),
            std::process::id()
        ));
        let ctmp = single_basename(&tmp_name)?;
        let mut file = open_file_at(
            self.fd.as_raw_fd(),
            &ctmp,
            libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            0o666,
        )?;
        let write_res = file
            .write_all(bytes)
            .and_then(|()| if sync_file { file.sync_all() } else { Ok(()) });
        drop(file);
        if let Err(e) = write_res {
            let _ = self.unlink_file(&tmp_name);
            return Err(e);
        }
        if let Err(e) = ensure_target_regular_or_missing(self, name) {
            let _ = self.unlink_file(&tmp_name);
            return Err(e);
        }
        // SAFETY: both `self.fd` and single basenames `ctmp`/`cname` are valid; atomic replace inside pinned dir.
        let rc = unsafe {
            libc::renameat(
                self.fd.as_raw_fd(),
                ctmp.as_ptr(),
                self.fd.as_raw_fd(),
                cname.as_ptr(),
            )
        };
        if rc != 0 {
            let e = io::Error::last_os_error();
            let _ = self.unlink_file(&tmp_name);
            return Err(e);
        }
        Ok(())
    }

    /// 相对当前目录句柄非阻塞拿排他文件锁（`O_NOFOLLOW` 拒绝软链接，并复核 `(dev, ino)` 防锁分裂）。
    pub fn try_lock_file(&self, name: &OsStr) -> io::Result<Option<FileLock>> {
        let cname = single_basename(name)?;
        let mut backoff = Duration::from_millis(1);
        for _ in 0..32 {
            let Some((file, created)) = open_lock_file_once(self.fd.as_raw_fd(), &cname)? else {
                std::thread::sleep(backoff);
                backoff = (backoff * 2).min(Duration::from_millis(10));
                continue;
            };
            let fstat = stat_raw_fd(file.as_raw_fd())?;
            if fstat.kind != EntryType::File {
                return Err(io::Error::new(
                    ErrorKind::InvalidInput,
                    format!("锁路径不是普通文件：{:?}", name),
                ));
            }
            match file.try_lock() {
                Ok(()) => {
                    if lock_entry_matches(self, name, fstat)? {
                        return Ok(Some(FileLock::from_locked(file, created)));
                    }
                    let _ = file.unlock();
                    std::thread::sleep(backoff);
                    backoff = (backoff * 2).min(Duration::from_millis(10));
                }
                Err(TryLockError::WouldBlock) => return Ok(None),
                Err(TryLockError::Error(e)) => return Err(e),
            }
        }
        Err(io::Error::other("锁文件持续被并发替换，放弃加锁"))
    }
}

fn ensure_target_regular_or_missing(dir: &DirFd, name: &OsStr) -> io::Result<()> {
    match dir.stat_entry(name) {
        Ok(st) if st.kind == EntryType::File => Ok(()),
        Ok(_) => Err(io::Error::new(
            ErrorKind::InvalidInput,
            format!("目标文件不是普通文件（可能是软链接或目录）：{:?}", name),
        )),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
    }
}

fn open_lock_file_once(dirfd: RawFd, cname: &CStr) -> io::Result<Option<(File, bool)>> {
    match open_file_at(
        dirfd,
        cname,
        libc::O_RDWR | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        0o666,
    ) {
        Ok(f) => Ok(Some((f, true))),
        Err(e) if e.kind() == ErrorKind::AlreadyExists => match open_file_at(
            dirfd,
            cname,
            libc::O_RDWR | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC,
            0,
        ) {
            Ok(f) => Ok(Some((f, false))),
            Err(e2) if e2.kind() == ErrorKind::NotFound => Ok(None),
            Err(e2) => Err(e2),
        },
        Err(e) => Err(e),
    }
}

fn lock_entry_matches(dir: &DirFd, name: &OsStr, fstat: DirStat) -> io::Result<bool> {
    match dir.stat_entry(name) {
        Ok(pstat) => {
            Ok(pstat.kind == EntryType::File && pstat.dev == fstat.dev && pstat.ino == fstat.ino)
        }
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e),
    }
}
