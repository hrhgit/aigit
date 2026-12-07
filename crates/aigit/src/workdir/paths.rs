//! Path normalization, containment, conflict-marker scanning, and pathspec encoding.
use super::WorkDir;
use aigit_core::error::{Error, Result, err};
use aigit_core::platform;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Component, Path, PathBuf};

fn normalized(path: &Path) -> PathBuf {
    let mut clean = PathBuf::new();
    for part in path.components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir => {
                clean.pop();
            }
            other => clean.push(other.as_os_str()),
        }
    }
    clean
}

/// Where a path really is: links in the directories on the way to it are
/// followed. The last name is kept as it is written (a link is recorded as
/// a link), and so is what is not there (a file that was removed).
fn real(path: &Path) -> PathBuf {
    let Some(name) = path.file_name() else {
        return fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    };
    let mut rest = vec![kept(path).unwrap_or_else(|| name.to_os_string())];
    let mut at = path.parent();
    while let Some(dir) = at {
        if let Ok(found) = fs::canonicalize(dir) {
            return rest.iter().rev().fold(found, |path, part| path.join(part));
        }
        match dir.file_name() {
            Some(part) => rest.push(part.to_os_string()),
            None => break,
        }
        at = dir.parent();
    }
    path.to_path_buf()
}

/// The last name of a path as the file system keeps it, where that may
/// not be the way it is written (`platform::NAMES_FOLD`). A link is left
/// as it is written: to ask would be to follow it. So is what is not
/// there.
fn kept(path: &Path) -> Option<std::ffi::OsString> {
    if !platform::NAMES_FOLD {
        return None;
    }
    let found = fs::symlink_metadata(path).ok()?;
    if found.file_type().is_symlink() {
        return None;
    }
    Some(fs::canonicalize(path).ok()?.file_name()?.to_os_string())
}

/// A path the caller named, counted from the top of the work directory.
/// The top is spelled the way git spells it; the caller may name the same
/// place another way (through a link, with other capitals where those do
/// not matter): then it is found by where it really is.
fn inside(root: &Path, path: &Path) -> Option<PathBuf> {
    // Where capitals do not matter, the path is always found by where it
    // really is: git goes by names as they are kept, and for a name written
    // another way it does nothing and says nothing.
    if !platform::NAMES_FOLD
        && let Ok(found) = path.strip_prefix(root)
    {
        return Some(found.to_path_buf());
    }
    let top = fs::canonicalize(root).ok()?;
    if fs::canonicalize(path).is_ok_and(|whole| whole == top) {
        return Some(PathBuf::new());
    }
    let found = real(path);
    found.strip_prefix(&top).ok().map(Path::to_path_buf)
}

pub(super) fn has_markers(path: &Path) -> bool {
    let Ok(data) = fs::read(path) else {
        return false;
    };
    let mut open = false;
    for line in data.split(|b| *b == b'\n') {
        if line.starts_with(b"<<<<<<< ") {
            open = true;
        } else if open && line.starts_with(b">>>>>>> ") {
            return true;
        }
    }
    false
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
    pub(super) fn pathspecs(
        &self,
        paths: &[PathBuf],
        current_dir: &Path,
    ) -> Result<Vec<(PathBuf, Vec<u8>)>> {
        let root = normalized(&self.root);
        let current_dir = normalized(current_dir);
        let mut found = BTreeMap::new();
        for path in paths {
            let absolute = if path.is_absolute() {
                normalized(path)
            } else {
                normalized(&current_dir.join(path))
            };
            let relative = inside(&root, &absolute)
                .ok_or_else(|| Error::new("path", format!("路径不在这个工作目录里：{path:?}")))?;
            let mut relative_path = PathBuf::new();
            let mut bytes = Vec::new();
            for part in relative.components() {
                let Component::Normal(name) = part else {
                    continue;
                };
                if !bytes.is_empty() {
                    bytes.push(b'/');
                }
                let encoded = aigit_core::platform::path_bytes(name).map_err(|_| {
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
        Ok(found
            .into_iter()
            .map(|(bytes, path)| (path, bytes))
            .collect())
    }

    pub(super) fn write_pathspecs(paths: impl IntoIterator<Item = Vec<u8>>) -> Vec<u8> {
        let mut input = Vec::new();
        for path in paths {
            input.extend(path);
            input.push(0);
        }
        input
    }
}
