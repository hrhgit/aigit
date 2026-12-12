//! Worktree file scanning utilities: conflict-marker inspection, subtree listing,
//! and test-only concurrent edit hook.
use super::resolution::{collision_root, is_relocated_sidecar};
use aigit_core::Git;
use aigit_core::error::{Result, err};
use aigit_core::platform;
use std::collections::BTreeSet;
use std::fs;
use std::io::ErrorKind;
use std::path::Path;

/// Sentinel stored in `State.unresolved_entries` for a verified `merge-ort`
/// relocated collision sidecar (e.g. `d~<oid>` or `d~<oid>_0`), keeping it
/// distinct from legitimate pre-existing files named `<dir>~<7+ hex>`.
const SIDECAR: &str = "sidecar";

fn sidecar_matches(path: &str, sidecar: &str) -> bool {
    let Some(prefix) = collision_root(sidecar) else {
        return false;
    };
    path == prefix || (path.starts_with(prefix) && path.as_bytes().get(prefix.len()) == Some(&b'/'))
}

/// Whether `path` on disk still matches the recorded non-text conflict entry
/// (`"<mode>:<oid>"`), meaning the author has not modified or deleted it yet (W06).
pub(super) fn entry_matches_disk(git: &Git, path: &Path, spec: &str) -> Result<bool> {
    let Some((mode, oid)) = spec.split_once(':') else {
        return Ok(false);
    };
    let meta = match fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(false),
        Err(e) => {
            return err(
                "worktree_missing",
                format!("无法读取冲突文件 {}：{e}（保留冲突状态）", path.display()),
            );
        }
    };
    let disk_bytes = if mode == "120000" {
        if !meta.file_type().is_symlink() {
            return Ok(false);
        }
        let target = fs::read_link(path)?;
        platform::path_bytes(target.as_os_str())?
    } else {
        if !meta.is_file() {
            return Ok(false);
        }
        fs::read(path)?
    };
    let out = git.exec_bytes(&["cat-file", "blob", oid], &[], None)?;
    if out.code != 0 {
        return Ok(false);
    }
    Ok(disk_bytes == out.stdout)
}

/// Whether `path` still exists on disk (used for `fd~<oid>` collision sidecars).
pub(super) fn path_exists_on_disk(path: &Path) -> Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(false),
        Err(e) => err(
            "worktree_missing",
            format!("无法读取冲突文件 {}：{e}（保留冲突状态）", path.display()),
        ),
    }
}

/// Whether `path` still contains conflict markers.
/// - `NotFound` -> `Ok(false)` (the file was deleted)
/// - any other I/O error (`EACCES`, `ENOTCONN`, etc.) -> `Err` so callers never
///   clear `unresolved` while a file is temporarily unreadable.
pub(super) fn has_markers(path: &Path) -> Result<bool> {
    if fs::symlink_metadata(path).is_ok_and(|m| !m.is_file()) {
        return Ok(false);
    }
    let data = match fs::read(path) {
        Ok(data) => data,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(e) => {
            return err(
                "worktree_missing",
                format!("无法读取冲突文件 {}：{e}（保留冲突状态）", path.display()),
            );
        }
    };
    let mut open = false;
    for line in data.split(|b| *b == b'\n') {
        if line.starts_with(b"<<<<<<< ") {
            open = true;
        } else if open && line.starts_with(b">>>>>>> ") {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Test hook: imitate an editor saving a file at the worst moment.
pub(super) fn test_edit(root: &Path) {
    if let Ok(spec) = std::env::var("AIGIT_TEST_EDIT")
        && let Some((path, content)) = spec.split_once('=')
    {
        let _ = fs::write(root.join(path), content);
    }
}

/// Every file below a directory, as paths from `root`. A directory that is
/// a repository of its own (it has a `.git`) is not gone into: git does not
/// go into it either.
///
/// `odd`: what has a name that text cannot carry (bytes that are not UTF-8).
pub(super) fn files_below(
    root: &Path,
    dir: &str,
    found: &mut BTreeSet<String>,
    odd: &mut Vec<String>,
) {
    let here = root.join(dir);
    if fs::symlink_metadata(here.join(".git")).is_ok() {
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

impl super::WorkDir {
    fn is_recorded_sidecar(&self, path: &str) -> bool {
        self.state
            .unresolved_entries
            .get(path)
            .is_some_and(|v| v == SIDECAR)
    }

    fn paired_sidecar<'a>(&self, path: &str, all: &'a [String]) -> Option<&'a str> {
        all.iter()
            .find(|cand| self.is_recorded_sidecar(cand) && sidecar_matches(path, cand))
            .map(String::as_str)
    }

    /// Record unresolved conflict paths, marking verified collision sidecars
    /// (`"sidecar"`) and snapshotting `<mode>:<oid>` for non-marker conflicts
    /// (symlinks, binary, modify-delete) so `check_resolved` neither silently
    /// clears untouched non-text conflicts (W06) nor misclassifies legitimate
    /// `<dir>~<7+ hex>` files (X16).
    pub(super) fn set_unresolved(
        &mut self,
        center: &crate::center::Center,
        merged_tree: &str,
        source_trees: Option<(&str, &str)>,
        conflicts: Vec<String>,
    ) -> Result<()> {
        self.state.unresolved_entries.clear();
        if !conflicts.is_empty() {
            let mut editor = aigit_core::TreeEditor::new(&center.git);
            let mut sidecars: BTreeSet<String> = BTreeSet::new();
            if let Some((ours, theirs)) = source_trees {
                for p in &conflicts {
                    if is_relocated_sidecar(&mut editor, ours, theirs, p)?.is_some() {
                        sidecars.insert(p.clone());
                        self.state
                            .unresolved_entries
                            .insert(p.clone(), SIDECAR.to_string());
                    }
                }
            }
            for p in &conflicts {
                if sidecars.contains(p) || sidecars.iter().any(|sc| sidecar_matches(p, sc)) {
                    continue;
                }
                let Ok(Some(aigit_core::ExistingEntry::File { mode, oid })) =
                    editor.lookup(merged_tree, p.as_bytes())
                else {
                    continue;
                };
                if mode == aigit_core::TreeMode::Link
                    || !has_markers(&self.root.join(p)).unwrap_or(false)
                {
                    let octal = match mode {
                        aigit_core::TreeMode::Link => "120000",
                        aigit_core::TreeMode::BlobExecutable => "100755",
                        aigit_core::TreeMode::Blob => "100644",
                        aigit_core::TreeMode::Commit => "160000",
                    };
                    self.state
                        .unresolved_entries
                        .insert(p.clone(), format!("{octal}:{oid}"));
                }
            }
        }
        self.state.unresolved = conflicts;
        Ok(())
    }

    pub(super) fn is_path_unresolved(
        &self,
        center: &crate::center::Center,
        path: &str,
        all: &[String],
    ) -> Result<bool> {
        let full = self.root.join(path);
        if self.is_recorded_sidecar(path) {
            return path_exists_on_disk(&full);
        }
        if let Some(sidecar) = self.paired_sidecar(path, all)
            && path_exists_on_disk(&self.root.join(sidecar))?
        {
            return Ok(true);
        }
        if has_markers(&full)? {
            return Ok(true);
        }
        if let Some(spec) = self.state.unresolved_entries.get(path) {
            return entry_matches_disk(&center.git, &full, spec);
        }
        Ok(false)
    }
}

/// Inspect ONLY the recorded `unresolved` paths on disk for human-readable
/// `aigit status` (never scans the workspace). Returns `None` when no
/// unresolved paths are recorded or when disk inspection cannot run.
pub fn unresolved_on_disk(
    center: &crate::center::Center,
    report: &serde_json::Value,
) -> Option<Vec<String>> {
    let recorded: Vec<String> = super::strings(&report["unresolved"]);
    if recorded.is_empty() {
        return None;
    }
    let workdir = report["workdir"].as_str().filter(|s| !s.is_empty())?;
    let wd = super::WorkDir::open_readonly(center, Path::new(workdir)).ok()?;
    let mut still = Vec::new();
    for p in &recorded {
        match wd.is_path_unresolved(center, p, &recorded) {
            Ok(true) => still.push(p.clone()),
            Ok(false) => {}
            Err(_) => return None,
        }
    }
    Some(still)
}
