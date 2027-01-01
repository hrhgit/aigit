//! Volume change hints can guide prefetching. Even a complete history is
//! insufficient to prove that a previous measurement is still current.
//! Kept separate so building multiple binaries together never links the
//! FSEvents frameworks into readers which only need directory metadata.
#![cfg(target_os = "macos")]

mod macos;

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};
use std::time::SystemTime;

pub use macos::{Check, Cursor, observe};

pub type Roots = BTreeMap<PathBuf, Cursor>;

#[derive(Default)]
pub struct Observations {
    pub by_root: BTreeMap<PathBuf, Changes>,
    /// Hard links may point into a different root on the same volume.
    pub aliases: BTreeSet<(u64, u64)>,
}

impl Observations {
    /// Unknown paths and gaps count as dirty. A false result only means no
    /// change was reported for this path, including when history is partial.
    pub fn dirty(&self, path: &Path) -> bool {
        path.ancestors()
            .find_map(|a| self.by_root.get(a))
            .is_none_or(|c| c.dirty(path))
    }
}

#[derive(Default)]
pub struct Changes {
    pub gap: Option<&'static str>,
    pub partial: bool,
    pub dirs: HashSet<PathBuf>,
    trees: HashSet<PathBuf>,
    pub events: usize,
    aliases: BTreeSet<(u64, u64)>,
    unknown_alias: bool,
}

impl Changes {
    pub fn gap(reason: &'static str) -> Self {
        Self {
            gap: Some(reason),
            ..Self::default()
        }
    }

    fn invalidate(&mut self, reason: &'static str) {
        self.gap = Some(reason);
    }

    pub fn dirty(&self, path: &Path) -> bool {
        self.gap.is_some()
            || self.dirs.contains(path)
            || (!self.trees.is_empty() && path.ancestors().any(|a| self.trees.contains(a)))
    }
}

/// Device, inode and last modification time of a real directory.
pub fn stamp(dir: &Path) -> io::Result<((u64, u64), SystemTime)> {
    let meta = fs::symlink_metadata(dir)?;
    if !meta.is_dir() {
        return Err(io::ErrorKind::NotADirectory.into());
    }
    let (dev, id, _) = aigit_fs::file_disk_info(&meta)
        .hardlink
        .ok_or(io::ErrorKind::Unsupported)?;
    Ok(((dev, id), meta.modified()?))
}

/// Reuse checked parents only within one prefetch pass. The caller supplies
/// a root already observed as a real directory on the indicated device.
pub struct CheckedDirectories<'a> {
    root: &'a Path,
    device: u64,
    checked: HashSet<&'a Path>,
}

impl<'a> CheckedDirectories<'a> {
    pub fn new(root: &'a Path, device: u64) -> Self {
        Self {
            root,
            device,
            checked: HashSet::from([root]),
        }
    }

    /// Reject paths outside the root, symlinked parents and other volumes.
    /// An identity and timestamp match permits prefetch, not unverified reuse.
    pub fn matches(&mut self, dir: &'a Path, id: (u64, u64), modified: SystemTime) -> bool {
        let Ok(relative) = dir.strip_prefix(self.root) else {
            return false;
        };
        if id.0 != self.device
            || relative
                .components()
                .any(|part| !matches!(part, Component::Normal(_)))
        {
            return false;
        }
        if dir != self.root {
            let mut parents = dir
                .ancestors()
                .skip(1)
                .take_while(|p| !self.checked.contains(p))
                .collect::<Vec<_>>();
            while let Some(parent) = parents.pop() {
                if !stamp(parent).is_ok_and(|(id, _)| id.0 == self.device) {
                    return false;
                }
                self.checked.insert(parent);
            }
        }
        let Ok((current, time)) = stamp(dir) else {
            return false;
        };
        if current != id {
            return false;
        }
        self.checked.insert(dir);
        time == modified
    }
}
