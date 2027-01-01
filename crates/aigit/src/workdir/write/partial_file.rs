//! A killed read-tree can leave a regular file containing only the beginning
//! of the blob being written. Preserve the exact bytes before treating that path
//! as part of the interrupted write, since a user could have typed them too.
use super::super::WorkDir;
use super::index_undo::{IndexEntry, RawDiffEntry, path_to_utf8};
use super::recover_files::WriteStep;
use crate::center::Center;
use aigit_core::error::{Result, err};
use std::fs;
use std::io::Write;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

impl WriteStep {
    pub(super) fn rollback_target(
        &self,
        center: &Center,
        wd: &WorkDir,
        now: &str,
    ) -> Result<String> {
        // Roll back the original checkout, or continue the previous
        // rollback in its own direction, preserving subsequent edits.
        let (original, expected) = match &self.rollback {
            Some(restore) => (&restore.to, &restore.from),
            None => (&self.files.from, &self.files.to),
        };
        super::super::resolution::rollback_tree(center, now, original, expected, |diff, current| {
            self.preserve_partial_file(wd, diff, current)
        })
    }

    fn preserve_partial_file(
        &self,
        wd: &WorkDir,
        diff: &RawDiffEntry,
        current: &IndexEntry,
    ) -> Result<bool> {
        // Once the index was recorded the forward write necessarily
        // finished, but a later rollback can itself have been interrupted.
        let target = match &self.rollback {
            Some(_) => diff.src.as_ref(),
            None if self.index.is_none() => diff.dst.as_ref(),
            None => None,
        };
        let Some(target) = target else {
            return Ok(false);
        };
        if !matches!(target.mode.as_str(), "100644" | "100755") || current.mode != target.mode {
            return Ok(false);
        }
        let name = path_to_utf8(diff.path.clone())?;
        let source = wd.root.join(&name);
        if !source
            .ancestors()
            .take_while(|p| *p != wd.root)
            .all(|p| p.symlink_metadata().is_ok_and(|m| !m.is_symlink()))
            || !source.symlink_metadata()?.is_file()
        {
            return Ok(false);
        }
        let bytes = fs::read(&source)?;
        let blob = wd
            .git
            .exec_bytes(&["cat-file", "blob", &target.oid], &[], None)?;
        if blob.code != 0 || bytes.len() >= blob.stdout.len() || !blob.stdout.starts_with(&bytes) {
            return Ok(false);
        }
        // A clean filter may have changed the bytes in the scratch tree.
        // Only restore the exact file we just checked.
        let saved = wd
            .git
            .exec_bytes(&["cat-file", "blob", &current.oid], &[], None)?;
        if saved.code != 0 || saved.stdout != bytes {
            return Ok(false);
        }
        let backup = backup_path(&wd.gitdir, &name)?;
        let mut out = fs::File::create_new(&backup)?;
        out.write_all(&bytes)?;
        out.sync_all()?;
        if fs::read(&backup)? != bytes || fs::read(&source)? != bytes {
            return err(
                "busy",
                format!("备份 {name} 期间内容有变化，已保留写盘记录"),
            );
        }
        eprintln!(
            "aigit: {name} 可能只写了一部分，已保留原内容在 {}",
            backup.display()
        );
        Ok(true)
    }
}

fn backup_path(gitdir: &Path, name: &str) -> Result<std::path::PathBuf> {
    let parent = gitdir.join("aigit-recover");
    fs::create_dir_all(&parent)?;
    if !parent.symlink_metadata()?.is_dir() {
        return err("blocked", "恢复备份目录必须是真实目录");
    }
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let dir = parent.join(format!("partial-{stamp}-{}", std::process::id()));
    fs::create_dir(&dir)?;
    let backup = dir.join("files").join(name);
    fs::create_dir_all(backup.parent().unwrap())?;
    Ok(backup)
}
