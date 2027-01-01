//! Compare the actual worktree with a plain index, checking ignored files.
mod excludes;
use super::PlainIndex;
use excludes::Excludes;
use gix::bstr::ByteSlice;
use gix::index::entry::{Mode, Stat};
use gix::index::fs::Metadata;
use std::fs;
use std::path::Path;

impl PlainIndex {
    pub fn verify_files(&self, root: &Path, common: &Path, second: u64) -> Option<()> {
        let mut excludes = Excludes::default();
        let mut seen = vec![false; self.0.entries().len()];
        let mut dirs = vec![(root.to_owned(), String::new())];
        while let Some((dir, mut path)) = dirs.pop() {
            let prefix = path.len();
            for item in fs::read_dir(dir).ok()? {
                let item = item.ok()?;
                let name = item.file_name();
                let name = name.to_str()?;
                if prefix == 0 && name == ".git" {
                    continue;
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
                let file = item.path();
                let meta = Metadata::from_path_no_follow(&file).ok()?;
                if meta.is_dir() {
                    path.push('/');
                    if self.0.prefixed_entries(path.as_bytes().as_bstr()).is_none()
                        && excludes.ignored(root, common, &path[..path.len() - 1], true)?
                    {
                        continue;
                    }
                    // An otherwise empty directory can contain only ignored
                    // leaves (e.g. a repository-local plugin installation).
                    dirs.push((file, path.clone()));
                    continue;
                }
                let Ok(pos) = self.0.entry_index_by_path(path.as_bytes().as_bstr()) else {
                    if !excludes.ignored(root, common, &path, false)? {
                        return None;
                    }
                    continue;
                };
                let entry = &self.0.entries()[pos];
                if seen[pos]
                    || !meta.is_file()
                    || meta.is_executable() != (entry.mode == Mode::FILE_EXECUTABLE)
                    || meta.len() != u64::from(entry.stat.size)
                    || Stat::from_fs(&meta).ok()? != entry.stat
                {
                    return None;
                }
                // Even a matching stat is inconclusive in the index's tick.
                if entry.stat.size == 0 || u64::from(entry.stat.mtime.secs) >= second {
                    let data = fs::read(file).ok()?;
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
            }
        }
        seen.into_iter().all(|s| s).then_some(())
    }
}
