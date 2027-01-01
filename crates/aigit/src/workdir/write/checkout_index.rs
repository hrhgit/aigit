//! Only a checkout performed for this exact plan can supply the prepared
//! index. A plan rebuilt during recovery or after a merge has no such proof.
use super::index_undo::IndexPathRecord;
use crate::workdir::snapshot::INDEX;
use crate::workdir::{WorkDir, private_index};
use aigit_core::error::{Error, Result};
use aigit_core::git::VerifiedWorktree;
use aigit_core::{TreeEdit, TreeEditor, TreeMode, platform::test_pause};
use std::fs::{self, File};
use std::io::Write;
use std::path::Path;
use std::time::SystemTime;

pub(super) enum IndexEdit {
    Replay,
    Replace(Option<Box<VerifiedWorktree>>),
    Checkout {
        bytes: Vec<u8>,
        modified: SystemTime,
    },
}

/// Names created exclusively by this operation. The existing worktree
/// journal owns recovery once the replacement has become visible.
struct Scratch(std::path::PathBuf);

impl Scratch {
    fn new(path: std::path::PathBuf) -> std::io::Result<(Self, File)> {
        let file = File::create_new(&path)?;
        Ok((Self(path), file))
    }

    fn rename(mut self, path: &Path) -> std::io::Result<()> {
        fs::rename(&self.0, path)?;
        // The old name can already be somebody else's lock.
        self.0.clear();
        Ok(())
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        if !self.0.as_os_str().is_empty() {
            let _ = fs::remove_file(&self.0);
        }
    }
}

/// On a known partial write, rolling back the full target could remove a
/// new file the user just created with the same contents. Describe only the
/// installed prefix, using the same pair of trees as the existing journal.
fn interrupted(
    wd: &WorkDir,
    from: &str,
    installed: &[IndexPathRecord],
    cause: Error,
) -> Result<Error> {
    let written = if installed.is_empty() {
        from.to_owned()
    } else {
        let edits: Vec<_> = installed
            .iter()
            .map(|r| {
                (
                    r.path.as_bytes().to_vec(),
                    TreeEdit::Set {
                        mode: TreeMode::Blob,
                        oid: r.after.as_ref().expect("ordinary checkout").oid.clone(),
                    },
                )
            })
            .collect();
        TreeEditor::new(&wd.git).apply(from, &edits)?
    };
    Ok(Error::new("changed", cause.message).with(serde_json::json!({"written_tree": written})))
}

impl IndexEdit {
    /// Keep Git's read-tree for any unsupported edit. Prepare every blob
    /// before making the first file visible, under Git's private index lock.
    pub(super) fn replace_files(
        wd: &WorkDir,
        sample: VerifiedWorktree,
        records: &[IndexPathRecord],
        from: &str,
        to: &str,
    ) -> Result<Option<Self>> {
        let changes = records
            .iter()
            .map(|r| {
                let after = r.after.as_ref()?;
                (after.mode == "100644" && r.before.as_ref().is_none_or(|b| b.mode == after.mode))
                    .then(|| {
                        (
                            r.path.as_str(),
                            r.before.as_ref().map(|b| b.oid.as_str()),
                            after.oid.as_str(),
                        )
                    })
            })
            .collect::<Option<Vec<_>>>();
        let Some(changes) = changes else {
            return Ok(None);
        };
        let Some(mut update) = sample.prepare(&wd.git, changes.iter().copied(), to) else {
            return Ok(None);
        };
        let Ok((lock, mut index)) = Scratch::new(wd.gitdir.join(format!("{INDEX}.lock"))) else {
            return Ok(None);
        };
        let mut pending = Vec::with_capacity(changes.len());
        for &(path, _, _) in &changes {
            let Some(data) = update.contents(&wd.git, path) else {
                return Ok(None);
            };
            let (scratch, mut file) = Scratch::new(private_index::path(&wd.gitdir, "edit")?)?;
            file.write_all(&data)?;
            pending.push(scratch);
        }
        for (n, ((name, before, _), scratch)) in changes.into_iter().zip(pending).enumerate() {
            let path = wd.root.join(name);
            let file = match File::open(&scratch.0) {
                Ok(file) => file,
                Err(e) => return Err(interrupted(wd, from, &records[..n], e.into())?),
            };
            if !update.original_matches(&wd.git, name, before) {
                let e = Error::new(
                    "changed",
                    format!("核对后 {name} 或文件转换规则已更改，未写入"),
                );
                return Err(interrupted(wd, from, &records[..n], e)?);
            }
            let installed = if before.is_some() {
                scratch.rename(&path)
            } else {
                // Publish a complete file only if the name is still free.
                let result = fs::hard_link(&scratch.0, &path);
                drop(scratch);
                result
            };
            if let Err(e) = installed {
                if n == 0 && e.kind() != std::io::ErrorKind::AlreadyExists {
                    // The linked worktree may be on another filesystem.
                    return Ok(None);
                }
                return Err(interrupted(wd, from, &records[..n], e.into())?);
            }
            if update.record(name, &file).is_none() {
                let e = Error::new("git", format!("无法记录 {name} 更新后的文件信息"));
                return Err(interrupted(wd, from, &records[..=n], e)?);
            }
            if n == 0 && records.len() > 1 {
                test_pause("checkout_first_file");
            }
        }
        // Never restart read-tree after changing a user's file.
        let (bytes, modified) = update
            .updated_index()
            .ok_or_else(|| Error::new("git", "无法记录更新后的文件信息"))?;
        index.write_all(&bytes)?;
        index.set_modified(modified)?;
        drop(index);
        lock.rename(&wd.gitdir.join(INDEX))?;
        Ok(Some(Self::Checkout { bytes, modified }))
    }

    /// The private index may include *unstaged* local files. Even after a
    /// successful checkout, compare every entry with the intended tree.
    pub(super) fn checkout(wd: &WorkDir, to: &str, original: &[u8]) -> Option<Self> {
        if !wd.git.ordinary_index_writes() {
            return None;
        }
        let index = wd.gitdir.join(INDEX);
        let meta = index.symlink_metadata().ok()?;
        if !meta.is_file() {
            return None;
        }
        let modified = meta.modified().ok()?;
        let bytes = fs::read(index).ok()?;
        if bytes.get(4..8)? != original.get(4..8)? || !wd.git.plain_index(&bytes)?.matches_tree(to)
        {
            return None;
        }
        Some(Self::Checkout { bytes, modified })
    }

    pub(super) fn prepare(&self, path: &Path) -> std::io::Result<bool> {
        let Self::Checkout { bytes, modified } = self else {
            return Ok(false);
        };
        let mut file = File::options().write(true).truncate(true).open(path)?;
        file.write_all(bytes)?;
        // Keep Git's original racy-clean boundary even across a long pause.
        file.set_modified(*modified)?;
        Ok(true)
    }
}
