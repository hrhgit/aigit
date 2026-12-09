//! On-disk persistence, single-schema reading, pruning, and OS file locking for
//! per-directory [`DirState`].
//!
//! Each directory has two data files under `<data>/agent/dirs/`:
//! - `<hash>.json`: full [`DirState`] (one type, one read path);
//! - `<hash>.seen.json`: hook-only `seen`/`writers` sidecar (`seen_store.rs`),
//!   plus append-fast `<data>/agent/reads/<hash>.log` (`readlog.rs`).
//!
//! All writes hold `<hash>.lock` (`aigit_plugin_kit::fsutil::FileLock`) and use
//! atomic temp-rename writes. Non-`NotFound` IO errors propagate loudly.

use super::readlog;
use super::seen_store;
use super::state::{DirState, FORMAT, Session};
use aigit_plugin_kit::fsutil::{self, FileLock};
use serde::Deserialize;
use std::collections::HashSet;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

pub use aigit_plugin_kit::fsutil::{
    STALE_TMP_AGE, prune_stale_temps, rename_with_retry, temp_path,
};

/// How long to wait for another process holding a directory's lock.
const LOCK_WAIT: Duration = Duration::from_secs(30);

/// Result of reading one `<hash>.json` state file through the single read path.
#[derive(Debug)]
pub enum ReadResult {
    /// Current-format valid state.
    Ok(Box<DirState>),
    /// File does not exist (including concurrent deletion).
    Missing,
    /// Valid JSON from an older/other schema version (rebuilt on next hook, not an alarm).
    OldFormat { format: u32, dir: Option<String> },
    /// Unparseable JSON, missing required header fields, or mismatched directory path.
    Corrupt { reason: String, dir: Option<String> },
}

/// One entry discovered while scanning `<data>/agent/dirs/*.json`.
#[derive(Debug)]
pub struct ScannedEntry {
    pub key: String,
    pub path: PathBuf,
    pub result: Result<ReadResult, String>,
}

/// Minimal header probe used only when full [`DirState`] deserialization fails,
/// so older formats (such as format 3 with string `session`) are classified as
/// [`ReadResult::OldFormat`] instead of [`ReadResult::Corrupt`].
#[derive(Deserialize)]
struct FormatProbe {
    format: Option<u32>,
    dir: Option<String>,
}

/// The plugin's own directory inside the center's data directory.
pub fn home(data: &Path) -> PathBuf {
    data.join("agent")
}

/// The file name for a work directory: a hash of its path.
pub fn key(dir: &str) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in dir.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    format!("{hash:016x}")
}

/// Path to one directory's state JSON file.
pub fn state_path(data: &Path, dir: &str) -> PathBuf {
    home(data).join("dirs").join(format!("{}.json", key(dir)))
}

/// One directory's state, with its lock held until this is dropped.
pub struct Locked {
    _lock: FileLock,
    path: PathBuf,
    pub state: DirState,
    seen_loaded: bool,
}

impl Locked {
    /// Path to the state JSON file on disk.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Lazily load `<key>.seen.json` when this handle was acquired with
    /// [`lock_light`] and has not yet loaded its sidecar.
    pub fn ensure_seen_loaded(&mut self) -> Result<(), String> {
        if self.seen_loaded {
            return Ok(());
        }
        if seen_store::load(&self.path, &mut self.state.session)? {
            self.state.recovered = true;
        }
        self.seen_loaded = true;
        Ok(())
    }

    /// Write the state back. `durable`: wait for the disk, for what is
    /// about to be told as done to someone outside.
    ///
    /// Sidecar and read log resets are persisted *before* `<key>.json` so a
    /// crash between writes never pairs a new main generation with stale files.
    pub fn save(&mut self, durable: bool) -> Result<(), String> {
        sync_sidecars(&self.path, &mut self.state.session, durable, durable)?;
        write_atomic(&self.path, &self.state, durable, durable)
    }

    /// Write the state back with `file.sync_all()` + atomic rename, deferring
    /// the parent directory `sync_all()` to a single batch [`sync_dirs`] call.
    pub fn save_file_durable(&mut self) -> Result<(), String> {
        sync_sidecars(&self.path, &mut self.state.session, true, false)?;
        write_atomic(&self.path, &self.state, true, false)
    }

    /// Let go of the lock while `meanwhile` runs (writing current state back
    /// first and propagating any save error), then take it again and read the
    /// state as others left it.
    pub fn pause(mut self, data: &Path, meanwhile: impl FnOnce()) -> Result<Locked, String> {
        self.save(false)?;
        let dir = self.state.dir.clone();
        drop(self);
        meanwhile();
        lock(data, &dir)
    }
}

fn sync_sidecars(
    state_path: &Path,
    session: &mut Session,
    sync_file: bool,
    sync_parent: bool,
) -> Result<(), String> {
    seen_store::save_if_dirty(state_path, session, sync_file, sync_parent)?;
    session.seen_dirty = false;
    if session.readlog_reset {
        readlog::remove_for_state(state_path)?;
        session.readlog_reset = false;
    }
    Ok(())
}

/// Fsync `<data>/agent/dirs` once after a batch of [`Locked::save_file_durable`] writes.
pub fn sync_dirs(data: &Path) {
    let dirs = home(data).join("dirs");
    let _ = fsutil::sync_dir(&dirs);
}

/// Take a non-blocking per-directory wake lock so concurrent `tell`/`on-event`
/// callers do not send duplicate wakes while `<key>.lock` is released during I/O.
pub fn try_lock_wake(data: &Path, dir: &str) -> Result<Option<FileLock>, String> {
    let lock_path = home(data)
        .join("dirs")
        .join(format!("{}.wake.lock", key(dir)));
    fsutil::try_lock_exclusive_checked(&lock_path)
        .map_err(|e| format!("没能锁上 {}：{e}", lock_path.display()))
}

/// Take a directory's lock and read its full state (including `<key>.seen.json`).
pub fn lock(data: &Path, dir: &str) -> Result<Locked, String> {
    lock_inner(data, dir, true)
}

/// Take a directory's lock without loading `<key>.seen.json`.
pub fn lock_light(data: &Path, dir: &str) -> Result<Locked, String> {
    lock_inner(data, dir, false)
}

fn lock_inner(data: &Path, dir: &str, load_seen: bool) -> Result<Locked, String> {
    let dirs = home(data).join("dirs");
    let key = key(dir);
    let lock_path = dirs.join(format!("{key}.lock"));
    let lock = fsutil::try_lock_exclusive_checked_within(&lock_path, LOCK_WAIT)
        .map_err(|e| format!("没能锁上 {}：{e}", lock_path.display()))?
        .ok_or_else(|| format!("没能锁上 {}：等待文件锁超时", lock_path.display()))?;
    let path = dirs.join(format!("{key}.json"));
    let (mut state, mut seen_loaded) = match read_path(&path, Some(dir))? {
        ReadResult::Ok(s) => (*s, false),
        ReadResult::Missing => {
            let mut s = DirState::fresh(dir);
            // Never attach an orphan sidecar or read log to a brand-new state.
            if seen_store::sidecar_path(&path).exists() {
                s.session.seen_dirty = true;
            }
            if readlog::log_path_for_state(&path).is_some_and(|p| p.exists()) {
                s.session.readlog_reset = true;
            }
            (s, true)
        }
        ReadResult::OldFormat { .. } | ReadResult::Corrupt { .. } => {
            let mut s = DirState {
                recovered: true,
                ..DirState::fresh(dir)
            };
            s.session.seen_dirty = true;
            s.session.readlog_reset = true;
            (s, true)
        }
    };
    if !seen_loaded && load_seen {
        if seen_store::load(&path, &mut state.session)? {
            state.recovered = true;
        }
        seen_loaded = true;
    }
    Ok(Locked {
        _lock: lock,
        path,
        state,
        seen_loaded,
    })
}

/// Single read path for one directory's state file.
pub fn read(data: &Path, dir: &str) -> Result<ReadResult, String> {
    read_path(&state_path(data, dir), Some(dir))
}

/// Single read path for a `<hash>.json` file at `path`.
///
/// Only non-`NotFound` IO errors return `Err`. Missing files (including
/// concurrent removal) return [`ReadResult::Missing`]; valid JSON with a
/// different positive `format` returns [`ReadResult::OldFormat`]; anything else
/// unparseable or missing `format`/`dir` returns [`ReadResult::Corrupt`].
pub fn read_path(path: &Path, expected_dir: Option<&str>) -> Result<ReadResult, String> {
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(ReadResult::Missing),
        Err(e) => return Err(format!("没能读 {}：{e}", path.display())),
    };
    match serde_json::from_slice::<DirState>(&bytes) {
        Ok(state) if state.format == FORMAT && !state.dir.is_empty() => {
            if let Some(dir) = expected_dir
                && state.dir != dir
            {
                return Ok(ReadResult::Corrupt {
                    reason: format!("目录路径不匹配（期望 {dir}，文件里是 {}）", state.dir),
                    dir: Some(state.dir),
                });
            }
            Ok(ReadResult::Ok(Box::new(state)))
        }
        Ok(state) if state.format > 0 && state.format != FORMAT => Ok(ReadResult::OldFormat {
            format: state.format,
            dir: (!state.dir.is_empty()).then_some(state.dir),
        }),
        Ok(state) => Ok(ReadResult::Corrupt {
            reason: "缺少有效的 format 或 dir 字段".into(),
            dir: (!state.dir.is_empty()).then_some(state.dir),
        }),
        Err(err) => {
            if let Ok(probe) = serde_json::from_slice::<FormatProbe>(&bytes) {
                let dir = probe.dir.filter(|s| !s.is_empty());
                if let Some(fmt) = probe.format
                    && fmt > 0
                    && fmt != FORMAT
                {
                    return Ok(ReadResult::OldFormat { format: fmt, dir });
                }
                return Ok(ReadResult::Corrupt {
                    reason: err.to_string(),
                    dir,
                });
            }
            Ok(ReadResult::Corrupt {
                reason: err.to_string(),
                dir: None,
            })
        }
    }
}

/// Scan every `<hash>.json` state file under `<data>/agent/dirs/` using the
/// single [`read_path`] reader.
pub fn scan_all(data: &Path) -> Vec<ScannedEntry> {
    let dirs = home(data).join("dirs");
    let Ok(entries) = fs::read_dir(&dirs) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        let Some(key) = state_json_key(&path) else {
            continue;
        };
        let result = read_path(&path, None);
        if matches!(result, Ok(ReadResult::Missing)) {
            continue;
        }
        out.push(ScannedEntry { key, path, result });
    }
    out.sort_by(|a, b| a.key.cmp(&b.key));
    out
}

/// Prune stale temps, legacy `*.hold` files, and all files belonging to deleted
/// work directories (current, old-format, corrupt, orphan sidecars/logs/locks),
/// returning the live [`DirState`] entries sorted by directory path.
pub fn prune_missing(data: &Path) -> Vec<DirState> {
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
            Ok(ReadResult::OldFormat { dir, .. }) | Ok(ReadResult::Corrupt { dir, .. }) => {
                if dir.as_deref().is_some_and(|d| Path::new(d).is_dir()) {
                    live_keys.insert(entry.key);
                } else if dir.is_none() && live_keys.contains(&entry.key) {
                    // Corrupt file belonging to an existing worktree: leave for status/next hook.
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

/// Remove every file belonging to a deleted directory key while holding its
/// directory lock (and wake lock if present), avoiding races with active hooks.
fn remove_dead_key(data: &Path, dead_key: &str, expected_dir: Option<&str>) {
    let dirs_dir = home(data).join("dirs");
    let reads_dir = home(data).join("reads");
    let lock_path = dirs_dir.join(format!("{dead_key}.lock"));
    let wake_lock_path = dirs_dir.join(format!("{dead_key}.wake.lock"));
    let state_file = dirs_dir.join(format!("{dead_key}.json"));
    let sidecar = dirs_dir.join(format!("{dead_key}.seen.json"));
    let read_log = reads_dir.join(format!("{dead_key}.log"));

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
    if expected_dir.is_none()
        && let Ok(ReadResult::Ok(st)) = read_path(&state_file, None)
        && Path::new(&st.dir).is_dir()
    {
        return;
    }

    let _ = fsutil::remove_file_with_retry(&sidecar);
    let _ = fsutil::remove_file_with_retry(&state_file);
    let _ = fsutil::remove_file_with_retry(&read_log);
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

fn write_atomic(
    path: &Path,
    state: &DirState,
    sync_file: bool,
    sync_parent: bool,
) -> Result<(), String> {
    let text = serde_json::to_vec(state).map_err(|e| e.to_string())?;
    fsutil::write_private_atomic(path, &text, sync_file, sync_parent)
        .map_err(|e| format!("没能写 {}：{e}", path.display()))
}

fn state_json_key(path: &Path) -> Option<String> {
    let name = path.file_name()?.to_str()?;
    if name.ends_with(".seen.json") {
        return None;
    }
    let stem = name.strip_suffix(".json")?;
    (!stem.is_empty()).then(|| stem.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prune_stale_temps_removes_expired_tmp_only() {
        let root = std::env::temp_dir().join(format!("aigit-agent-tmp-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let old_tmp = root.join("abc.1234.0.tmp");
        let keep_json = root.join("abc.json");
        let keep_lock = root.join("abc.lock");
        fs::write(&old_tmp, b"partial").unwrap();
        fs::write(&keep_json, b"{}").unwrap();
        fs::write(&keep_lock, b"").unwrap();

        prune_stale_temps(&root, Duration::from_secs(3600));
        assert!(old_tmp.exists());

        prune_stale_temps(&root, Duration::ZERO);
        assert!(!old_tmp.exists());
        assert!(keep_json.exists());
        assert!(keep_lock.exists());

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn pause_propagates_save_error_instead_of_swallowing() {
        let root = std::env::temp_dir().join(format!("aigit-agent-pause-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let data = root.join("data");
        fs::create_dir_all(&data).unwrap();
        let dir = "/tmp/demo-pause";
        let locked = lock(&data, dir).unwrap();
        // Replace target state file path with a non-empty directory so rename fails.
        fs::create_dir_all(locked.path().join("blocker")).unwrap();
        let res = locked.pause(&data, || {});
        assert!(res.is_err(), "pause must propagate save failure");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn read_path_distinguishes_missing_old_format_and_corrupt() {
        let root =
            std::env::temp_dir().join(format!("aigit-agent-read-path-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();

        assert!(matches!(
            read_path(&root.join("missing.json"), None).unwrap(),
            ReadResult::Missing
        ));

        let fmt3 = root.join("fmt3.json");
        fs::write(&fmt3, r#"{"format":3,"dir":"/gone","session":"s1"}"#).unwrap();
        assert!(matches!(
            read_path(&fmt3, None).unwrap(),
            ReadResult::OldFormat { format: 3, .. }
        ));

        let empty_obj = root.join("empty.json");
        fs::write(&empty_obj, "{}").unwrap();
        assert!(matches!(
            read_path(&empty_obj, None).unwrap(),
            ReadResult::Corrupt { .. }
        ));

        let bad_json = root.join("bad.json");
        fs::write(&bad_json, "{broken").unwrap();
        assert!(matches!(
            read_path(&bad_json, None).unwrap(),
            ReadResult::Corrupt { .. }
        ));

        let _ = fs::remove_dir_all(&root);
    }
}
