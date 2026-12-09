//! Path normalization, containment, conflict-marker scanning, and pathspec encoding.
use super::WorkDir;
use aigit_core::error::{Error, Result, err};
use aigit_core::platform;
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::fs;
use std::path::{Component, Path, PathBuf};

/// Resolve directory components from left to right: symlinks in existing
/// prefixes are followed via the real filesystem (so `..` never lexically
/// collapses across a symlink), dangling symlinks are rejected, and lexical
/// `..` folding applies only to trailing non-existent segments.
fn resolve_dir_parts(comps: &[Component<'_>]) -> Option<(PathBuf, Vec<OsString>)> {
    let mut cur = PathBuf::new();
    let mut missing: Vec<OsString> = vec![];
    for comp in comps {
        match comp {
            Component::Prefix(_) | Component::RootDir => cur.push(comp.as_os_str()),
            Component::CurDir => {}
            Component::Normal(name) => {
                if missing.is_empty() {
                    let next = cur.join(name);
                    if let Ok(canon) = fs::canonicalize(&next) {
                        cur = canon;
                    } else if fs::symlink_metadata(&next).is_ok_and(|m| m.file_type().is_symlink())
                    {
                        return None;
                    } else {
                        missing.push(name.to_os_string());
                    }
                } else {
                    missing.push(name.to_os_string());
                }
            }
            Component::ParentDir => {
                if missing.pop().is_none() {
                    if let Ok(canon) = fs::canonicalize(cur.join("..")) {
                        cur = canon;
                    } else {
                        cur.pop();
                    }
                }
            }
        }
    }
    Some((cur, missing))
}

/// Where a path really is: links in the directories on the way to it are
/// followed. The last name is kept as it is written (a link is recorded as
/// a link), and so is what is not there (a file that was removed).
fn real_path(path: &Path, fold: bool) -> Option<PathBuf> {
    let comps: Vec<Component<'_>> = path
        .components()
        .filter(|c| !matches!(c, Component::CurDir))
        .collect();
    let last = comps.last()?;
    let Component::Normal(name) = last else {
        if let Ok(canon) = fs::canonicalize(path) {
            return Some(canon);
        }
        let (cur, missing) = resolve_dir_parts(&comps)?;
        return Some(missing.into_iter().fold(cur, |p, part| p.join(part)));
    };
    let parent_comps = &comps[..comps.len() - 1];
    let parent_path: PathBuf = parent_comps.iter().map(|c| c.as_os_str()).collect();
    if !parent_comps.is_empty()
        && let Ok(canon_parent) = fs::canonicalize(&parent_path)
    {
        let final_name =
            kept(&canon_parent.join(name), fold).unwrap_or_else(|| name.to_os_string());
        return Some(canon_parent.join(final_name));
    }
    let (canon_parent, missing) = resolve_dir_parts(parent_comps)?;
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

/// The last name of a path as the file system keeps it, where that may
/// not be the way it is written (`fold`). A link is left as it is written:
/// to ask would be to follow it. So is what is not there.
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
/// (empty, `.`, a trailing path separator, or trailing `/.`). On those, a
/// trailing symlink must be followed as a directory rather than kept as a
/// symlink entry.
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
/// rejecting dangling symlinks and existing non-directory targets).
fn resolve_dir_path(path: &Path) -> Option<PathBuf> {
    let comps: Vec<Component<'_>> = path
        .components()
        .filter(|c| !matches!(c, Component::CurDir))
        .collect();
    if comps.is_empty() {
        return None;
    }
    let (cur, missing) = resolve_dir_parts(&comps)?;
    if missing.is_empty() && fs::metadata(&cur).is_ok_and(|m| !m.is_dir()) {
        return None;
    }
    Some(missing.into_iter().fold(cur, |p, part| p.join(part)))
}

/// A path the caller named, counted from the canonical top of the work
/// directory. Parent symlinks are always resolved uniformly across platforms
/// so an in-workdir symlink cannot escape the worktree or fall back to a
/// full scan; a trailing symlink itself stays a symlink entry unless
/// `traverse` is true (`.` or trailing `/` / `/.`).
fn inside(top: &Path, path: &Path, fold: bool, traverse: bool) -> Option<PathBuf> {
    if traverse {
        let found = resolve_dir_path(path)?;
        return found.strip_prefix(top).ok().map(Path::to_path_buf);
    }
    if let Some(found) = real_path(path, fold)
        && let Ok(rel) = found.strip_prefix(top)
    {
        return Some(rel.to_path_buf());
    }
    if let Ok(whole) = fs::canonicalize(path)
        && let Ok(rel) = whole.strip_prefix(top)
    {
        return Some(rel.to_path_buf());
    }
    None
}

/// Whether `path` still contains conflict markers.
/// - `NotFound` -> `Ok(false)` (the file was deleted)
/// - any other I/O error (`EACCES`, `ENOTCONN`, etc.) -> `Err` so callers never
///   clear `unresolved` while a file is temporarily unreadable.
pub(super) fn has_markers(path: &Path) -> Result<bool> {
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
/// `odd`: what has a name that text cannot carry (bytes that are not
/// UTF-8). Git cannot be asked about those by name here, and a name made
/// to fit would be the name of something else: they are told apart, with
/// all that is below them.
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

impl WorkDir {
    /// The paths named, each once, as git spells them from the top of the
    /// work directory (`.` for the top itself), with the path that is.
    pub(super) fn pathspecs(
        &self,
        paths: &[PathBuf],
        current_dir: &Path,
    ) -> Result<Vec<(Vec<u8>, PathBuf)>> {
        let top = fs::canonicalize(&self.root)?;
        let base_dir = fs::canonicalize(current_dir).unwrap_or_else(|_| current_dir.to_path_buf());
        let fold = platform::NAMES_FOLD || self.git.config_bool("core.ignoreCase", false);
        let mut found = BTreeMap::new();
        for path in paths {
            let traverse = explicit_dir(path);
            // Joined to an absolute path, the directory is dropped.
            let joined = base_dir.join(path);
            let relative = inside(&top, &joined, fold, traverse)
                .ok_or_else(|| Error::new("path", format!("路径不在这个工作目录里：{path:?}")))?;
            if relative.components().any(
                |part| matches!(part, Component::Normal(name) if name.eq_ignore_ascii_case(".git")),
            ) {
                return err("path", format!("路径不能指向 .git 目录：{path:?}"));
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
        for no in ["in_link", "file.", "a..b", ".gitignore", "sub/file.txt"] {
            assert!(!explicit_dir(Path::new(no)), "expected non-dir: {no:?}");
        }
    }
}
