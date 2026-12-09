//! Pruning deleted work directories, stale temp files, legacy `*.hold` files,
//! and corrupt/wrong-format state files belonging to inactive worktrees.

use super::state::DirState;
use super::store::{ReadResult, home, key, read_path, scan_all};
use aigit_plugin_kit::fsutil::{self, FileLock, STALE_TMP_AGE, prune_stale_temps};
use std::collections::HashSet;
use std::fs;
use std::path::Path;

/// Prune stale temps, legacy `*.hold` files, files belonging to deleted work
/// directories, and corrupt/wrong-format state files of other worktrees
/// (skipping `skip_key` so the current directory's own hook rebuilds it with
/// `recovered = true`). Returns live [`DirState`] entries sorted by directory path.
pub fn prune_missing(data: &Path, skip_key: Option<&str>) -> Vec<DirState> {
    let agent_home = home(data);
    let dirs_dir = agent_home.join("dirs");
    let reads_dir = agent_home.join("reads");
    prune_stale_temps(&agent_home, STALE_TMP_AGE);
    prune_stale_temps(&dirs_dir, STALE_TMP_AGE);
    prune_stale_temps(&reads_dir, STALE_TMP_AGE);
    prune_legacy_holds(&dirs_dir);

    let mut live_keys = live_worktree_keys(data);
    let mut live_states = Vec::new();
    let mut dead_keys: Vec<(String, Option<String>)> = Vec::new();
    let mut corrupt_live_keys: Vec<String> = Vec::new();

    for entry in scan_all(data) {
        match entry.result {
            Ok(ReadResult::Ok(st)) => {
                if Path::new(&st.dir).is_dir() {
                    live_keys.insert(entry.key);
                    live_states.push(*st);
                } else {
                    dead_keys.push((entry.key, Some(st.dir)));
                }
            }
            Ok(ReadResult::OldFormat { dir, .. }) => {
                if Path::new(&dir).is_dir() {
                    live_keys.insert(entry.key);
                } else {
                    dead_keys.push((entry.key, Some(dir)));
                }
            }
            Ok(ReadResult::Corrupt { dir, .. }) => {
                let is_live = dir.as_deref().is_some_and(|d| Path::new(d).is_dir())
                    || (dir.is_none() && live_keys.contains(&entry.key));
                if is_live {
                    live_keys.insert(entry.key.clone());
                    if skip_key != Some(entry.key.as_str()) {
                        corrupt_live_keys.push(entry.key);
                    }
                } else {
                    dead_keys.push((entry.key, dir));
                }
            }
            Ok(ReadResult::Missing) | Err(_) => {}
        }
    }

    for (dead_key, expected_dir) in dead_keys {
        remove_dead_key(data, &dead_key, expected_dir.as_deref());
    }
    for corrupt_key in corrupt_live_keys {
        remove_corrupt_key(data, &corrupt_key);
    }
    prune_orphan_aux_files(data, &live_keys);

    live_states.sort_by(|a, b| a.dir.cmp(&b.dir));
    live_states
}

/// 兼容清理：删除旧版占位机制留下的 `dirs/*.hold` 文件。
/// 删除条件：各使用仓库的 `<common>/aigit/agent/dirs/` 下不再存在 `*.hold` 后可删除此函数。
fn prune_legacy_holds(dirs_dir: &Path) {
    let Ok(entries) = fs::read_dir(dirs_dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().is_some_and(|ext| ext == "hold") {
            let _ = fsutil::remove_file_with_retry(&path);
        }
    }
}

/// Keys of existing git worktrees belonging to the repository owning `data`.
fn live_worktree_keys(data: &Path) -> HashSet<String> {
    let mut keys = HashSet::new();
    let Some(common) = data.parent() else {
        return keys;
    };
    if let Some(main_wt) = common.parent()
        && common.join("HEAD").is_file()
        && main_wt.is_dir()
    {
        insert_path_keys(&mut keys, main_wt);
    }
    let Ok(entries) = fs::read_dir(common.join("worktrees")) else {
        return keys;
    };
    for entry in entries.flatten() {
        let wt_meta = entry.path();
        let Ok(raw) = fs::read_to_string(wt_meta.join("gitdir")) else {
            continue;
        };
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        let gitdir = Path::new(trimmed);
        let resolved = if gitdir.is_absolute() {
            gitdir.to_path_buf()
        } else {
            wt_meta.join(gitdir)
        };
        if let Some(wt_dir) = resolved.parent()
            && wt_dir.is_dir()
        {
            insert_path_keys(&mut keys, wt_dir);
        }
    }
    keys
}

fn insert_path_keys(keys: &mut HashSet<String>, dir: &Path) {
    keys.insert(key(&dir.to_string_lossy()));
    if let Ok(canon) = dir.canonicalize() {
        keys.insert(key(&canon.to_string_lossy()));
    }
}

/// Delete orphan `.seen.json`, `.lock`, `.wake.lock`, and `reads/<key>.log`
/// files whose key no longer matches any live directory or worktree.
fn prune_orphan_aux_files(data: &Path, live_keys: &HashSet<String>) {
    let mut orphans = HashSet::new();
    let dirs_dir = home(data).join("dirs");
    if let Ok(entries) = fs::read_dir(&dirs_dir) {
        for entry in entries.flatten() {
            let Some(name) = entry.file_name().to_str().map(str::to_string) else {
                continue;
            };
            let stem = name
                .strip_suffix(".seen.json")
                .or_else(|| name.strip_suffix(".wake.lock"))
                .or_else(|| name.strip_suffix(".lock"));
            if let Some(k) = stem
                && !k.is_empty()
                && !live_keys.contains(k)
            {
                orphans.insert(k.to_string());
            }
        }
    }
    let reads_dir = home(data).join("reads");
    if let Ok(entries) = fs::read_dir(&reads_dir) {
        for entry in entries.flatten() {
            let Some(name) = entry.file_name().to_str().map(str::to_string) else {
                continue;
            };
            if let Some(k) = name.strip_suffix(".log")
                && !k.is_empty()
                && !live_keys.contains(k)
            {
                orphans.insert(k.to_string());
            }
        }
    }
    for k in orphans {
        remove_dead_key(data, &k, None);
    }
}

/// Remove a corrupt/wrong-format state file (and its stale sidecar/log/temps)
/// belonging to an inactive live worktree while holding its lock, re-checking
/// under the lock so concurrent hooks rebuilding that worktree are never disturbed.
fn remove_corrupt_key(data: &Path, target_key: &str) {
    let dirs_dir = home(data).join("dirs");
    let reads_dir = home(data).join("reads");
    let lock_path = dirs_dir.join(format!("{target_key}.lock"));
    let wake_lock_path = dirs_dir.join(format!("{target_key}.wake.lock"));
    let state_file = dirs_dir.join(format!("{target_key}.json"));
    let sidecar = dirs_dir.join(format!("{target_key}.seen.json"));
    let look_log = reads_dir.join(format!("{target_key}.log"));

    let Ok(Some(_lock)) = fsutil::try_lock_exclusive_checked(&lock_path) else {
        return;
    };
    let _wake_lock = if wake_lock_path.exists() {
        match fsutil::try_lock_exclusive_checked(&wake_lock_path) {
            Ok(Some(wl)) => Some(wl),
            _ => return,
        }
    } else {
        None
    };

    if !matches!(read_path(&state_file, None), Ok(ReadResult::Corrupt { .. })) {
        return;
    }

    let _ = fsutil::remove_file_with_retry(&sidecar);
    let _ = fsutil::remove_file_with_retry(&state_file);
    let _ = fsutil::remove_file_with_retry(&look_log);
    remove_key_temps(&dirs_dir, target_key);
    remove_key_temps(&reads_dir, target_key);
}

/// Remove every file belonging to a deleted directory key while holding its
/// directory lock (and wake lock if present), avoiding races with active hooks.
fn remove_dead_key(data: &Path, dead_key: &str, expected_dir: Option<&str>) {
    let dirs_dir = home(data).join("dirs");
    let reads_dir = home(data).join("reads");
    let lock_path = dirs_dir.join(format!("{dead_key}.lock"));
    let wake_lock_path = dirs_dir.join(format!("{dead_key}.wake.lock"));
    let state_file = dirs_dir.join(format!("{dead_key}.json"));
    let sidecar = dirs_dir.join(format!("{dead_key}.seen.json"));
    let look_log = reads_dir.join(format!("{dead_key}.log"));

    let Ok(Some(lock)) = fsutil::try_lock_exclusive_checked(&lock_path) else {
        return;
    };
    let wake_lock = if wake_lock_path.exists() {
        match fsutil::try_lock_exclusive_checked(&wake_lock_path) {
            Ok(Some(wl)) => Some(wl),
            _ => return,
        }
    } else {
        None
    };

    if expected_dir.is_some_and(|d| Path::new(d).is_dir()) {
        return;
    }
    if expected_dir.is_none() {
        let still_live = match read_path(&state_file, None) {
            Ok(ReadResult::Ok(st)) => Path::new(&st.dir).is_dir(),
            Ok(ReadResult::OldFormat { dir, .. }) => Path::new(&dir).is_dir(),
            _ => false,
        };
        if still_live {
            return;
        }
    }

    let _ = fsutil::remove_file_with_retry(&sidecar);
    let _ = fsutil::remove_file_with_retry(&state_file);
    let _ = fsutil::remove_file_with_retry(&look_log);
    remove_key_temps(&dirs_dir, dead_key);
    remove_key_temps(&reads_dir, dead_key);

    if let Some(wl) = wake_lock {
        remove_locked_file(&wake_lock_path, wl);
    }
    remove_locked_file(&lock_path, lock);
}

fn remove_locked_file(path: &Path, lock: FileLock) {
    // On Unix unlinking before dropping keeps inode checking atomic; if a
    // platform refuses unlink while open (Windows), drop the handle and retry.
    if fsutil::remove_file_with_retry(path).is_err() {
        drop(lock);
        let _ = fsutil::remove_file_with_retry(path);
    } else {
        drop(lock);
    }
}

fn remove_key_temps(dir: &Path, dead_key: &str) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let prefix = format!("{dead_key}.");
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().is_some_and(|ext| ext == "tmp")
            && entry
                .file_name()
                .to_str()
                .is_some_and(|n| n.starts_with(&prefix))
        {
            let _ = fsutil::remove_file_with_retry(&path);
        }
    }
}
