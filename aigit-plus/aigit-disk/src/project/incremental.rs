//! Per-directory charges and volume history. Only the diagnostic pass
//! trusts an unverified row, and it compares with a separate full pass.
mod book;
mod compare;
mod macos;
mod production;
pub(super) use production::Round;

use super::Directory;
use aigit_plugin_kit::platform::{self, DiskReader};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};
use std::time::SystemTime;

pub use compare::compare_usage;

#[derive(Default)]
struct Changes {
    gap: Option<&'static str>,
    partial: bool,
    dirs: HashSet<PathBuf>,
    trees: HashSet<PathBuf>,
    events: usize,
    aliases: BTreeSet<(u64, u64)>,
    unknown_alias: bool,
}

impl Changes {
    fn gap(reason: &'static str) -> Self {
        Self {
            gap: Some(reason),
            ..Self::default()
        }
    }

    fn invalidate(&mut self, reason: &'static str) {
        self.gap = Some(reason);
    }

    fn dirty(&self, path: &Path) -> bool {
        self.gap.is_some()
            || self.dirs.contains(path)
            || (!self.trees.is_empty() && path.ancestors().any(|a| self.trees.contains(a)))
    }
}

type Rows = BTreeMap<PathBuf, Row>;
type Roots = BTreeMap<PathBuf, macos::Cursor>;

/// A layer never supplies subdirectory sizes or file identities for the new
/// round. Recheck real children without traversing a cached symlink or mount.
#[derive(PartialEq, Eq, Serialize, Deserialize)]
struct Row {
    id: (u64, u64),
    modified: SystemTime,
    unique: u64,
    entries: u64,
    // The enclosing interval may contain IDs not owned by this layer.
    // Such holes can only cause extra reads.
    file_ids: Option<(u64, u64)>,
    children: Vec<String>,
}

fn stamp(dir: &Path) -> io::Result<((u64, u64), SystemTime)> {
    let meta = fs::symlink_metadata(dir)?;
    if !meta.is_dir() {
        return Err(io::ErrorKind::NotADirectory.into());
    }
    let (dev, id, _) = platform::file_disk_info(&meta)
        .hardlink
        .ok_or(io::ErrorKind::Unsupported)?;
    Ok(((dev, id), meta.modified()?))
}

impl Row {
    fn affected(&self, aliases: &BTreeSet<(u64, u64)>) -> bool {
        let Some((lo, hi)) = self.file_ids else {
            return self.entries != 0;
        };
        let dev = self.id.0;
        lo > hi || aliases.range((dev, lo)..=(dev, hi)).next().is_some()
    }

    fn restore(&self, dir: &Path) -> Option<Directory> {
        let mut layer = Directory::default();
        layer.files.unique = self.unique;
        for name in &self.children {
            if !matches!(Path::new(name).components().next(), Some(Component::Normal(n)) if n == name.as_str())
            {
                return None;
            }
            let meta = fs::symlink_metadata(dir.join(name)).ok()?;
            if !meta.is_dir() {
                return None;
            }
            layer.add(Some(name.into()), platform::file_disk_info(&meta));
        }
        Some(layer)
    }
}

#[derive(Default)]
struct Walk {
    before: Rows,
    prefetched: std::collections::HashMap<PathBuf, Counted>,
    verified: usize,
    corrected: usize,
    early: usize,
    sampled: usize,
    sampled_files: u64,
    changes: BTreeMap<PathBuf, Changes>,
    aliases: BTreeSet<(u64, u64)>,
    after: Rows,
    read: usize,
    reused: usize,
    files_read: u64,
    files_saved: u64,
    // Keep rows with shared files out of the book. A write through another
    // name may not be reported for this directory.
    shared: usize,
}

#[derive(Default)]
struct Counted {
    file_ids: Option<(u64, u64)>,
    layer: Directory,
    files: u64,
}

impl Counted {
    fn add(&mut self, name: Option<std::ffi::OsString>, info: platform::FileDiskInfo) {
        if name.is_none() {
            self.files += 1;
            if let Some((_, id, _)) = info.hardlink {
                let (low, high) = self.file_ids.get_or_insert((id, id));
                *low = (*low).min(id);
                *high = (*high).max(id);
            }
        }
        self.layer.add(name, info);
    }
}

impl Walk {
    fn reusable(&self, dir: &Path) -> bool {
        dir.ancestors()
            .find_map(|a| self.changes.get(a))
            .is_some_and(|c| !c.dirty(dir))
    }

    fn layer(
        &mut self,
        reader: &mut DiskReader,
        dir: &Path,
        state: &Path,
    ) -> io::Result<Directory> {
        let fixed = !dir.starts_with(state);
        let (id, modified) = stamp(dir)?;
        if fixed
            && let Some(row) = self.before.remove(dir)
            && self.reusable(dir)
            && row.id == id
            && row.modified == modified
            && !row.affected(&self.aliases)
            && let Some(layer) = row.restore(dir)
        {
            self.reused += 1;
            self.files_saved += row.entries;
            self.after.insert(dir.to_owned(), row);
            return Ok(layer);
        }

        let current = reader.fold_usage(dir, Counted::add)?;
        Ok(self.record(dir, fixed, id, modified, current, None))
    }

    fn record(
        &mut self,
        dir: &Path,
        fixed: bool,
        id: (u64, u64),
        modified: SystemTime,
        current: Counted,
        previous: Option<Row>,
    ) -> Directory {
        let Counted {
            layer,
            files,
            file_ids,
        } = current;
        self.read += 1;
        self.files_read += files;
        if let Some(row) = previous {
            self.verified += 1;
            if layer.files.links.is_empty()
                && row.unique == layer.files.unique
                && row.entries == files
                && row.file_ids == file_ids
                && row.children.len() == layer.subdirs.len()
                && layer.subdirs.iter().all(|(name, _)| {
                    name.to_str().is_some_and(|name| {
                        row.children
                            .binary_search_by(|old| old.as_str().cmp(name))
                            .is_ok()
                    })
                })
            {
                // Reuse the names and charge after checking the complete layer.
                // Current directory metadata comes from the same observation.
                self.reused += 1;
                self.after.insert(dir.to_owned(), row);
                return layer;
            }
            self.corrected += 1;
        }
        if !layer.files.links.is_empty() {
            self.shared += 1;
        } else if fixed
            && dir.to_str().is_some()
            && let Some(mut children) = layer
                .subdirs
                .iter()
                .map(|(name, _)| name.to_str().map(str::to_owned))
                .collect::<Option<Vec<_>>>()
        {
            children.sort_unstable();
            let fresh = Row {
                id,
                modified,
                unique: layer.files.unique,
                entries: files,
                file_ids,
                children,
            };
            self.after.insert(dir.to_owned(), fresh);
        }
        layer
    }
}

#[cfg(test)]
mod tests;
