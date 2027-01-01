//! Check the no-change case of `git add -A`. A single unknown file,
//! directory or entry leaves the entire operation to Git.
mod excludes;

use super::{Git, PlainIndex, parse_bool, policy};
use excludes::Excludes;
use gix::bstr::ByteSlice;
use gix::index::entry::{Mode, Stat};
use gix::index::fs::Metadata;
use std::fs;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

/// Every entry matched before checkout. Consume this sample at most once.
pub struct VerifiedWorktree {
    plain: PlainIndex,
    start: SystemTime,
}

impl Git {
    /// No conversion of LF-only files. With `autocrlf=input`, a file with
    /// CRs still has to go through Git. Check local attributes when walking.
    fn plain_files(&self) -> Option<()> {
        if !self.ordinary_index_writes() {
            return None;
        }
        self.inside(|lib| {
            for (key, value) in lib.config_entries("core")? {
                match key.as_str() {
                    "core.attributesfile" | "core.eol" | "core.safecrlf" => return None,
                    "core.autocrlf"
                        if parse_bool(value.as_deref()) != Some(false)
                            && !value.is_some_and(|v| v.eq_ignore_ascii_case("input")) =>
                    {
                        return None;
                    }
                    _ => {}
                }
            }
            Some(())
        })?;
        policy::no_external_attributes(self)
    }

    /// The entire worktree equals the index, which in turn describes
    /// `expected`. Ignored extras require the caller to verify the real
    /// index matches the same tree to rule out a forced add.
    pub fn unchanged_worktree(&self, index: &Path, expected: &str) -> Option<VerifiedWorktree> {
        self.plain_files()?;
        let modified = index.metadata().ok()?.modified().ok()?;
        let second = modified.duration_since(UNIX_EPOCH).ok()?.as_secs();
        let plain = self.plain_index(&fs::read(index).ok()?)?;
        if !plain.matches_tree(expected) {
            return None;
        }
        let start = SystemTime::now();
        plain.verify_files(self.work.as_deref()?, &self.common, second)?;
        Some(VerifiedWorktree { plain, start })
    }
}

impl PlainIndex {
    fn verify_files(&self, root: &Path, common: &Path, second: u64) -> Option<()> {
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

/// All changed paths are ordinary files and the complete resulting index
/// matches the intended tree. No blobs need to be kept alive between writes.
pub struct PreparedCheckout(VerifiedWorktree);

fn ordinary_parent(root: &Path, path: &str) -> Option<()> {
    let mut dir = root.to_path_buf();
    for part in path.split('/') {
        if !dir.symlink_metadata().ok()?.is_dir()
            || !matches!(dir.join(".gitattributes").symlink_metadata(), Err(e) if e.kind() == std::io::ErrorKind::NotFound)
        {
            return None;
        }
        dir.push(part);
    }
    Some(())
}

impl VerifiedWorktree {
    /// Entries in the original sorted prefix are still searchable as new
    /// paths are appended. Sort only once after the final insertion.
    pub fn prepare<'a>(
        mut self,
        git: &Git,
        changes: impl Iterator<Item = (&'a str, Option<&'a str>, &'a str)>,
        tree: &str,
    ) -> Option<PreparedCheckout> {
        let state = &mut self.plain.0;
        if state.version() != gix::index::Version::V2 {
            return None;
        }
        let count = state.entries().len();
        let root = git.work.as_deref()?;
        for (path, before, after) in changes {
            if !path.is_ascii() {
                return None;
            }
            for part in path.split('/') {
                gix::validate::path::component(part.as_bytes().as_bstr(), None, Default::default())
                    .ok()?;
                if part.eq_ignore_ascii_case(".gitattributes") {
                    return None;
                }
            }
            let raw = path.as_bytes().as_bstr();
            let new = gix::ObjectId::from_hex(after.as_bytes()).ok()?;
            let pos = state.entry_index_by_path_and_stage_bounded(
                raw,
                gix::index::entry::Stage::Unconflicted,
                count,
            );
            match (pos, before) {
                (Some(i), Some(old)) => {
                    let entry = &mut state.entries_mut()[i];
                    if entry.mode != Mode::FILE
                        || entry.id != gix::ObjectId::from_hex(old.as_bytes()).ok()?
                    {
                        return None;
                    }
                    // A clean CRLF worktree with autocrlf=input has the
                    // size of the on-disk file in the stat cache, but an
                    // LF blob. Let Git handle that entire batch before the
                    // first write, instead of treating it as a late edit.
                    let header = git.inside(|lib| lib.repo.try_find_header(entry.id).ok()?)?;
                    if header.kind() != gix::objs::Kind::Blob
                        || header.size() != u64::from(entry.stat.size)
                    {
                        return None;
                    }
                    entry.id = new;
                }
                (None, None) => {
                    // Directory creation and file/directory swaps belong to Git.
                    ordinary_parent(root, path)?;
                    state.dangerously_push_entry(
                        Stat::default(),
                        new,
                        gix::index::entry::Flags::empty(),
                        Mode::FILE,
                        raw,
                    );
                }
                _ => return None,
            }
        }
        if state.entries().len() != count {
            state.sort_entries();
            state.verify_entries().ok()?;
        }
        self.plain
            .matches_tree(tree)
            .then_some(PreparedCheckout(self))
    }
}

impl PreparedCheckout {
    pub fn contents(&self, git: &Git, path: &str) -> Option<Vec<u8>> {
        let entry = self.0.plain.0.entry_by_path(path.as_bytes().as_bstr())?;
        let new = entry.id;
        git.inside(|lib| {
            let obj = lib.repo.find_object(new).ok()?;
            if obj.kind != gix::objs::Kind::Blob
                || obj.data.contains(&b'\r')
                || gix::objs::compute_hash(new.kind(), obj.kind, &obj.data).ok()? != new
            {
                return None;
            }
            Some(obj.detach().data)
        })
    }

    /// Recheck immediately before each installation. An editor may have
    /// saved after the scan, even without changing the stat data.
    pub fn original_matches(&self, git: &Git, path: &str, before: Option<&str>) -> bool {
        self.check_original(git, path, before).is_some()
    }

    fn check_original(&self, git: &Git, path: &str, before: Option<&str>) -> Option<()> {
        git.plain_files()?;
        let root = git.work.as_deref()?;
        let entry = self.0.plain.0.entry_by_path(path.as_bytes().as_bstr())?;
        ordinary_parent(root, path)?;
        let path = root.join(path);
        let Some(before) = before else {
            return matches!(path.symlink_metadata(), Err(e) if e.kind() == std::io::ErrorKind::NotFound).then_some(());
        };
        let old = gix::ObjectId::from_hex(before.as_bytes()).ok()?;
        let matches = || {
            let meta = Metadata::from_path_no_follow(&path).ok()?;
            (meta.is_file() && !meta.is_executable() && Stat::from_fs(&meta).ok()? == entry.stat)
                .then_some(())
        };
        matches()?;
        let data = fs::read(&path).ok()?;
        if gix::objs::compute_hash(old.kind(), gix::objs::Kind::Blob, &data).ok()? != old {
            return None;
        }
        matches()
    }

    /// Never reopen the destination by name. A later save may have put
    /// another file there. Take both the stat and cutoff from the same read.
    pub fn record(&mut self, path: &str, written: &fs::File) -> Option<()> {
        let state = &mut self.0.plain.0;
        let pos = state.entry_index_by_path(path.as_bytes().as_bstr()).ok()?;
        let meta = Metadata::from_file(written).ok()?;
        state.entries_mut()[pos].stat = Stat::from_fs(&meta).ok()?;
        self.0.start = self.0.start.min(meta.modified()?);
        Some(())
    }

    pub fn updated_index(self) -> Option<(Vec<u8>, SystemTime)> {
        let state = &self.0.plain.0;
        let mut bytes = Vec::new();
        state
            .write_to(
                &mut bytes,
                gix::index::write::Options {
                    extensions: gix::index::write::Extensions::None,
                    skip_hash: false,
                },
            )
            .ok()?;
        let mut digest = gix::hash::hasher(state.object_hash());
        digest.update(&bytes);
        bytes.extend_from_slice(digest.try_finalize().ok()?.as_bytes());
        // Every earlier racy entry was hashed. Keep all concurrent writes,
        // including the replacements, inside the next racy interval.
        Some((bytes, self.0.start))
    }
}
