//! Pruning deleted work directories, stale temp files,
//! and corrupt state files belonging to inactive worktrees.
//! Unsupported-format state files (and their sidecars/logs) are always preserved untouched.

use super::state::DirState;
use super::store::{ReadResult, home, key, read_path, scan_all};
use aigit_plugin_kit::fsutil::{self, FileLock, STALE_TMP_AGE, prune_stale_temps};
use aigit_plugin_kit::platform;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::{fs, io};

/// Prune stale temps, files belonging to deleted work directories, and
/// corrupt state files of other worktrees (skipping `skip_key` so
/// the current directory's own hook rebuilds it with `recovered = true`).
/// Unsupported-format state files and their auxiliary files are always preserved.
/// Returns live [`DirState`] entries sorted by directory path.
pub fn prune_missing(data: &Path, skip_key: Option<&str>) -> Vec<DirState> {
    let agent_home = home(data);
    let dirs_dir = agent_home.join("dirs");
    let reads_dir = agent_home.join("reads");
    prune_stale_temps(&agent_home, STALE_TMP_AGE);
    prune_stale_temps(&dirs_dir, STALE_TMP_AGE);
    prune_stale_temps(&reads_dir, STALE_TMP_AGE);

    // Remove *every* scanned key from the orphan pass, including failed reads
    // and busy locks. A second attempt could act on a different generation.
    let mut files = auxiliary_files(&dirs_dir, &reads_dir)
        .inspect_err(|e| {
            aigit_plugin_kit::warn!(
                "aigit-agent: 没能枚举 {}，跳过清理：{e}",
                agent_home.display()
            )
        })
        .ok();
    let mut live_states = Vec::new();
    for entry in scan_all(data) {
        if let Some(files) = &mut files {
            files.orphans.remove(&entry.key);
        }
        let candidate = match entry.result {
            Ok(ReadResult::Ok(st)) => match directory_exists(Path::new(&st.dir)) {
                Ok(true) => {
                    live_states.push(*st);
                    continue;
                }
                Ok(false) => Candidate::Deleted(st.dir),
                Err(e) => {
                    aigit_plugin_kit::warn!(
                        "aigit-agent: 没能检查 {}，保留原文件 {}：{e}",
                        st.dir,
                        entry.path.display()
                    );
                    continue;
                }
            },
            Ok(ReadResult::Corrupt { dir, .. }) => Candidate::Corrupt(dir),
            Ok(ReadResult::UnsupportedFormat { .. } | ReadResult::Missing) => continue,
            Err(e) => {
                aigit_plugin_kit::warn!("aigit-agent: 保留原文件与辅助文件：{e}");
                continue;
            }
        };
        if let Some(files) = &files
            && skip_key != Some(&entry.key)
        {
            files.prune_key(data, &entry.key, candidate);
        }
    }
    if let Some(files) = files
        && !files.orphans.is_empty()
    {
        match live_worktree_keys(data) {
            Ok(keys) => {
                for k in files.orphans.difference(&keys) {
                    if skip_key != Some(k) {
                        files.prune_key(data, k, Candidate::Orphan);
                    }
                }
            }
            Err(e) => aigit_plugin_kit::warn!("aigit-agent: 工作树清单不完整，保留辅助文件：{e}"),
        }
    }

    live_states.sort_by(|a, b| a.dir.cmp(&b.dir));
    live_states
}

fn directory_exists(path: &Path) -> io::Result<bool> {
    match fs::metadata(path) {
        Ok(meta) if meta.is_dir() => Ok(true),
        Ok(_) => Err(io::ErrorKind::NotADirectory.into()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e),
    }
}

fn optional_dir(dir: &Path) -> io::Result<Option<fs::ReadDir>> {
    match fs::read_dir(dir) {
        Ok(entries) => Ok(Some(entries)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

/// Only a complete inventory can establish that a pathless key is orphaned.
fn live_worktree_keys(data: &Path) -> io::Result<HashSet<String>> {
    let common = data.parent().ok_or(io::ErrorKind::InvalidInput)?;
    let mut keys = HashSet::new();
    if !fs::metadata(common.join("HEAD"))?.is_file() {
        return Err(io::ErrorKind::InvalidData.into());
    }
    if let Some(main) = common.parent() {
        insert_path_keys(&mut keys, main)?;
    }
    let Some(entries) = optional_dir(&common.join("worktrees"))? else {
        return Ok(keys);
    };
    for entry in entries {
        let meta = entry?.path();
        let file = meta.join("gitdir");
        let raw = fs::read_to_string(&file)
            .map_err(|e| io::Error::new(e.kind(), format!("{}：{e}", file.display())))?;
        let raw = raw.trim_end_matches(['\r', '\n']);
        let path = meta.join(raw);
        if raw.is_empty() || path.file_name().is_none_or(|name| name != ".git") {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                file.display().to_string(),
            ));
        }
        let dir = path.parent().ok_or(io::ErrorKind::InvalidData)?;
        if directory_exists(dir)? {
            insert_path_keys(&mut keys, dir)?;
        }
    }
    Ok(keys)
}

fn insert_path_keys(keys: &mut HashSet<String>, dir: &Path) -> io::Result<()> {
    keys.insert(key(&dir.to_string_lossy()));
    let canonical = dir.canonicalize()?;
    keys.insert(key(&canonical.to_string_lossy()));
    let printed = platform::git_printed_path(&canonical).ok_or(io::ErrorKind::InvalidData)?;
    keys.insert(key(&printed.to_string_lossy()));
    Ok(())
}

#[derive(Default)]
struct AuxiliaryFiles {
    orphans: HashSet<String>,
    temps: HashMap<String, Vec<PathBuf>>,
}

fn auxiliary_files(dirs: &Path, reads: &Path) -> io::Result<AuxiliaryFiles> {
    let mut files = AuxiliaryFiles::default();
    for (dir, suffixes) in [
        (dirs, &[".seen.json", ".wake.lock", ".lock"][..]),
        (reads, &[".log"][..]),
    ] {
        let Some(entries) = optional_dir(dir)? else {
            continue;
        };
        for entry in entries {
            let entry = entry?;
            let name = entry.file_name();
            let Some(name) = name.to_str() else { continue };
            if let Some(k) = suffixes.iter().find_map(|suffix| name.strip_suffix(suffix))
                && !k.is_empty()
            {
                files.orphans.insert(k.to_owned());
            } else if name.ends_with(".tmp")
                && let Some((k, _)) = name.split_once('.')
            {
                // A fresh temp alone does not make its key an orphan.
                files
                    .temps
                    .entry(k.to_owned())
                    .or_default()
                    .push(entry.path());
            }
        }
    }
    Ok(files)
}

enum Candidate {
    Deleted(String),
    Corrupt(Option<String>),
    Orphan,
}

impl AuxiliaryFiles {
    fn prune_key(&self, data: &Path, k: &str, candidate: Candidate) {
        let temps = self.temps.get(k).map(Vec::as_slice).unwrap_or_default();
        if let Err(e) = prune_key_locked(data, k, candidate, temps) {
            aigit_plugin_kit::warn!("aigit-agent: 停止清理 {k}：{e}");
        }
    }
}

/// Re-read under both guards. If a writer changed the kind of state or its
/// directory, leave the new files for the next scan.
fn prune_key_locked(
    data: &Path,
    k: &str,
    candidate: Candidate,
    temps: &[PathBuf],
) -> io::Result<()> {
    let dirs_dir = home(data).join("dirs");
    let reads_dir = home(data).join("reads");
    let state_file = dirs_dir.join(format!("{k}.json"));
    let lock_path = dirs_dir.join(format!("{k}.lock"));
    let wake_path = dirs_dir.join(format!("{k}.wake.lock"));
    let Some(lock) = fsutil::try_lock_exclusive_checked(&lock_path)? else {
        return Ok(());
    };
    let wake_lock = match fs::symlink_metadata(&wake_path) {
        Ok(_) => {
            let Some(wake) = fsutil::try_lock_exclusive_checked(&wake_path)? else {
                return Ok(());
            };
            Some(wake)
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => None,
        Err(e) => return Err(e),
    };

    let current = read_path(&state_file, None).map_err(io::Error::other)?;
    let remove_locks = match (candidate, current) {
        (Candidate::Deleted(expected), ReadResult::Ok(st))
            if st.dir == expected && !directory_exists(Path::new(&st.dir))? =>
        {
            true
        }
        (Candidate::Corrupt(expected), ReadResult::Corrupt { dir, .. }) if dir == expected => {
            match dir {
                Some(dir) => match directory_exists(Path::new(&dir))? {
                    true => false,
                    false => true,
                },
                None => !live_worktree_keys(data)?.contains(k),
            }
        }
        (Candidate::Orphan, ReadResult::Missing) if !live_worktree_keys(data)?.contains(k) => true,
        _ => return Ok(()),
    };

    fsutil::remove_file_with_retry(&state_file.with_extension("seen.json"))?;
    fsutil::remove_file_with_retry(&reads_dir.join(format!("{k}.log")))?;
    fsutil::remove_file_with_retry(&state_file)?;
    for path in temps {
        fsutil::remove_file_with_retry(path)?;
    }

    if remove_locks {
        if let Some(wake) = &wake_lock {
            remove_locked_file(&wake_path, wake)?;
        }
        remove_locked_file(&lock_path, &lock)?;
    }
    Ok(())
}

// Never retry after unlocking: the path could already belong to a new writer.
fn remove_locked_file(path: &Path, guard: &FileLock) -> io::Result<()> {
    if platform::same_inode(guard.file(), path)? {
        fsutil::remove_file_with_retry(path)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use aigit_plugin_kit::testing::TestRepo;

    #[test]
    fn stale_candidates_cannot_remove_replaced_or_unreadable_state() {
        let repo = TestRepo::scratch("aigit-agent", "prune-reread");
        let data = repo.data_dir();
        let old = repo.root.join("gone").to_string_lossy().into_owned();
        let k = key(&old);
        let state = super::super::store::state_path(&data, &old);
        let lock = state.with_extension("lock");
        let seen = state.with_extension("seen.json");
        let writer = fsutil::lock_exclusive_checked(&lock).unwrap();
        fs::write(&seen, b"new").unwrap();
        let replacement =
            serde_json::to_vec(&DirState::fresh(&repo.root.to_string_lossy())).unwrap();
        fs::write(&state, &replacement).unwrap();
        drop(writer);

        for candidate in [
            Candidate::Deleted(old.clone()),
            Candidate::Corrupt(None),
            Candidate::Orphan,
        ] {
            prune_key_locked(&data, &k, candidate, &[]).unwrap();
            assert_eq!(fs::read(&state).unwrap(), replacement);
        }
        fs::create_dir(&old).unwrap();
        let restored = serde_json::to_vec(&DirState::fresh(&old)).unwrap();
        fs::write(&state, &restored).unwrap();
        prune_key_locked(&data, &k, Candidate::Deleted(old.clone()), &[]).unwrap();
        assert_eq!(fs::read(&state).unwrap(), restored);
        fs::remove_dir(&old).unwrap();
        fs::remove_file(&state).unwrap();
        fs::create_dir(&state).unwrap();
        assert!(prune_key_locked(&data, &k, Candidate::Deleted(old), &[]).is_err());
        assert_eq!(fs::read(&seen).unwrap(), b"new");
        assert!(lock.is_file());
    }

    #[cfg(unix)]
    #[test]
    fn old_guard_cannot_unlink_a_new_writers_lock() {
        let repo = TestRepo::scratch("aigit-agent", "prune-replaced-lock");
        let path = repo.root.join("dir.lock");
        let old = fsutil::lock_exclusive_checked(&path).unwrap();
        fs::remove_file(&path).unwrap();
        let writer = fsutil::lock_exclusive_checked(&path).unwrap();
        remove_locked_file(&path, &old).unwrap();
        drop(old);
        assert!(platform::same_inode(writer.file(), &path).unwrap());
        assert!(fsutil::try_lock_exclusive_checked(&path).unwrap().is_none());
    }
}
