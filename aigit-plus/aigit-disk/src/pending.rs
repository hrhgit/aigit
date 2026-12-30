//! A single pending marker hands an event across the disk lock boundary.

use crate::{Repo, Result};
use aigit_plugin_kit::{fsutil, platform};
use std::ffi::OsStr;
use std::fs::{self, File};
use std::io::ErrorKind;

pub(crate) fn mark(repo: &Repo) -> Result<()> {
    crate::remove::DiskWorkspace::open_or_create(&repo.state_dir)
        .map_err(crate::remove::map_error)?;
    match File::create_new(repo.state_dir.join("pending")) {
        Ok(_) => Ok(()),
        Err(e) if e.kind() == ErrorKind::AlreadyExists => Ok(()),
        Err(e) => Err(e.into()),
    }
}

/// 持锁先记下正在做，再取走待办。新事件仍能在本轮结束前留下下一轮的标记。
pub(crate) fn begin(repo: &Repo) -> Result<bool> {
    let path = repo.state_dir.join("sweeping");
    let interrupted = path.exists();
    if !interrupted {
        File::create_new(&path)?;
    }
    match fs::remove_file(repo.state_dir.join("pending")) {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(interrupted),
        Err(e) => Err(e.into()),
    }
}

pub(crate) fn finish(repo: &Repo) -> Result<()> {
    fs::remove_file(repo.state_dir.join("sweeping"))?;
    Ok(())
}

pub(crate) fn due(repo: &Repo) -> bool {
    exists(repo) || repo.state_dir.join("sweeping").exists()
}

pub(crate) fn exists(repo: &Repo) -> bool {
    repo.state_dir.join("pending").exists()
}

pub(crate) fn spawn(repo: &Repo, trigger: &str) -> Result<()> {
    crate::remove::check_optional_regular_file(&repo.sweep_log_path(), "disk/sweep.log")
        .map_err(crate::remove::map_error)?;
    platform::spawn_detached(
        &platform::invoked_exe()?,
        &["sweep"],
        &repo.common_dir,
        &repo.sweep_log_path(),
        &[("AIGIT_DISK_SWEEP_TRIGGER", OsStr::new(trigger))],
    )?;
    Ok(())
}

/// Manual clean and prune may cover only part of the repository. Hand an event
/// back to a full sweep, including when the manual command exits with an error.
pub(crate) struct Handoff<'a> {
    repo: &'a Repo,
    lock: Option<fsutil::FileLock>,
}

impl<'a> Handoff<'a> {
    pub(crate) fn new(repo: &'a Repo, lock: fsutil::FileLock) -> Self {
        Self {
            repo,
            lock: Some(lock),
        }
    }
}

impl Drop for Handoff<'_> {
    fn drop(&mut self) {
        drop(self.lock.take());
        if exists(self.repo)
            && matches!(fsutil::probe_lock_busy(&self.repo.lock_path()), Ok(false))
            && let Err(error) = spawn(self.repo, "pending")
        {
            aigit_plugin_kit::warn!(code = error.code, "无法接续待清理事件：{}", error.message);
        }
    }
}
