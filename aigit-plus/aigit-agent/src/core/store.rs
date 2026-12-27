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
    /// File does not exist (including concurrent deletion).
    Missing,
    /// Valid JSON without an explicit current format. Never overwrite it.
    UnsupportedFormat {
        format: Option<u64>,
        reason: String,
        dir: Option<String>,
        mtime: Option<u64>,
    },
    /// Unparseable JSON or invalid current-format state.
    Corrupt {
        reason: String,
        dir: Option<String>,
        mtime: Option<u64>,
    },
}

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
    let path = dirs.join(format!("{key}.json"));
    let mut baseline = None;
    let mut baseline_total = None;
    let mut inspected = false;
    let (lock, read) = loop {
        let lock = fsutil::try_lock_exclusive_checked_within(&lock_path, LOCK_WAIT)
            .map_err(|e| format!("没能锁上 {}：{e}", lock_path.display()))?
            .ok_or_else(|| format!("没能锁上 {}：等待文件锁超时", lock_path.display()))?;
        let read = read_path(&path, Some(dir))?;
        if matches!(
            read,
            ReadResult::Ok(_) | ReadResult::UnsupportedFormat { .. }
        ) || inspected
        {
            break (lock, read);
        }
        drop(lock);
        if Path::new(dir).is_dir() && super::place::Place::locate_at(Path::new(dir)).is_some() {
            let status = aigit_plugin_kit::center::Client::new(dir)
                .status()
                .map_err(|e| e.to_string())?;
            baseline = status["reverted"].as_array().map(|a| {
                a.iter()
                    .filter_map(|r| r["revert_commit"].as_str().map(str::to_owned))
                    .collect()
            });
            baseline_total = status["reverted"].as_array().map(|a| {
                status["reverted_total"]
                    .as_u64()
                    .map_or(a.len(), |n| n as usize)
            });
        }
        inspected = true;
    };
    let (mut state, mut seen_loaded) = match read {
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
        ReadResult::UnsupportedFormat { reason, .. } => {
            return Err(reason);
        }
        ReadResult::Corrupt { reason, .. } => {
            eprintln!("aigit-agent: 重建状态文件 {}：{reason}", path.display());
            let mut s = DirState {
                recovered: true,
                ..DirState::fresh(dir)
            };
            s.session.seen_dirty = true;
            s.session.looklog_reset = true;
            (s, true)
        }
    };
    if seen_loaded {
        state.inbox.reverted_seen = baseline;
        state.inbox.reverted_total = baseline_total;
    }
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
/// concurrent removal) return [`ReadResult::Missing`]. Only unparseable JSON
/// or a damaged current-format state can be recovered as [`ReadResult::Corrupt`].
pub fn read_path(path: &Path, expected_dir: Option<&str>) -> Result<ReadResult, String> {
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(ReadResult::Missing),
        Err(e) => return Err(format!("没能读 {}：{e}", path.display())),
    };
    match serde_json::from_slice::<DirState>(&bytes) {
        Ok(state) if state.format == FORMAT => {
            if state.dir.is_empty() {
                return Ok(ReadResult::Corrupt {
                    reason: "缺少有效的 dir 字段".into(),
                    dir: None,
                    mtime: file_mtime(path),
                });
            }
            if let Some(dir) = expected_dir
                && state.dir != dir
            {
                return Ok(ReadResult::Corrupt {
                    reason: format!("目录路径不匹配（期望 {dir}，文件里是 {}）", state.dir),
                    dir: Some(state.dir),
                    mtime: file_mtime(path),
                });
            }
            if state
                .inbox
                .notes
                .iter()
                .any(|n| super::peer::is_peer_note(n) && n.peer.is_none())
            {
                return Ok(ReadResult::Corrupt {
                    reason: "peer:* 附注缺少 peer 字段".into(),
                    dir: Some(state.dir),
                    mtime: file_mtime(path),
                });
            }
            Ok(ReadResult::Ok(Box::new(state)))
        }
        Ok(state) => Ok(inspect_unsupported_or_corrupt(
            path,
            &bytes,
            format!("格式号不匹配（文件里是 {}，期望 {FORMAT}）", state.format),
        )),
        Err(err) => Ok(inspect_unsupported_or_corrupt(
            path,
            &bytes,
            err.to_string(),
        )),
    }
}

fn inspect_unsupported_or_corrupt(path: &Path, bytes: &[u8], default_reason: String) -> ReadResult {
    let mtime = file_mtime(path);
    let Ok(val) = serde_json::from_slice::<Value>(bytes) else {
        return ReadResult::Corrupt {
            reason: default_reason,
            dir: None,
            mtime,
        };
    };
    let dir = val
        .get("dir")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let found = val.get("format").and_then(Value::as_u64);
    if found != Some(u64::from(FORMAT)) {
        let label = format_label(found);
        return ReadResult::UnsupportedFormat {
            format: found,
            reason: format!(
                "状态文件 {} 的格式是 {label}，当前只接受格式 {FORMAT}。已保留原文件。该目录已停止自动记录，请运行 aigit setup --repair",
                path.display()
            ),
            dir,
            mtime,
        };
    }
    ReadResult::Corrupt {
        reason: default_reason,
        dir,
        mtime,
    }
}

pub(super) fn format_label(format: Option<u64>) -> String {
    format.map_or_else(|| "未知（格式号缺失或无效）".into(), |n| n.to_string())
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
    fn read_path_rejects_non_current_format_and_corrupt_files() {
        let root =
            std::env::temp_dir().join(format!("aigit-agent-read-path-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();

        assert!(matches!(
            read_path(&root.join("missing.json"), None).unwrap(),
            ReadResult::Missing
        ));

        let current = root.join("current.json");
        fs::write(&current, format!(r#"{{"format":{FORMAT},"dir":"/wt"}}"#)).unwrap();
        assert!(matches!(
            read_path(&current, Some("/wt")).unwrap(),
            ReadResult::Ok(st) if st.dir == "/wt"
        ));
        assert!(matches!(
            read_path(&current, Some("/other")).unwrap(),
            ReadResult::Corrupt { .. }
        ));

        for (name, body, want_fmt) in [
            (
                "fmt3.json",
                r#"{"format":3,"dir":"/wt","session":"s1"}"#,
                3u64,
            ),
            ("fmt8.json", r#"{"format":8,"dir":"/wt","session":{}}"#, 8),
            ("fmt9.json", r#"{"format":9,"dir":"/wt","inbox":{}}"#, 9),
            (
                "fmt10.json",
                r#"{"format":10,"dir":"/wt","repo":{"recorded":"abc"}}"#,
                10,
            ),
        ] {
            let p = root.join(name);
            fs::write(&p, body).unwrap();
            assert!(
                matches!(
                    read_path(&p, Some("/wt")).unwrap(),
                    ReadResult::UnsupportedFormat { format: Some(format), dir: Some(ref d), .. }
                        if format == want_fmt && d == "/wt"
                ),
                "expected UnsupportedFormat({want_fmt}) for {name}"
            );
        }

        let missing_peer = root.join("missing_peer.json");
        fs::write(
            &missing_peer,
            format!(
                r#"{{"format":{FORMAT},"dir":"/wt","inbox":{{"notes":[{{"key":"peer:abc","from":"aigit-agent","todo":false,"paths":["f.txt"],"text":"old"}}]}}}}"#
            ),
        )
        .unwrap();
        assert!(matches!(
            read_path(&missing_peer, Some("/wt")).unwrap(),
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
            ReadResult::UnsupportedFormat { format: Some(format), .. } if format == u64::from(FORMAT + 1)
        ));

        let empty_obj = root.join("empty.json");
        fs::write(&empty_obj, "{}").unwrap();
        assert!(matches!(
            read_path(&empty_obj, None).unwrap(),
            ReadResult::UnsupportedFormat { format: None, .. }
        ));

        let bad_json = root.join("bad.json");
        fs::write(&bad_json, "{broken").unwrap();
        assert!(matches!(
            read_path(&bad_json, None).unwrap(),
            ReadResult::Corrupt { .. }
        ));

        let truncated_json = root.join("truncated.json");
        fs::write(&truncated_json, r#"{"format":9,"dir":"#).unwrap();
        assert!(matches!(
            read_path(&truncated_json, None).unwrap(),
            ReadResult::Corrupt { .. }
        ));

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn lock_rejects_unsupported_format_and_preserves_state_and_sidecars() {
        let root = std::env::temp_dir().join(format!(
            "aigit-agent-lock-unsupported-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        let data = root.join("data");
        let dir = "/tmp/demo-unsupported";
        let path = state_path(&data, dir);
        let sidecar = seen_store::sidecar_path(&path);
        let log = looklog::log_path_for_state(&path).unwrap();
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::create_dir_all(log.parent().unwrap()).unwrap();

        for (field, expected) in [
            (r#""format":9,"#.to_owned(), "9".to_owned()),
            (r#""format":10,"#.to_owned(), "10".to_owned()),
            (r#""format":11,"#.to_owned(), "11".to_owned()),
            (
                format!(r#""format":{},"#, FORMAT + 1),
                (FORMAT + 1).to_string(),
            ),
            (String::new(), "格式号缺失或无效".to_owned()),
            (
                r#""format":"11","#.to_owned(),
                "格式号缺失或无效".to_owned(),
            ),
        ] {
            let state_bytes =
                format!(r#"{{{field}"dir":"{dir}","inbox":{{"reverted_seen":["reverted:l1"]}}}}"#)
                    .into_bytes();
            let sidecar_bytes = br#"{"session":"s1","heads":["abc"]}"#.to_vec();
            let log_bytes = b"#session 1 s1\nf.txt\n".to_vec();
            fs::write(&path, &state_bytes).unwrap();
            fs::write(&sidecar, &sidecar_bytes).unwrap();
            fs::write(&log, &log_bytes).unwrap();

            let err_light = lock_light(&data, dir)
                .err()
                .expect("lock_light must reject unsupported format");
            assert!(err_light.contains(&expected), "{err_light}");
            assert!(err_light.contains(&FORMAT.to_string()), "{err_light}");
            assert!(err_light.contains("已保留原文件"), "{err_light}");

            let err_full = lock(&data, dir)
                .err()
                .expect("lock must reject unsupported format");
            assert_eq!(err_full, err_light);

            assert_eq!(fs::read(&path).unwrap(), state_bytes);
            assert_eq!(fs::read(&sidecar).unwrap(), sidecar_bytes);
            assert_eq!(fs::read(&log).unwrap(), log_bytes);
        }

        let _ = fs::remove_dir_all(&root);
    }
}
