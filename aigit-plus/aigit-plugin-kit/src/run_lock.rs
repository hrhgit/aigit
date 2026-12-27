//! 用临时目录中的排他锁把常驻服务绑定到启动它的那次运行。

use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use crate::fsutil::{self, FileLock};

pub const ENV: &str = "AIGIT_RUN_LOCK";

pub struct RunLock {
    path: PathBuf,
    _lock: FileLock,
}

impl RunLock {
    pub fn acquire(path: &Path) -> io::Result<Self> {
        let path = std::path::absolute(path)?;
        // std 打开文件时在 Unix 上设置 close-on-exec，Windows 句柄默认不可继承。
        let lock = fsutil::lock_exclusive(&path)?;
        Ok(Self { path, _lock: lock })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn pass_to(&self, command: &mut Command) {
        command.env(ENV, &self.path);
    }
}

pub struct RunLockWatch {
    path: PathBuf,
    next_check: Instant,
}

impl RunLockWatch {
    pub fn from_env() -> Option<Self> {
        Some(Self {
            path: std::env::var_os(ENV)?.into(),
            next_check: Instant::now(),
        })
    }

    /// 每秒最多探测一次。能拿到共享锁就立即释放，避免干扰其他探测者。
    pub fn ended(&mut self) -> bool {
        let now = Instant::now();
        if now < self.next_check {
            return false;
        }
        self.next_check = now + Duration::from_secs(1);
        match File::open(&self.path) {
            Ok(file) => {
                if file.try_lock_shared().is_err() {
                    return false;
                }
                let _ = file.unlock();
                true
            }
            Err(e) => {
                // DeleteFileW 可能把仍持有句柄的文件标为待删除，
                // 此时再次打开返回 AccessDenied，而不是 NotFound。
                e.kind() == io::ErrorKind::NotFound
                    || (cfg!(windows) && e.kind() == io::ErrorKind::PermissionDenied)
            }
        }
    }
}
