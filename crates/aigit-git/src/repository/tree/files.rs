//! Compare the actual worktree with a plain index, checking ignored files.
mod excludes;
use super::PlainIndex;
use aigit_fs::{DiskReader, FileStat};
use excludes::Excludes;
use gix::bstr::ByteSlice;
use gix::index::entry::{Mode, Stat};
use gix::index::fs::Metadata;
use std::fs;
use std::path::Path;

enum Sample {
    Bulk(FileStat),
    Individual(Metadata),
}

impl Sample {
    fn regular_file(self) -> Option<(bool, u64, Stat)> {
        match self {
            Self::Individual(m) if m.is_file() => {
                Some((m.is_executable(), m.len(), Stat::from_fs(&m).ok()?))
            }
            Self::Individual(_) => None,
            Self::Bulk(m) => {
                // Git stores only the low 32 bits. Check the full length too.
                let stat = Stat {
                    mtime: m.modified.try_into().ok()?,
                    ctime: m.changed.try_into().ok()?,
                    dev: m.dev as u32,
                    ino: m.ino as u32,
                    uid: m.uid,
                    gid: m.gid,
                    size: m.len as u32,
                };
                Some((m.owner_execute, m.len, stat))
            }
        }
    }
}

impl PlainIndex {
    pub fn verify_files(&self, root: &Path, common: &Path, second: u64) -> Option<()> {
        let mut reader = DiskReader::default();
        let mut excludes = Excludes::default();
        let mut seen = vec![false; self.0.entries().len()];
        let mut dirs = vec![(root.to_owned(), String::new())];
        while let Some((dir, mut path)) = dirs.pop() {
            let prefix = path.len();
            reader.visit_stats(&dir, |name, bulk| {
                let name = name.to_str()?;
                if prefix == 0 && name == ".git" {
                    return Some(());
                }
                // Git can normalize directory entries on macOS. An additional
                // spelling could be a new path, and nested repos are special.
                if !name.is_ascii()
                    || name.eq_ignore_ascii_case(".git")
                    || name.eq_ignore_ascii_case(".gitattributes")
                {
                    return None;
                }
                path.truncate(prefix);
                path.push_str(name);
                let sample = match bulk {
                    Some(stat) => Sample::Bulk(stat),
                    None => {
                        Sample::Individual(Metadata::from_path_no_follow(&dir.join(name)).ok()?)
                    }
                };
                if matches!(&sample, Sample::Individual(m) if m.is_dir()) {
                    path.push('/');
                    if self.0.prefixed_entries(path.as_bytes().as_bstr()).is_none()
                        && excludes.ignored(root, common, &path[..path.len() - 1], true)?
                    {
                        return Some(());
                    }
                    // An otherwise empty directory can contain only ignored
                    // leaves (e.g. a repository-local plugin installation).
                    dirs.push((dir.join(name), path.clone()));
                    return Some(());
                }
                let Ok(pos) = self.0.entry_index_by_path(path.as_bytes().as_bstr()) else {
                    return excludes.ignored(root, common, &path, false)?.then_some(());
                };
                let entry = &self.0.entries()[pos];
                let (executable, len, stat) = sample.regular_file()?;
                if seen[pos]
                    || executable != (entry.mode == Mode::FILE_EXECUTABLE)
                    || len != u64::from(entry.stat.size)
                    || stat != entry.stat
                {
                    return None;
                }
                // Even a matching stat is inconclusive in the index's tick.
                if entry.stat.size == 0 || u64::from(entry.stat.mtime.secs) >= second {
                    let data = fs::read(dir.join(name)).ok()?;
                    if data.contains(&b'\r')
                        || gix::objs::compute_hash(
                            self.0.object_hash(),
                            gix::objs::Kind::Blob,
                            &data,
                        )
                        .ok()?
                            != entry.id
                    {
                        return None;
                    }
                }
                seen[pos] = true;
                Some(())
            })?;
        }
        seen.into_iter().all(|s| s).then_some(())
    }
}
