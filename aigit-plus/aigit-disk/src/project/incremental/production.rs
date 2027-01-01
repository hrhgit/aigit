//! The normal pass uses history to schedule work, never to certify absence
//! of writes. Only the current traversal can assign a layer to a budget.
use super::super::{Scan, Usage};
use super::book::{self, Book, FORMAT};
use super::{Counted, Directory, DiskReader, Roots, Walk, stamp};
use crate::{Repo, Result, err, remove};
use aigit_plugin_kit::{fsutil, platform};
use serde_json::{Value, json};
use std::collections::HashSet;
use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};

const FILE: &str = "usage.json";

pub(in crate::project) struct Round {
    walk: Walk,
    roots: Roots,
    generation: u64,
    state: PathBuf,
}

impl Walk {
    /// A parent with shared files has no row. Check its identity directly,
    /// without resolving old paths through a symlink or another volume.
    pub(super) fn prefetch(&mut self, root: &Path, device: u64, state: &Path) {
        let mut checked = HashSet::<&Path>::from([root]);
        let mut reader = DiskReader::default();
        for (path, row) in self
            .before
            .range(root.to_owned()..)
            .take_while(|(path, _)| path.starts_with(root))
        {
            let dir = path.as_path();
            if dir.starts_with(state)
                || row.id.0 != device
                || dir
                    .strip_prefix(root)
                    .unwrap()
                    .components()
                    .any(|part| !matches!(part, Component::Normal(_)))
            {
                continue;
            }
            if dir != root {
                let mut parents = dir
                    .ancestors()
                    .skip(1)
                    .take_while(|p| !checked.contains(p))
                    .collect::<Vec<_>>();
                while let Some(parent) = parents.pop() {
                    if !stamp(parent).is_ok_and(|(id, _)| id.0 == device) {
                        break;
                    }
                    checked.insert(parent);
                }
                if !dir.parent().is_some_and(|p| checked.contains(p)) {
                    continue;
                }
            }
            let Ok((id, modified)) = stamp(dir) else {
                continue;
            };
            if id != row.id {
                continue;
            }
            checked.insert(dir);
            if modified == row.modified
                && let Ok(sample) = reader.fold_usage(dir, Counted::add)
            {
                self.sampled += 1;
                self.sampled_files += sample.files;
                self.prefetched.insert(path.clone(), sample);
            }
        }
    }

    pub(super) fn verified_layer(
        &mut self,
        reader: &mut DiskReader,
        dir: &Path,
        state: &Path,
    ) -> io::Result<Directory> {
        let (id, modified) = stamp(dir)?;
        let fixed = !dir.starts_with(state);
        let previous = self.before.remove(dir).filter(|row| {
            fixed
                && row.id == id
                && row.modified == modified
                && self.reusable(dir)
                && !row.affected(&self.aliases)
        });
        let current = if previous.is_some()
            && let Some(sample) = self.prefetched.remove(dir)
        {
            self.early += 1;
            self.sampled_files -= sample.files;
            sample
        } else {
            reader.fold_usage(dir, Counted::add)?
        };
        Ok(self.record(dir, fixed, id, modified, current, previous))
    }
}

fn allocated(path: &Path) -> Result<u64> {
    match fs::symlink_metadata(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(0),
        Err(e) => Err(e.into()),
        Ok(meta) => {
            let info = platform::file_disk_info(&meta);
            if !meta.is_file() || !matches!(info.hardlink, Some((_, _, 1))) {
                return err(
                    "unsafe_path",
                    "disk/usage.json 必须是独立的普通文件，已保留原文件",
                );
            }
            Ok(info.disk_bytes)
        }
    }
}

impl Round {
    pub(in crate::project) fn start<'a>(
        repo: &'a Repo,
        worktrees: impl Iterator<Item = &'a PathBuf>,
        early: bool,
    ) -> Result<Self> {
        let state = crate::prune_guard::lexical_with_canon_parent(&repo.state_dir);
        remove::check_optional_real_dir(&state, "disk").map_err(remove::map_error)?;
        let path = state.join(FILE);
        allocated(&path)?;
        let book = book::load(&path, FILE)?;
        let generation = book.generation;
        let mut walk = Walk::default();
        let roots = book::observe(
            &mut walk,
            &repo.common_dir,
            worktrees,
            book,
            Some((state.as_path(), early)),
        )?;
        Ok(Self {
            walk,
            roots,
            generation,
            state,
        })
    }

    /// Called only under the existing sweep lock. The state directory was
    /// counted by the walk. Charge the difference before planning or granting
    /// credit, including the first creation of the book.
    fn publish(&mut self, usage: &mut Usage) -> Result<()> {
        let path = self.state.join(FILE);
        let generation = self
            .generation
            .checked_add(1)
            .ok_or_else(|| crate::Error::new("usage_format", "计量代数超出范围"))?;
        let book = Book {
            version: FORMAT,
            generation,
            roots: std::mem::take(&mut self.roots),
            rows: std::mem::take(&mut self.walk.after),
        };
        let data = serde_json::to_vec(&book)?;
        let old = allocated(&path)?;
        fsutil::write_private_atomic(&path, &data, false, false)?;
        usage.bytes = usage
            .bytes
            .checked_sub(old)
            .ok_or_else(|| crate::Error::new("usage_changed", "项目占用小于原计量记录"))?
            + allocated(&path)?;
        self.generation = generation;
        Ok(())
    }

    pub(in crate::project) fn finish<'a>(
        mut self,
        scan: Scan,
        repo: &'a Repo,
        worktrees: impl Iterator<Item = &'a PathBuf>,
        caches: impl Iterator<Item = &'a PathBuf>,
        publish: bool,
    ) -> Result<(Usage, Value)> {
        let mut usage = scan.finish_with(repo, worktrees, caches, |reader, dir| {
            self.walk.verified_layer(reader, dir, &self.state)
        })?;
        if publish {
            self.publish(&mut usage)?;
        }
        let walk = self.walk;
        let scan = json!({
            "generation":self.generation, "published":publish,
            "read":walk.read, "files_read":walk.files_read, "prefetched":walk.early,
            "discarded":walk.sampled - walk.early, "discarded_files":walk.sampled_files,
            "verified":walk.verified, "reused":walk.reused, "corrected":walk.corrected,
            "partial":walk.changes.values().filter(|c| c.partial).count(),
            "events":walk.changes.values().map(|c| c.events).sum::<usize>(),
            "rescan":walk.changes.values().filter_map(|c| c.gap).collect::<Vec<_>>(),
        });
        Ok((usage, scan))
    }
}
