//! Path resolution and validation for `publish --path`.
//!
//! Every intermediate directory segment must be a real directory (no lexical
//! `..` cancellation over files or non-existent segments) and no segment may
//! point to or traverse through `.git` / the repository git directories.
use super::WorkDir;
use aigit_core::error::{Error, Result, err};
use aigit_core::platform;
use aigit_core::store::Store;
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs;
use std::path::{Component, Path, PathBuf};

/// Paths that belong to git internals and must never be entered or crossed.
struct GitBoundary {
    top_dotgit: PathBuf,
    gitdir: PathBuf,
    common: PathBuf,
}

impl GitBoundary {
    fn new(top: &Path, gitdir: &Path, common: &Path) -> Self {
        Self {
            top_dotgit: top.join(".git"),
            gitdir: fs::canonicalize(gitdir).unwrap_or_else(|_| gitdir.to_path_buf()),
            common: fs::canonicalize(common).unwrap_or_else(|_| common.to_path_buf()),
        }
    }

    fn enters(&self, path: &Path) -> bool {
        path == self.top_dotgit
            || path.starts_with(&self.top_dotgit)
            || path == self.gitdir
            || path.starts_with(&self.gitdir)
            || path == self.common
            || path.starts_with(&self.common)
    }
}

/// Resolve directory components strictly left-to-right:
/// - every existing segment must be a real directory (following symlinks);
///   regular files, symlinks to non-directories, and dangling symlinks fail;
/// - `..` never lexically cancels a trailing missing segment;
/// - entering `.git` or the repo's gitdir/common dir fails immediately.
fn resolve_dir_parts(
    comps: &[Component<'_>],
    forbid: &GitBoundary,
) -> Option<(PathBuf, Vec<OsString>)> {
    let mut cur = PathBuf::new();
    let mut missing: Vec<OsString> = vec![];
    for comp in comps {
        match comp {
            Component::Prefix(_) | Component::RootDir => cur.push(comp.as_os_str()),
            Component::CurDir => {}
            Component::Normal(name) => {
                if !missing.is_empty() {
                    missing.push(name.to_os_string());
                    continue;
                }
                let next = cur.join(name);
                if forbid.enters(&next) {
                    return None;
                }
                match fs::metadata(&next) {
                    Ok(meta) => {
                        if !meta.is_dir() {
                            return None;
                        }
                        let canon = fs::canonicalize(&next).ok()?;
                        if forbid.enters(&canon) {
                            return None;
                        }
                        cur = canon;
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                        if fs::symlink_metadata(&next).is_ok_and(|m| m.file_type().is_symlink()) {
                            return None;
                        }
                        missing.push(name.to_os_string());
                    }
                    Err(_) => return None,
                }
            }
            Component::ParentDir => {
                if !missing.is_empty() {
                    return None;
                }
                let canon = fs::canonicalize(cur.join("..")).ok()?;
                if forbid.enters(&canon) {
                    return None;
                }
                cur = canon;
            }
        }
    }
    Some((cur, missing))
}

/// Resolve parent directory segments strictly, keeping the final normal name
/// as written (so trailing symlinks and removed files stay intact).
fn real_path(path: &Path, fold: bool, forbid: &GitBoundary) -> Option<PathBuf> {
    let comps: Vec<Component<'_>> = path
        .components()
        .filter(|c| !matches!(c, Component::CurDir))
        .collect();
    let last = comps.last()?;
    let Component::Normal(name) = last else {
        let (cur, missing) = resolve_dir_parts(&comps, forbid)?;
        return Some(missing.into_iter().fold(cur, |p, part| p.join(part)));
    };
    let parent_comps = &comps[..comps.len() - 1];
    let (canon_parent, missing) = resolve_dir_parts(parent_comps, forbid)?;
    if missing.is_empty() {
        let final_name =
            kept(&canon_parent.join(name), fold).unwrap_or_else(|| name.to_os_string());
        Some(canon_parent.join(final_name))
    } else {
        let dir = missing
            .into_iter()
            .fold(canon_parent, |p, part| p.join(part));
        Some(dir.join(name))
    }
}

/// The last name of a path as the file system keeps it, where that may not be
/// the way it is written (`fold`). Trailing symlinks and missing paths are left
/// as written.
fn kept(path: &Path, fold: bool) -> Option<OsString> {
    if !fold {
        return None;
    }
    let found = fs::symlink_metadata(path).ok()?;
    if found.file_type().is_symlink() {
        return None;
    }
    Some(fs::canonicalize(path).ok()?.file_name()?.to_os_string())
}

/// Whether the caller wrote a path that explicitly traverses into a directory
/// (empty, `.`, a trailing path separator, or trailing `/.`).
fn explicit_dir(path: &Path) -> bool {
    let Ok(bytes) = platform::path_bytes(path.as_os_str()) else {
        return false;
    };
    let is_sep = |b: u8| b < 128 && std::path::is_separator(b as char);
    if bytes.is_empty() || bytes == b"." {
        return true;
    }
    if bytes.last().is_some_and(|&b| is_sep(b)) {
        return true;
    }
    bytes.len() >= 2 && bytes.ends_with(b".") && is_sep(bytes[bytes.len() - 2])
}

/// Resolve every component as a directory (following a trailing symlink too,
/// rejecting dangling symlinks, non-directories, and `.git`).
fn resolve_dir_path(path: &Path, forbid: &GitBoundary) -> Option<PathBuf> {
    let comps: Vec<Component<'_>> = path
        .components()
        .filter(|c| !matches!(c, Component::CurDir))
        .collect();
    if comps.is_empty() {
        return None;
    }
    let (cur, missing) = resolve_dir_parts(&comps, forbid)?;
    Some(missing.into_iter().fold(cur, |p, part| p.join(part)))
}

/// Resolve a caller-named path relative to the canonical top of the worktree.
fn inside(
    top: &Path,
    path: &Path,
    fold: bool,
    traverse: bool,
    forbid: &GitBoundary,
) -> Option<PathBuf> {
    if traverse {
        let found = resolve_dir_path(path, forbid)?;
        if forbid.enters(&found) {
            return None;
        }
        return found.strip_prefix(top).ok().map(Path::to_path_buf);
    }
    let found = real_path(path, fold, forbid)?;
    if forbid.enters(&found) {
        return None;
    }
    if let Ok(rel) = found.strip_prefix(top) {
        return Some(rel.to_path_buf());
    }
    // External symlink whose parent resolved cleanly without violating directory
    // or `.git` rules, and whose target lands inside the worktree.
    if fs::symlink_metadata(&found).is_ok_and(|m| m.file_type().is_symlink())
        && let Ok(whole) = fs::canonicalize(&found)
        && !forbid.enters(&whole)
        && let Ok(rel) = whole.strip_prefix(top)
    {
        return Some(rel.to_path_buf());
    }
    None
}

fn has_dotgit_component(path: &Path) -> bool {
    path.components()
        .any(|part| matches!(part, Component::Normal(name) if name.eq_ignore_ascii_case(".git")))
}

impl WorkDir {
    /// Validate and normalize user-supplied `--path` values into unique
    /// repo-relative `(raw_git_bytes, PathBuf)` pairs.
    pub(super) fn pathspecs(
        &self,
        store: &Store,
        paths: &[PathBuf],
        current_dir: &Path,
    ) -> Result<Vec<(Vec<u8>, PathBuf)>> {
        let top = fs::canonicalize(&self.root)?;
        let base_dir = fs::canonicalize(current_dir).unwrap_or_else(|_| current_dir.to_path_buf());
        let forbid = GitBoundary::new(&top, &self.gitdir, &store.git.common);
        let fold = platform::NAMES_FOLD || self.git.config_bool("core.ignoreCase", false);
        let mut found = BTreeMap::new();
        for path in paths {
            if has_dotgit_component(path) {
                return err("path", format!("路径不能指向或穿过 .git 目录：{path:?}"));
            }
            let traverse = explicit_dir(path);
            let joined = base_dir.join(path);
            let relative = inside(&top, &joined, fold, traverse, &forbid).ok_or_else(|| {
                Error::new("path", format!("路径不合法或不在这个工作目录里：{path:?}"))
            })?;
            if has_dotgit_component(&relative) {
                return err("path", format!("路径不能指向或穿过 .git 目录：{path:?}"));
            }
            let mut relative_path = PathBuf::new();
            let mut bytes = Vec::new();
            for part in relative.components() {
                let Component::Normal(name) = part else {
                    continue;
                };
                if !bytes.is_empty() {
                    bytes.push(b'/');
                }
                let encoded = platform::path_bytes(name).map_err(|_| {
                    Error::new("path", format!("路径不能转换成 git 路径：{path:?}"))
                })?;
                if encoded.contains(&0) {
                    return err("path", format!("路径里不能有 NUL：{path:?}"));
                }
                bytes.extend(encoded);
                relative_path.push(name);
            }
            if bytes.is_empty() {
                bytes.push(b'.');
                relative_path.push(".");
            }
            found.entry(bytes).or_insert(relative_path);
        }
        Ok(found.into_iter().collect())
    }
}

#[cfg(test)]
mod tests {
    use super::explicit_dir;
    use std::path::Path;

    #[test]
    fn explicit_dir_matches_dot_and_trailing_separators() {
        for yes in [
            "",
            ".",
            "./",
            "in_link/",
            "in_link//",
            "in_link/.",
            "in_link/./.",
        ] {
            assert!(explicit_dir(Path::new(yes)), "expected dir: {yes:?}");
        }
        for no in ["in_link", "sub/in_link", "in_link/..", ".hidden"] {
            assert!(!explicit_dir(Path::new(no)), "expected non-dir: {no:?}");
        }
    }
}
