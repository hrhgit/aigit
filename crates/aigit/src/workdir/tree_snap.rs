//! Direct path-scoped tree editing for `publish --path` without reading,
//! copying, or rewriting `aigit-index`.
//!
//! Starts from the trusted previous version tree (`last_tree`) and edits only
//! the ancestor tree objects along the named paths (`O(depth + |paths|)`),
//! keeping full git parity for ignores, force-added files, `.gitattributes`,
//! symlinks, file-mode bits, file<->dir swaps, and embedded repositories.
use super::WorkDir;
use super::snapshot::check_wt_on_err;
use aigit_core::error::{Result, err};
use aigit_core::platform::{self, TildePath};
use aigit_core::store::failpoint;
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

enum WalkKind {
    File(Metadata),
    Symlink,
    EmbeddedRepo,
}

struct WalkEntry {
    rel_full: Vec<u8>,
    rel_sub: Vec<u8>,
    disk_path: PathBuf,
    kind: WalkKind,
}

struct WalkAcc {
    entries: Vec<WalkEntry>,
    saw_gitattributes: bool,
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

fn file_has_rules(path: &Path) -> bool {
    let Ok(bytes) = fs::read(path) else {
        return false;
    };
    bytes.split(|&b| b == b'\n').any(|line| {
        let rest = line.trim_ascii_start();
        !rest.is_empty() && !rest.starts_with(b"#")
    })
}

fn join_git_path(prefix: &[u8], name: &[u8]) -> Vec<u8> {
    if prefix.is_empty() {
        return name.to_vec();
    }
    let mut out = Vec::with_capacity(prefix.len() + 1 + name.len());
    out.extend_from_slice(prefix);
    out.push(b'/');
    out.extend_from_slice(name);
    out
}

fn parse_nul_bytes(stdout: &[u8]) -> HashSet<Vec<u8>> {
    stdout
        .split(|&b| b == 0)
        .filter(|p| !p.is_empty())
        .map(<[u8]>::to_vec)
        .collect()
}

fn embedded_repo_head(git: &aigit_core::Git, dir: &Path) -> Result<Option<String>> {
    let out = git.at(dir).exec(
        &["rev-parse", "--verify", "--quiet", "HEAD^{commit}"],
        &[],
        None,
    )?;
    Ok((out.code == 0)
        .then(|| out.stdout.trim().to_string())
        .filter(|s| !s.is_empty()))
}

impl WorkDir {
    /// Whether raw file bytes can be hashed as git blobs directly (no
    /// `core.autocrlf`, `core.eol`, repo `info/attributes`, or global attributes).
    fn raw_blob_ok_base(&self) -> Result<bool> {
        if let Some(autocrlf) = self.git.config("core.autocrlf")?
            && !autocrlf.eq_ignore_ascii_case("false")
        {
            return Ok(false);
        }
        if self.git.config("core.eol")?.is_some() {
            return Ok(false);
        }
        if file_has_rules(&self.git.common.join("info").join("attributes")) {
            return Ok(false);
        }
        if let Some(attr_cfg) = self.git.config("core.attributesFile")? {
            let resolved = match platform::expand_tilde(&attr_cfg) {
                TildePath::Plain => Some(PathBuf::from(attr_cfg)),
                TildePath::Home(p) => p,
                TildePath::OtherUser => return Ok(false),
            };
            if resolved.is_none_or(|p| file_has_rules(&p)) {
                return Ok(false);
            }
        } else {
            let xdg = std::env::var_os("XDG_CONFIG_HOME")
                .filter(|v| !v.is_empty())
                .map(PathBuf::from)
                .or_else(|| platform::home_dir().map(|h| h.join(".config")));
            if let Some(xdg) = xdg
                && file_has_rules(&xdg.join("git").join("attributes"))
            {
                return Ok(false);
            }
        }
        Ok(true)
    }

    fn has_gitattributes_in_ancestors(&self, rel: &Path) -> bool {
        if self.root.join(".gitattributes").exists() {
            return true;
        }
        let mut cur = self.root.clone();
        if let Some(parent) = rel.parent() {
            for comp in parent.components() {
                cur.push(comp);
                if cur.join(".gitattributes").exists() {
                    return true;
                }
            }
        }
        false
    }

    /// Run `git check-ignore` with NUL-delimited raw paths (`--no-index` skips `.git/index`).
    /// Prepends `./` so literal filenames starting with `:` (like `:(glob)foo`) are not
    /// parsed as pathspec magic by `git check-ignore`.
    fn check_ignore_raw(&self, paths: &[Vec<u8>], no_index: bool) -> Result<HashSet<Vec<u8>>> {
        if paths.is_empty() {
            return Ok(HashSet::new());
        }
        let mut input = Vec::new();
        for p in paths {
            input.extend_from_slice(b"./");
            input.extend_from_slice(p);
            input.push(0);
        }
        let args: &[&str] = if no_index {
            &["check-ignore", "--no-index", "-z", "--stdin"]
        } else {
            &["check-ignore", "-z", "--stdin"]
        };
        let out = self.git.exec_bytes(args, &[], Some(&input))?;
        if out.code == 1 {
            return Ok(HashSet::new());
        }
        if out.code != 0 {
            return err(
                "git",
                format!("git check-ignore 失败：{}", out.stderr.trim()),
            );
        }
        Ok(parse_nul_bytes(&out.stdout)
            .into_iter()
            .map(|p| p.strip_prefix(b"./").unwrap_or(&p).to_vec())
            .collect())
    }

    /// Return the subset of `paths` that are ignored by git rules and are NOT
    /// tracked in `HEAD` or force-added to the user's real `.git/index`.
    fn filter_effectively_ignored(&self, paths: &[Vec<u8>]) -> Result<HashSet<Vec<u8>>> {
        if paths.is_empty() {
            return Ok(HashSet::new());
        }
        let mut utf8 = Vec::new();
        let mut non_utf8 = Vec::new();
        for p in paths {
            match std::str::from_utf8(p) {
                Ok(s) => utf8.push(s),
                Err(_) => non_utf8.push(p.clone()),
            }
        }
        let in_head_utf8 = if utf8.is_empty() {
            Default::default()
        } else {
            self.head_paths_present(&utf8)?
        };
        let mut check_candidates: Vec<Vec<u8>> = utf8
            .into_iter()
            .filter(|s| !in_head_utf8.contains(*s))
            .map(|s| s.as_bytes().to_vec())
            .collect();
        check_candidates.extend(non_utf8);
        if check_candidates.is_empty() {
            return Ok(HashSet::new());
        }
        // Fast `--no-index` pass never reads `.git/index` for ordinary non-ignored files.
        let matched = self.check_ignore_raw(&check_candidates, true)?;
        if matched.is_empty() {
            return Ok(HashSet::new());
        }
        let matched_vec: Vec<Vec<u8>> = matched.into_iter().collect();
        // Second pass against the real index automatically excludes `git add -f` paths.
        let mut ignored = self.check_ignore_raw(&matched_vec, false)?;
        if ignored.iter().any(|p| std::str::from_utf8(p).is_err()) {
            let head_raw = self.head_raw_paths_present()?;
            ignored.retain(|p| !head_raw.contains(p));
        }
        Ok(ignored)
    }

    /// Whether `HEAD` or the real `.git/index` tracks any entry under directory `dir_bytes`.
    fn tracked_under_dir(
        &self,
        editor: &mut TreeEditor<'_>,
        head_tree: Option<&str>,
        dir_bytes: &[u8],
    ) -> Result<bool> {
        if let Some(ht) = head_tree
            && editor.lookup(ht, dir_bytes)?.is_some()
        {
            return Ok(true);
        }
        let out = if let Ok(s) = std::str::from_utf8(dir_bytes) {
            self.git.exec_bytes(
                &["--literal-pathspecs", "ls-files", "-z", "--cached", "--", s],
                &[],
                None,
            )?
        } else {
            self.git
                .exec_bytes(&["ls-files", "-z", "--cached"], &[], None)?
        };
        if out.code != 0 {
            return err("git", format!("git ls-files 失败：{}", out.stderr.trim()));
        }
        Ok(out.stdout.split(|&b| b == 0).any(|p| {
            p == dir_bytes || (p.starts_with(dir_bytes) && p.get(dir_bytes.len()) == Some(&b'/'))
        }))
    }

    fn walk_dir_entries(
        &self,
        editor: &mut TreeEditor<'_>,
        head_tree: Option<&str>,
        dir_disk: &Path,
        prefix_full: &[u8],
        prefix_sub: &[u8],
        acc: &mut WalkAcc,
    ) -> Result<()> {
        let mut child_dirs: Vec<(PathBuf, Vec<u8>, Vec<u8>)> = Vec::new();
        for entry in fs::read_dir(dir_disk)? {
            let entry = entry?;
            let name_os = entry.file_name();
            if name_os.eq_ignore_ascii_case(".git") {
                continue;
            }
            let name_bytes = platform::path_bytes(&name_os)?;
            if name_os.eq_ignore_ascii_case(".gitattributes") {
                acc.saw_gitattributes = true;
            }
            let child_disk = entry.path();
            let meta = fs::symlink_metadata(&child_disk)?;
            let ft = meta.file_type();
            let rel_full = join_git_path(prefix_full, &name_bytes);
            let rel_sub = join_git_path(prefix_sub, &name_bytes);
            if ft.is_symlink() {
                acc.entries.push(WalkEntry {
                    rel_full,
                    rel_sub,
                    disk_path: child_disk,
                    kind: WalkKind::Symlink,
                });
            } else if ft.is_file() {
                acc.entries.push(WalkEntry {
                    rel_full,
                    rel_sub,
                    disk_path: child_disk,
                    kind: WalkKind::File(meta),
                });
            } else if ft.is_dir() {
                if child_disk.join(".git").symlink_metadata().is_ok() {
                    acc.entries.push(WalkEntry {
                        rel_full,
                        rel_sub,
                        disk_path: child_disk,
                        kind: WalkKind::EmbeddedRepo,
                    });
                } else {
                    child_dirs.push((child_disk, rel_full, rel_sub));
                }
            }
        }
        if child_dirs.is_empty() {
            return Ok(());
        }
        let dir_paths: Vec<Vec<u8>> = child_dirs.iter().map(|(_, full, _)| full.clone()).collect();
        let ignored_dirs = self.check_ignore_raw(&dir_paths, true)?;
        for (child_disk, rel_full, rel_sub) in child_dirs {
            if ignored_dirs.contains(&rel_full)
                && !self.tracked_under_dir(editor, head_tree, &rel_full)?
            {
                continue;
            }
            self.walk_dir_entries(editor, head_tree, &child_disk, &rel_full, &rel_sub, acc)?;
        }
        Ok(())
    }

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
            DiskKind::Symlink => {
                if ignored.contains(item.raw) {
                    return Ok(Some((item.raw.to_vec(), TreeEdit::Remove)));
                }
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
                if ignored.contains(item.raw) {
                    return Ok(Some((item.raw.to_vec(), TreeEdit::Remove)));
                }
                let mode = file_mode_for(&meta, item.prev.as_ref(), ctx.file_mode);
                let raw_ok = ctx.base_raw_ok && !self.has_gitattributes_in_ancestors(item.rel);
                let oid = check_wt_on_err(
                    self,
                    self.git.hash_worktree_file(item.raw, &disk_path, raw_ok),
                )?;
                Ok(set_if_changed(item.raw, item.prev.as_ref(), mode, oid))
            }
            DiskKind::Dir => {
                if disk_path.join(".git").symlink_metadata().is_ok() {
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
            match self.head() {
                Ok(h) => Some(self.git.tree_of(&h)?),
                Err(e) if e.code == "no_head" => None,
                Err(e) => return Err(e),
            }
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
            if covered
                .iter()
                .any(|p| item.raw.starts_with(p) && item.raw.get(p.len()) == Some(&b'/'))
            {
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

fn file_mode_for(meta: &Metadata, prev: Option<&ExistingEntry>, file_mode: bool) -> TreeMode {
    if file_mode {
        if platform::is_executable(meta) {
            TreeMode::BlobExecutable
        } else {
            TreeMode::Blob
        }
    } else if matches!(
        prev,
        Some(ExistingEntry::File {
            mode: TreeMode::BlobExecutable,
            ..
        })
    ) {
        TreeMode::BlobExecutable
    } else {
        TreeMode::Blob
    }
}
