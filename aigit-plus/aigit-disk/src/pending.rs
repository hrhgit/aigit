//! A single pending marker hands an event across the disk lock boundary.

use crate::{Repo, Result};
use aigit_plugin_kit::{fsutil, platform};
use std::ffi::OsStr;
use std::fs::{self, File};
use std::io::ErrorKind;

pub(crate) fn mark(repo: &Repo) -> Result<()> {
    match File::create_new(repo.state_dir.join("pending")) {
        Ok(_) => Ok(()),
        Err(e) if e.kind() == ErrorKind::AlreadyExists => Ok(()),
        Err(e) => Err(e.into()),
    }
}

pub(crate) fn take(repo: &Repo) -> Result<bool> {
    match fs::remove_file(repo.state_dir.join("pending")) {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e.into()),
    }
}

pub(crate) fn exists(repo: &Repo) -> bool {
    repo.state_dir.join("pending").exists()
}

pub(crate) fn spawn(repo: &Repo, trigger: &str) -> Result<()> {
    crate::remove::check_optional_regular_file(&repo.sweep_log_path(), "disk/sweep.log")
        .map_err(crate::remove::map_error)?;
    platform::spawn_detached(
        &std::env::current_exe()?,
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
            eprintln!("无法接续待清理事件：{}", error.message);
        }
    }
}
