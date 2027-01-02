//! One directory's names and disk usage, without following symbolic links.
use crate::{EntryType, FileDiskInfo, file_disk_info};
use std::ffi::{OsStr, OsString};
use std::fs::{self, Metadata};
use std::io;
use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

#[cfg(target_os = "macos")]
mod macos;

/// A regular file's identity, permissions and timestamps, without following
/// links. The change time is the inode change time, not the birth time.
#[derive(Debug, Clone, Copy)]
pub struct FileStat {
    pub dev: u64,
    pub ino: u64,
    pub uid: u32,
    pub gid: u32,
    pub owner_execute: bool,
    pub len: u64,
    pub modified: SystemTime,
    pub changed: SystemTime,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DiskMetadata {
    pub kind: EntryType,
    pub disk: FileDiskInfo,
    pub len: u64,
    pub modified: Duration,
}

impl From<&Metadata> for DiskMetadata {
    fn from(meta: &Metadata) -> Self {
        let kind = if meta.is_dir() {
            EntryType::Dir
        } else if meta.is_file() {
            EntryType::File
        } else if meta.is_symlink() {
            EntryType::Symlink
        } else {
            EntryType::Other
        };
        Self {
            kind,
            disk: file_disk_info(meta),
            len: meta.len(),
            modified: meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .unwrap_or_default(),
        }
    }
}

impl DiskMetadata {
    pub fn is_dir(&self) -> bool {
        self.kind == EntryType::Dir
    }
}

/// Keep a disappeared entry distinct from an error enumerating the directory.
pub struct DiskEntry {
    pub name: OsString,
    pub metadata: io::Result<DiskMetadata>,
}

impl DiskEntry {
    fn from_name(dir: &Path, name: OsString) -> Self {
        let metadata = fs::symlink_metadata(dir.join(&name)).map(|meta| DiskMetadata::from(&meta));
        Self { name, metadata }
    }
}

/// Reuse the system-call buffer, never the data from a previous visit.
#[derive(Default)]
pub struct DiskReader {
    #[cfg(target_os = "macos")]
    buffer: Vec<u8>,
}

impl DiskReader {
    /// Visit each name with optional bulk metadata for regular files.
    /// Without a sample the caller must inspect the path as usual. A failed
    /// visit invalidates the entire scan, never replay a partial directory.
    pub fn visit_stats(
        &mut self,
        dir: &Path,
        mut visit: impl FnMut(&OsStr, Option<FileStat>) -> Option<()>,
    ) -> Option<()> {
        #[cfg(target_os = "macos")]
        {
            let mut started = false;
            let result = macos::stats(dir, &mut self.buffer, |name, stat| {
                started = true;
                visit(name, stat)
            });
            if started || result.is_some() {
                return result;
            }
        }
        for entry in fs::read_dir(dir).ok()? {
            visit(&entry.ok()?.file_name(), None)?;
        }
        Some(())
    }

    /// Read names and data lengths in batches where supported. An unavailable
    /// attribute or a rejected record discards the partial result. Callers
    /// must keep all partial work in the supplied accumulator.
    #[cfg(target_os = "macos")]
    pub fn bulk_lengths<T: Default>(
        &mut self,
        dir: &Path,
        add: impl Fn(&mut T, &std::ffi::OsStr, u64) -> Option<()>,
    ) -> Option<T> {
        macos::lengths(dir, &mut self.buffer, add)
    }

    /// Total a directory without collecting ordinary files or their names.
    /// Only directories need names to continue traversal. Skip entries that
    /// disappear during the measurement, but propagate enumeration errors.
    pub fn fold_usage<T: Default>(
        &mut self,
        dir: &Path,
        add: fn(&mut T, Option<OsString>, FileDiskInfo),
    ) -> io::Result<T> {
        self.fold(dir, true, |total, name, meta| add(total, name, meta.disk))
    }

    /// Keep directory and symlink names, and require complete metadata.
    /// Ordinary files contribute their metadata without allocating a name.
    pub fn fold_metadata<T: Default>(
        &mut self,
        dir: &Path,
        add: impl Fn(&mut T, Option<OsString>, DiskMetadata),
    ) -> io::Result<T> {
        self.fold(dir, false, add)
    }

    fn fold<T: Default>(
        &mut self,
        dir: &Path,
        usage_only: bool,
        add: impl Fn(&mut T, Option<OsString>, DiskMetadata),
    ) -> io::Result<T> {
        let named =
            |meta: &DiskMetadata| meta.is_dir() || (!usage_only && meta.kind == EntryType::Symlink);
        #[cfg(target_os = "macos")]
        if let Some(total) = macos::fold(dir, &mut self.buffer, |total, name, metadata| {
            let meta = metadata.ok()?;
            add(total, named(&meta).then(|| name.to_owned()), meta);
            Some(())
        }) {
            return Ok(total);
        }
        let mut total = T::default();
        let entries = match fs::read_dir(dir) {
            Err(e) if usage_only && e.kind() == io::ErrorKind::NotFound => return Ok(total),
            other => other?,
        };
        for entry in entries {
            let entry = entry?;
            let meta = match entry.metadata() {
                Err(e) if usage_only && e.kind() == io::ErrorKind::NotFound => continue,
                other => other?,
            };
            let meta = DiskMetadata::from(&meta);
            let name = named(&meta).then(|| entry.file_name());
            add(&mut total, name, meta);
        }
        Ok(total)
    }

    /// Tree fingerprints depend on the original filename order. Sort the
    /// batch in place or, for individual reads, keep only filenames in memory.
    pub fn read_sorted(
        &mut self,
        dir: &Path,
    ) -> io::Result<impl Iterator<Item = io::Result<DiskEntry>>> {
        #[cfg(target_os = "macos")]
        if let Some(mut entries) = macos::read(dir, &mut self.buffer) {
            entries.sort_unstable_by(|a, b| a.name.cmp(&b.name));
            return Ok(Entries::Batch(entries.into_iter()));
        }
        let mut names: Vec<_> = fs::read_dir(dir)?
            .map(|entry| entry.map(|entry| entry.file_name()))
            .collect();
        names.sort_unstable_by(|a, b| a.as_ref().ok().cmp(&b.as_ref().ok()));
        Ok(Entries::Sorted(dir, names.into_iter()))
    }
}

enum Entries<'a> {
    #[cfg(target_os = "macos")]
    Batch(std::vec::IntoIter<DiskEntry>),
    Sorted(&'a Path, std::vec::IntoIter<io::Result<OsString>>),
}

impl Iterator for Entries<'_> {
    type Item = io::Result<DiskEntry>;

    fn next(&mut self) -> Option<Self::Item> {
        match self {
            #[cfg(target_os = "macos")]
            Self::Batch(entries) => entries.next().map(Ok),
            Self::Sorted(dir, names) => names
                .next()
                .map(|name| name.map(|name| DiskEntry::from_name(dir, name))),
        }
    }
}
