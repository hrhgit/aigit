//! On-disk persistence, single-schema reading, and OS file locking for
//! per-directory [`DirState`].
//!
//! Each directory has two data files under `<data>/agent/dirs/`:
//! - `<hash>.json`: full [`DirState`] (one type, one read path);
//! - `<hash>.seen.json`: hook-only `seen`/`writers` sidecar (`seen_store.rs`),
//!   plus append-fast `<data>/agent/reads/<hash>.log` (`looklog.rs`).
//!
//! All writes hold `<hash>.lock` (`aigit_plugin_kit::fsutil::FileLock`) and use
//! atomic temp-rename writes. Non-`NotFound` IO errors propagate loudly.

use super::looklog;
use super::seen_store;
use super::state::{DirState, FORMAT, Session};
use aigit_plugin_kit::fsutil::{self, FileLock};
use serde_json::Value;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, UNIX_EPOCH};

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
    /// Readable state file written by an older format version (`1..FORMAT`).
    /// Rebuilt quietly on the next hook; never reported as corrupt in `status`.
    OldFormat { format: u32, dir: String },
    /// File does not exist (including concurrent deletion).
    Missing,
    /// Unparseable JSON, unsupported format version, invalid fields, or mismatched directory.
    Corrupt {
        reason: String,
        dir: Option<String>,
        mtime: Option<u64>,
    },
}

/// Top-level keys present in nested `DirState` formats (`4..FORMAT`).
const OLD_V4_KEYS: &[&str] = &[
    "format",
    "dir",
    "recovered",
    "session",
    "repo",
    "landing",
    "inbox",
];

/// Top-level keys present in flat `DirState` formats (`1..=3`).
const OLD_V1_TO_V3_KEYS: &[&str] = &[
    "format",
    "dir",
    "recovered",
    "change",
    "version",
    "version_seq",
    "version_tree",
    "version_base",
    "background",
    "main",
    "head",
    "base",
    "batch",
    "model_step",
    "batch_step",
    "idle_steps",
    "requests",
    "last_rejected",
    "main_conflict",
    "blocked",
    "peers_told",
    "opened",
    "caught_told",
    "caught_start",
    "recorded",
    "notes",
    "said",
    "words",
    "writers",
    "seen",
    "agents",
    "last_files",
    "session",
    "session_ended",
    "host",
    "idle",
    "idle_unsure",
    "woken",
    "wake_to",
    "last_hook",
    "stirred",
    "stir_seq",
    "wake_dirty",
    "handled_entry",
    "reminded",
    "alarms",
    "read_log",
    "event_seq",
];

/// One entry discovered while scanning `<data>/agent/dirs/*.json`.
#[derive(Debug)]
pub struct ScannedEntry {
    pub key: String,
    pub path: PathBuf,
    pub result: Result<ReadResult, String>,
}

/// The plugin's own directory inside the center's data directory.
pub fn home(data: &Path) -> PathBuf {
    data.join("agent")
}

/// The file name for a work directory: a hash of its path (FNV-1a from kit).
pub fn key(dir: &str) -> String {
    format!("{:016x}", aigit_plugin_kit::util::fnv1a64(dir.as_bytes()))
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
    if session.looklog_reset {
        looklog::remove_for_state(state_path)?;
        session.looklog_reset = false;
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
            if looklog::log_path_for_state(&path).is_some_and(|p| p.exists()) {
                s.session.looklog_reset = true;
            }
            (s, true)
        }
        ReadResult::OldFormat { .. } | ReadResult::Corrupt { .. } => {
            let mut s = DirState {
                recovered: true,
                ..DirState::fresh(dir)
            };
            s.session.seen_dirty = true;
            s.session.looklog_reset = true;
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

fn file_mtime(path: &Path) -> Option<u64> {
    fs::metadata(path)
        .ok()?
        .modified()
        .ok()?
        .duration_since(UNIX_EPOCH)
        .ok()
        .map(|d| d.as_secs())
}

/// Single read path for a `<hash>.json` file at `path`.
///
/// Only non-`NotFound` IO errors return `Err`. Missing files (including
/// concurrent removal) return [`ReadResult::Missing`]; readable files written
/// by an older format version (`1..FORMAT`) return [`ReadResult::OldFormat`];
/// anything unparseable, unsupported/future `format`, invalid fields, missing
/// `dir`, or mismatched `expected_dir` returns [`ReadResult::Corrupt`].
pub fn read_path(path: &Path, expected_dir: Option<&str>) -> Result<ReadResult, String> {
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(ReadResult::Missing),
        Err(e) => return Err(format!("没能读 {}：{e}", path.display())),
    };
    let reason = match serde_json::from_slice::<DirState>(&bytes) {
        Ok(state) if state.format == FORMAT && !state.dir.is_empty() => {
            if let Some(dir) = expected_dir
                && state.dir != dir
            {
                return Ok(ReadResult::Corrupt {
                    reason: format!("目录路径不匹配（期望 {dir}，文件里是 {}）", state.dir),
                    dir: Some(state.dir),
                    mtime: file_mtime(path),
                });
            }
            return Ok(ReadResult::Ok(Box::new(state)));
        }
        Ok(state) if state.format != FORMAT => {
            format!("格式号不匹配（文件里是 {}，期望 {FORMAT}）", state.format)
        }
        Ok(_) => "缺少有效的 dir 字段".into(),
        Err(err) => err.to_string(),
    };
    Ok(classify_non_current(&bytes, path, expected_dir, reason))
}

/// Distinguish readable older-format state files (`1..FORMAT`) from genuinely
/// corrupt or unsupported files on the cold path.
fn classify_non_current(
    bytes: &[u8],
    path: &Path,
    expected_dir: Option<&str>,
    fallback_reason: String,
) -> ReadResult {
    let Ok(Value::Object(map)) = serde_json::from_slice::<Value>(bytes) else {
        return ReadResult::Corrupt {
            reason: fallback_reason,
            dir: None,
            mtime: file_mtime(path),
        };
    };
    let dir = map
        .get("dir")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    if let (Some(exp), Some(actual)) = (expected_dir, dir.as_deref())
        && actual != exp
    {
        return ReadResult::Corrupt {
            reason: format!("目录路径不匹配（期望 {exp}，文件里是 {actual}）"),
            dir,
            mtime: file_mtime(path),
        };
    }
    if let Some((format, valid_dir)) = parse_old_format(&map) {
        return ReadResult::OldFormat {
            format,
            dir: valid_dir,
        };
    }
    ReadResult::Corrupt {
        reason: fallback_reason,
        dir,
        mtime: file_mtime(path),
    }
}

fn parse_old_format(map: &serde_json::Map<String, Value>) -> Option<(u32, String)> {
    let format = map
        .get("format")?
        .as_u64()
        .and_then(|v| u32::try_from(v).ok())?;
    if format == 0 || format >= FORMAT {
        return None;
    }
    let dir = map
        .get("dir")?
        .as_str()
        .filter(|s| !s.is_empty())?
        .to_string();
    if map.get("recovered").is_some_and(|v| !v.is_boolean()) {
        return None;
    }
    if format >= 4 {
        if !map.keys().all(|k| OLD_V4_KEYS.contains(&k.as_str())) {
            return None;
        }
        for section in ["session", "repo", "landing", "inbox"] {
            if map.get(section).is_some_and(|v| !v.is_object()) {
                return None;
            }
        }
    } else {
        if !map.keys().all(|k| OLD_V1_TO_V3_KEYS.contains(&k.as_str())) {
            return None;
        }
        if map
            .get("session")
            .is_some_and(|v| !v.is_null() && !v.is_string())
        {
            return None;
        }
        for list in ["batch", "words", "alarms", "requests", "last_files"] {
            if map.get(list).is_some_and(|v| !v.is_array()) {
                return None;
            }
        }
        for num in ["last_hook", "blocked", "idle_steps"] {
            if map.get(num).is_some_and(|v| !v.is_u64()) {
                return None;
            }
        }
    }
    Some((format, dir))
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
    fn read_path_distinguishes_old_format_from_corrupt() {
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
            ReadResult::OldFormat { format: 3, ref dir } if dir == "/gone"
        ));
        assert!(matches!(
            read_path(&fmt3, Some("/other")).unwrap(),
            ReadResult::Corrupt { .. }
        ));

        let fmt_prev = root.join("fmt_prev.json");
        let prev = FORMAT - 1;
        fs::write(
            &fmt_prev,
            format!(r#"{{"format":{prev},"dir":"/wt","session":{{}}}}"#),
        )
        .unwrap();
        assert!(matches!(
            read_path(&fmt_prev, Some("/wt")).unwrap(),
            ReadResult::OldFormat { format, ref dir } if format == prev && dir == "/wt"
        ));

        let bad_fields = root.join("bad_fields.json");
        fs::write(
            &bad_fields,
            format!(r#"{{"format":{prev},"dir":"/wt","session":"wrong"}}"#),
        )
        .unwrap();
        assert!(matches!(
            read_path(&bad_fields, None).unwrap(),
            ReadResult::Corrupt { .. }
        ));

        let unknown_key = root.join("unknown_key.json");
        fs::write(
            &unknown_key,
            format!(r#"{{"format":{prev},"dir":"/wt","bogus":1}}"#),
        )
        .unwrap();
        assert!(matches!(
            read_path(&unknown_key, None).unwrap(),
            ReadResult::Corrupt { .. }
        ));

        let future_fmt = root.join("future.json");
        fs::write(
            &future_fmt,
            format!(r#"{{"format":{},"dir":"/wt"}}"#, FORMAT + 1),
        )
        .unwrap();
        assert!(matches!(
            read_path(&future_fmt, None).unwrap(),
            ReadResult::Corrupt { .. }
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
