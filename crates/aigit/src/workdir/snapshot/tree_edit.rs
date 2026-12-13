//! Direct path-scoped tree editing for `publish --path` without reading,
//! copying, or rewriting `aigit-index`.
//!
//! Starts from the trusted previous version tree (`last_tree`) and edits only
//! the ancestor tree objects along the named paths (`O(depth + |paths|)`),
//! keeping full git parity for ignores, force-added files, `.gitattributes`,
//! symlinks, file-mode bits, file<->dir swaps, and embedded repositories.
use super::ignore::path_is_strictly_under;
use super::walk::{
    WalkAcc, WalkKind, check_wt_on_err, embedded_repo_head, file_mode_for, is_embedded_repo,
};
use crate::workdir::WorkDir;
use aigit_core::error::Result;
use aigit_core::platform::{self, failpoint};
use aigit_core::{ExistingEntry, TreeEdit, TreeEditor, TreeMode};
use std::collections::HashSet;
use std::fs::{self, Metadata};
use std::path::{Path, PathBuf};

enum DiskKind {
    Missing,
    File(Metadata),
    Symlink,
    Dir,
    Other,
}

struct ClassifiedSpec<'a> {
    raw: &'a [u8],
    rel: &'a Path,
    disk: DiskKind,
    prev: Option<ExistingEntry>,
}

struct ClassifiedSpecs<'a> {
    items: Vec<ClassifiedSpec<'a>>,
    ignored: HashSet<Vec<u8>>,
}

struct SnapCtx<'a> {
    prev_tree: &'a str,
    head_tree: Option<&'a str>,
    file_mode: bool,
    base_raw_ok: bool,
}

fn set_if_changed(
    raw: &[u8],
    prev: Option<&ExistingEntry>,
    mode: TreeMode,
    oid: String,
) -> Option<(Vec<u8>, TreeEdit)> {
    let same = matches!(
        prev,
        Some(ExistingEntry::File { mode: pm, oid: po }) if *pm == mode && *po == oid
    );
    (!same).then(|| (raw.to_vec(), TreeEdit::Set { mode, oid }))
}

impl WorkDir {
    fn collect_dir_replace(
        &self,
        editor: &mut TreeEditor<'_>,
        ctx: &SnapCtx<'_>,
        dir_bytes: &[u8],
        rel_dir: &Path,
    ) -> Result<Vec<(Vec<u8>, TreeMode, String)>> {
        let mut acc = WalkAcc {
            entries: Vec::new(),
            saw_gitattributes: self.has_gitattributes_in_ancestors(rel_dir),
        };
        self.walk_dir_entries(
            editor,
            ctx.head_tree,
            &self.root.join(rel_dir),
            dir_bytes,
            b"",
            &mut acc,
        )?;
        let all_full: Vec<Vec<u8>> = acc.entries.iter().map(|e| e.rel_full.clone()).collect();
        let ignored = self.filter_effectively_ignored(&all_full)?;
        let raw_ok = ctx.base_raw_ok && !acc.saw_gitattributes;
        let mut result = Vec::with_capacity(acc.entries.len());
        for item in acc.entries {
            if ignored.contains(&item.rel_full) {
                continue;
            }
            match item.kind {
                WalkKind::File(meta) => {
                    let prev = (!ctx.file_mode)
                        .then(|| editor.lookup(ctx.prev_tree, &item.rel_full))
                        .transpose()?
                        .flatten();
                    let mode = file_mode_for(&meta, prev.as_ref(), ctx.file_mode);
                    let oid =
                        self.git
                            .hash_worktree_file(&item.rel_full, &item.disk_path, raw_ok)?;
                    result.push((item.rel_sub, mode, oid));
                }
                WalkKind::Symlink => {
                    let target = fs::read_link(&item.disk_path)?;
                    let bytes = platform::path_bytes(target.as_os_str())?;
                    let oid = self.git.write_blob_bytes(&bytes)?;
                    result.push((item.rel_sub, TreeMode::Link, oid));
                }
                WalkKind::EmbeddedRepo => {
                    if let Some(oid) = embedded_repo_head(&self.git, &item.disk_path)? {
                        result.push((item.rel_sub, TreeMode::Commit, oid));
                    }
                }
            }
        }
        Ok(result)
    }

    /// Classify each `--path` spec against disk and `prev_tree`.
    /// Returns `Ok(None)` if any path requires a full-scan fallback.
    fn classify_specs<'a>(
        &self,
        editor: &mut TreeEditor<'_>,
        prev_tree: &str,
        specs: &'a [(Vec<u8>, PathBuf)],
    ) -> Result<Option<ClassifiedSpecs<'a>>> {
        let mut items = Vec::with_capacity(specs.len());
        let mut non_dir_present = Vec::new();
        for (raw, rel) in specs {
            let disk_path = self.root.join(rel);
            let disk = match fs::symlink_metadata(&disk_path) {
                Ok(meta) => {
                    let ft = meta.file_type();
                    if ft.is_symlink() {
                        DiskKind::Symlink
                    } else if ft.is_file() {
                        DiskKind::File(meta)
                    } else if ft.is_dir() {
                        DiskKind::Dir
                    } else {
                        DiskKind::Other
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => DiskKind::Missing,
                Err(e) => {
                    self.ensure_worktree()?;
                    return Err(e.into());
                }
            };
            let prev = check_wt_on_err(self, editor.lookup(prev_tree, raw))?;
            match &disk {
                DiskKind::Other => return Ok(None),
                DiskKind::Missing if prev.is_none() => return Ok(None),
                DiskKind::File(_) | DiskKind::Symlink => non_dir_present.push(raw.clone()),
                DiskKind::Missing | DiskKind::Dir => {}
            }
            items.push(ClassifiedSpec {
                raw,
                rel,
                disk,
                prev,
            });
        }
        let ignored = check_wt_on_err(self, self.filter_effectively_ignored(&non_dir_present))?;
        for item in &items {
            if matches!(item.disk, DiskKind::File(_) | DiskKind::Symlink)
                && ignored.contains(item.raw)
                && item.prev.is_none()
            {
                return Ok(None);
            }
        }
        Ok(Some(ClassifiedSpecs { items, ignored }))
    }

    fn edit_for_spec(
        &self,
        editor: &mut TreeEditor<'_>,
        ctx: &SnapCtx<'_>,
        item: ClassifiedSpec<'_>,
        ignored: &HashSet<Vec<u8>>,
    ) -> Result<Option<(Vec<u8>, TreeEdit)>> {
        let disk_path = self.root.join(item.rel);
        match item.disk {
            DiskKind::Missing => Ok(Some((item.raw.to_vec(), TreeEdit::Remove))),
            DiskKind::Symlink | DiskKind::File(_) if ignored.contains(item.raw) => {
                Ok(Some((item.raw.to_vec(), TreeEdit::Remove)))
            }
            DiskKind::Symlink => {
                let target = check_wt_on_err(self, fs::read_link(&disk_path).map_err(Into::into))?;
                let bytes = platform::path_bytes(target.as_os_str())?;
                let oid = check_wt_on_err(self, self.git.write_blob_bytes(&bytes))?;
                Ok(set_if_changed(
                    item.raw,
                    item.prev.as_ref(),
                    TreeMode::Link,
                    oid,
                ))
            }
            DiskKind::File(meta) => {
                let mode = file_mode_for(&meta, item.prev.as_ref(), ctx.file_mode);
                let raw_ok = ctx.base_raw_ok && !self.has_gitattributes_in_ancestors(item.rel);
                let oid = check_wt_on_err(
                    self,
                    self.git.hash_worktree_file(item.raw, &disk_path, raw_ok),
                )?;
                Ok(set_if_changed(item.raw, item.prev.as_ref(), mode, oid))
            }
            DiskKind::Dir => {
                if is_embedded_repo(&disk_path) {
                    let oid = check_wt_on_err(self, embedded_repo_head(&self.git, &disk_path))?;
                    return Ok(oid.map(|oid| {
                        (
                            item.raw.to_vec(),
                            TreeEdit::Set {
                                mode: TreeMode::Commit,
                                oid,
                            },
                        )
                    }));
                }
                let sub = check_wt_on_err(
                    self,
                    self.collect_dir_replace(editor, ctx, item.raw, item.rel),
                )?;
                Ok(Some((item.raw.to_vec(), TreeEdit::ReplaceDir(sub))))
            }
            DiskKind::Other => Ok(None),
        }
    }

    /// Direct tree-editing snapshot for `SnapshotScope::UserPaths` (no `.` spec).
    /// Returns `Ok(None)` when a named path requires falling back to a full scan
    /// (missing unindexed path, newly added ignored path, or special file type).
    pub(super) fn snapshot_tree_paths(
        &mut self,
        prev_tree: &str,
        specs: &[(Vec<u8>, PathBuf)],
        fp: Option<&str>,
    ) -> Result<Option<String>> {
        let git = self.git.clone();
        let mut editor = TreeEditor::new(&git);
        let Some(ClassifiedSpecs { items, ignored }) =
            self.classify_specs(&mut editor, prev_tree, specs)?
        else {
            return Ok(None);
        };
        let head_tree = if items.iter().any(|i| matches!(i.disk, DiskKind::Dir)) {
            self.head_opt()?.map(|h| self.git.tree_of(&h)).transpose()?
        } else {
            None
        };
        let ctx = SnapCtx {
            prev_tree,
            head_tree: head_tree.as_deref(),
            file_mode: self
                .git
                .config_bool("core.fileMode", platform::DEFAULT_FILE_MODE),
            base_raw_ok: check_wt_on_err(self, self.raw_blob_ok_base())?,
        };
        let mut edits = Vec::new();
        let mut covered: Vec<Vec<u8>> = Vec::new();
        for item in items {
            if covered.iter().any(|p| path_is_strictly_under(item.raw, p)) {
                continue;
            }
            if matches!(item.disk, DiskKind::Missing | DiskKind::Dir) {
                covered.push(item.raw.to_vec());
            }
            if let Some(edit) = self.edit_for_spec(&mut editor, &ctx, item, &ignored)? {
                edits.push(edit);
            }
        }

        self.clear_index_snapshot()?;
        self.ensure_worktree()?;
        let tree = if edits.is_empty() {
            prev_tree.to_string()
        } else {
            check_wt_on_err(self, editor.apply(prev_tree, &edits))?
        };
        if let Some(name) = fp {
            failpoint(name);
        }
        Ok(Some(tree))
    }
}
