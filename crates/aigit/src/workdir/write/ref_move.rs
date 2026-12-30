//! The journal's ref_to alone cannot distinguish a pending update from a
//! completed update followed by reset --soft. Bind a local witness to this
//! exact journal and the Git reflog at the point just before update-ref.
use super::super::WorkDir;
use super::super::git_locks;
use super::recover_files::{MAIN_JOURNAL, WriteStep};
use crate::center::Center;
use crate::mirror::branch::{branch_lock, branch_ref};
use aigit_core::error::{Result, err};
use aigit_core::platform::file_stamp;
use aigit_core::{Git, RefUpdate};
use sha2::{Digest, Sha256};
use std::fs;
use std::io::ErrorKind;
use std::path::Path;

fn witness(git: &Git, journal: &[u8], name: &str) -> Option<Vec<u8>> {
    if !git.config_bool("core.logAllRefUpdates", true) {
        return None;
    }
    let dir = if name == "HEAD" {
        git.gitdir.as_ref()?
    } else {
        &git.common
    };
    let log = dir.join("logs").join(name);
    let stamp = file_stamp(&log)?;
    if stamp.len == 0 || !log.is_file() {
        return None;
    }
    let mut digest = Sha256::new();
    digest.update(journal);
    digest.update(stamp.len.to_le_bytes());
    digest.update(stamp.modified.to_le_bytes());
    Some(digest.finalize().to_vec())
}

impl WriteStep {
    pub(super) fn forget_witness(path: &Path) -> Result<()> {
        match fs::remove_file(path.with_extension("ref")) {
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(()),
            result => Ok(result?),
        }
    }

    pub(super) fn remember_ref(&self, git: &Git, path: &Path, name: &str) -> Result<()> {
        if let Some(bytes) = witness(git, &serde_json::to_vec(self)?, name) {
            fs::write(path.with_extension("ref"), bytes)?;
        }
        Ok(())
    }

    pub(super) fn ref_unchanged(&self, wd: &WorkDir, path: &Path) -> bool {
        let Ok(saved) = fs::read(path.with_extension("ref")) else {
            return false;
        };
        let name = self.branch.as_deref().unwrap_or("HEAD");
        let Ok(journal) = fs::read(path) else {
            return false;
        };
        witness(&wd.git, &journal, name).is_some_and(|current| current == saved)
    }

    /// The main checkout journal already runs under branch.lock. A regular
    /// worktree journal on the main branch still needs to take it.
    pub(super) fn resume_ref(&self, center: &Center, wd: &WorkDir, path: &Path) -> Result<()> {
        let name = self.branch.as_deref().unwrap_or("HEAD");
        let _turn = if name == branch_ref(center) && path != center.dir.join(MAIN_JOURNAL) {
            let Some(lock) = branch_lock(center, false)? else {
                return err("busy", "branch.lock 被别的命令占用");
            };
            Some(lock)
        } else {
            None
        };
        let (head, branch) = wd.git.head_position(&wd.gitdir)?;
        if head != self.from || branch != self.branch || !self.ref_unchanged(wd, path) {
            return err("busy", "恢复期间分支已变化，稍后再试");
        }
        let target = self.ref_to.as_deref().expect("Resume requires ref_to");
        let result =
            wd.git
                .update_ref(name, target, Some(&self.from), Some("aigit: resume sync"))?;
        wd.clear_position();
        if let RefUpdate::LockBusy { detail } = result {
            return Err(git_locks::busy(detail));
        }
        if !result.is_at_target() {
            return err("busy", "恢复期间无法移动分支，稍后再试");
        }
        Ok(())
    }
}
