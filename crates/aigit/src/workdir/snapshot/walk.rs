//! Worktree filesystem walking, embedded-repository boundaries, file-mode and
//! gitattribute checks, and worktree-liveness error guards.
use crate::workdir::WorkDir;
use aigit_core::error::Result;
use aigit_core::platform::{self, TildePath};
use aigit_core::{ExistingEntry, Git, TreeEditor, TreeMode};
use std::collections::BTreeSet;
use std::fs::{self, Metadata};
use std::path::{Path, PathBuf};

pub(super) enum WalkKind {
    File(Metadata),
    Symlink,
    EmbeddedRepo,
}

pub(super) struct WalkEntry {
    pub rel_full: Vec<u8>,
    pub rel_sub: Vec<u8>,
    pub disk_path: PathBuf,
    pub kind: WalkKind,
}

pub(super) struct WalkAcc {
    pub entries: Vec<WalkEntry>,
    pub saw_gitattributes: bool,
}

/// Run `op`; if it fails and the worktree vanished mid-command, report
/// `worktree_missing` instead of a generic git error.
pub(super) fn check_wt_on_err<T>(wd: &WorkDir, res: Result<T>) -> Result<T> {
    match res {
        Ok(v) => {
            wd.ensure_worktree()?;
            Ok(v)
        }
        Err(e) => {
            wd.ensure_worktree()?;
            Err(e)
        }
    }
}

/// Whether `dir` is an embedded git repository (contains a `.git` entry).
/// Git does not descend into embedded repositories.
pub(super) fn is_embedded_repo(dir: &Path) -> bool {
    dir.join(".git").symlink_metadata().is_ok()
}

/// Every file below a directory, as paths from `root`. A directory that is a
/// repository of its own (it has a `.git`) is not gone into: git does not go
/// into it either.
///
/// `odd`: what has a name that text cannot carry (bytes that are not UTF-8).
pub(in crate::workdir) fn files_below(
    root: &Path,
    dir: &str,
    found: &mut BTreeSet<String>,
    odd: &mut Vec<String>,
) {
    let here = root.join(dir);
    if is_embedded_repo(&here) {
        return;
    }
    let Ok(entries) = fs::read_dir(here) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            odd.push(format!("{dir}/{}", name.to_string_lossy()));
            continue;
        };
        let path = format!("{dir}/{name}");
        match entry.file_type() {
            Ok(kind) if kind.is_dir() => files_below(root, &path, found, odd),
            Ok(_) => {
                found.insert(path);
            }
            Err(_) => {}
        }
    }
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

pub(super) fn embedded_repo_head(git: &Git, dir: &Path) -> Result<Option<String>> {
    let out = git.at(dir).exec(
        &["rev-parse", "--verify", "--quiet", "HEAD^{commit}"],
        &[],
        None,
    )?;
    Ok((out.code == 0)
        .then(|| out.stdout.trim().to_string())
        .filter(|s| !s.is_empty()))
}

pub(super) fn file_mode_for(
    meta: &Metadata,
    prev: Option<&ExistingEntry>,
    file_mode: bool,
) -> TreeMode {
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

fn file_has_rules(path: &Path) -> bool {
    let Ok(bytes) = fs::read(path) else {
        return false;
    };
    bytes.split(|&b| b == b'\n').any(|line| {
        let rest = line.trim_ascii_start();
        !rest.is_empty() && !rest.starts_with(b"#")
    })
}

impl WorkDir {
    /// Whether raw file bytes can be hashed as git blobs directly (no
    /// `core.autocrlf`, `core.eol`, repo `info/attributes`, or global attributes).
    pub(super) fn raw_blob_ok_base(&self) -> Result<bool> {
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

    pub(super) fn has_gitattributes_in_ancestors(&self, rel: &Path) -> bool {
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

    pub(super) fn walk_dir_entries(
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
            let kind = if ft.is_symlink() {
                WalkKind::Symlink
            } else if ft.is_file() {
                WalkKind::File(meta)
            } else if ft.is_dir() {
                if is_embedded_repo(&child_disk) {
                    WalkKind::EmbeddedRepo
                } else {
                    child_dirs.push((child_disk, rel_full, rel_sub));
                    continue;
                }
            } else {
                continue;
            };
            acc.entries.push(WalkEntry {
                rel_full,
                rel_sub,
                disk_path: child_disk,
                kind,
            });
        }
        if child_dirs.is_empty() {
            return Ok(());
        }
        let dir_paths: Vec<Vec<u8>> = child_dirs.iter().map(|(_, full, _)| full.clone()).collect();
        let ignored_dirs = self.check_ignore_set(&dir_paths, true)?;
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
}
