//! On-disk persistence and OS file locking for per-directory [`DirState`].
//!
//! Files live under `<data>/agent/dirs/<hash>.json`, mutated only while holding
//! `<hash>.lock` and written atomically via unique temp files (`*.tmp`) +
//! rename. Non-`NotFound` read errors propagate so transient IO errors never
//! overwrite live state with a blank file (M-12).

use super::seen_store;
use super::state::{
    Background, DirState, FORMAT, Inbox, LandingTrack, MainConflict, RepoTrack, Request, Session,
    Woken,
};
use crate::platform;
use serde::Deserialize;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime};

/// How long to wait for another process holding a directory's lock.
const LOCK_WAIT: Duration = Duration::from_secs(30);

/// Default age after which crashed `*.tmp` leftovers are cleaned up.
pub const STALE_TMP_AGE: Duration = Duration::from_secs(3600);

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

/// Unique temp filename in the same directory as `path`, avoiding fixed `.new`
/// collisions with lockless readers on Windows and concurrent writers.
pub fn temp_path(path: &Path) -> PathBuf {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "tmp".into());
    path.with_file_name(format!("{name}.{}.{seq}.tmp", std::process::id()))
}

/// Remove `*.tmp` crash leftovers in `dir` whose modification time is older
/// than `max_age`. Best-effort; ignores unreadable entries.
pub fn prune_stale_temps(dir: &Path, max_age: Duration) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let cutoff = SystemTime::now().checked_sub(max_age);
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().is_none_or(|ext| ext != "tmp") {
            continue;
        }
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        let stale = match (meta.modified().ok(), cutoff) {
            (Some(modified), Some(cutoff)) => modified <= cutoff,
            _ => max_age.is_zero(),
        };
        if stale {
            let _ = fs::remove_file(path);
        }
    }
}

/// One directory's state, with its lock held until this is dropped.
pub struct Locked {
    _lock: File,
    path: PathBuf,
    pub state: DirState,
}

impl Locked {
    /// Path to the state JSON file on disk.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Write the state back. `durable`: wait for the disk, for what is
    /// about to be told as done to someone outside.
    pub fn save(&self, durable: bool) -> Result<(), String> {
        write_atomic(&self.path, &self.state, durable, durable)?;
        seen_store::save_if_dirty(&self.path, &self.state.session, durable)
    }

    /// Write the state back with `file.sync_all()` + atomic rename, deferring
    /// the parent directory `sync_all()` to a single batch [`sync_dirs`] call (M-01).
    pub fn save_file_durable(&self) -> Result<(), String> {
        write_atomic(&self.path, &self.state, true, false)?;
        seen_store::save_if_dirty(&self.path, &self.state.session, true)
    }

    /// Let go of the lock while `meanwhile` runs (writing current state back
    /// first and propagating any save error), then take it again and read the
    /// state as others left it.
    pub fn pause(self, data: &Path, meanwhile: impl FnOnce()) -> Result<Locked, String> {
        self.save(false)?;
        let dir = self.state.dir.clone();
        drop(self);
        meanwhile();
        lock(data, &dir)
    }

    /// Remove a deleted worktree's state file, sidecar, and read log. Lock files
    /// (`.lock` / `.wake.lock`) are intentionally left in place so concurrent
    /// `flock` callers never lock different inodes.
    pub fn remove(self, data: &Path) -> Result<(), String> {
        let key = key(&self.state.dir);
        if let Err(e) = fs::remove_file(&self.path)
            && e.kind() != io::ErrorKind::NotFound
        {
            return Err(format!("没能删 {}：{e}", self.path.display()));
        }
        seen_store::remove(&self.path);
        let read_log = home(data).join("reads").join(format!("{key}.log"));
        let _ = fs::remove_file(read_log);
        Ok(())
    }
}

/// Fsync `<data>/agent/dirs` once after a batch of [`Locked::save_file_durable`] writes (M-01).
pub fn sync_dirs(data: &Path) {
    let dirs = home(data).join("dirs");
    let _ = File::open(&dirs).and_then(|d| d.sync_all());
}

/// Take a non-blocking per-directory wake lock so concurrent `tell`/`on-event`
/// callers do not send duplicate wakes while `<key>.lock` is released during I/O.
pub fn try_lock_wake(data: &Path, dir: &str) -> Result<Option<File>, String> {
    let dirs = home(data).join("dirs");
    fs::create_dir_all(&dirs).map_err(|e| format!("没能建目录 {}：{e}", dirs.display()))?;
    let lock_path = dirs.join(format!("{}.wake.lock", key(dir)));
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&lock_path)
        .map_err(|e| format!("没能打开 {}：{e}", lock_path.display()))?;
    match file.try_lock() {
        Ok(()) => Ok(Some(file)),
        Err(fs::TryLockError::WouldBlock) => Ok(None),
        Err(e) => Err(format!("没能锁上 {}：{e}", lock_path.display())),
    }
}

/// Take a directory's lock and read its full state (including `<key>.seen.json`).
pub fn lock(data: &Path, dir: &str) -> Result<Locked, String> {
    lock_inner(data, dir, true)
}

/// Take a directory's lock without loading `<key>.seen.json` (for `on-event`,
/// `tell`, and `hold`, which do not read `session.seen`, M-10).
pub fn lock_light(data: &Path, dir: &str) -> Result<Locked, String> {
    lock_inner(data, dir, false)
}

fn lock_inner(data: &Path, dir: &str, load_seen: bool) -> Result<Locked, String> {
    let dirs = home(data).join("dirs");
    fs::create_dir_all(&dirs).map_err(|e| format!("没能建目录 {}：{e}", dirs.display()))?;
    let key = key(dir);
    let lock_path = dirs.join(format!("{key}.lock"));
    let lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&lock_path)
        .map_err(|e| format!("没能打开 {}：{e}", lock_path.display()))?;
    let until = Instant::now() + LOCK_WAIT;
    loop {
        match lock.try_lock() {
            Ok(()) => break,
            Err(fs::TryLockError::WouldBlock) if Instant::now() < until => {
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(e) => return Err(format!("没能锁上 {}：{e}", lock_path.display())),
        }
    }
    let path = dirs.join(format!("{key}.json"));
    let mut state = read(&path, dir)?;
    if load_seen {
        seen_store::load(&path, &mut state.session);
    } else {
        seen_store::check_legacy_inline(&path, &mut state.session);
    }
    Ok(Locked {
        _lock: lock,
        path,
        state,
    })
}

/// Minimal state projection needed by `hold.rs` (skips `writers`, `words`,
/// `seen`, etc. on 4 Hz polls, M-10).
#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct HoldState {
    pub background: Option<Background>,
    pub ended: Option<u64>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct HoldFile {
    format: u32,
    dir: String,
    session: HoldState,
}

/// Read only `session.background` and `session.ended` without taking the lock
/// or parsing heavy maps (`hold.rs`, M-10).
pub fn peek_hold_result(data: &Path, dir: &str) -> io::Result<Option<HoldState>> {
    let path = state_path(data, dir);
    let bytes = match fs::read(&path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    let Ok(file) = serde_json::from_slice::<HoldFile>(&bytes) else {
        return Ok(None);
    };
    Ok((file.format == FORMAT && file.dir == dir).then_some(file.session))
}

/// A directory's state as last written, without its lock; distinguishes
/// transient IO errors (e.g. Windows sharing violations) from missing/corrupt
/// state so lockless pollers (`hold.rs`) can retry safely.
pub fn peek_result(data: &Path, dir: &str) -> io::Result<Option<DirState>> {
    let path = state_path(data, dir);
    let bytes = match fs::read(&path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    let Ok(state) = serde_json::from_slice::<DirState>(&bytes) else {
        return Ok(None);
    };
    Ok((state.format == FORMAT && state.dir == dir).then_some(state))
}

/// Read a state file. Missing (`NotFound`): fresh state. Corrupt or wrong
/// format: fresh state marked `recovered`. Other IO errors (`PermissionDenied`,
/// `EIO`, `EISDIR`, etc.) fail loudly so live state is never overwritten.
fn read(path: &Path, dir: &str) -> Result<DirState, String> {
    match fs::read(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(DirState::fresh(dir)),
        Err(e) => Err(format!("没能读 {}：{e}", path.display())),
        Ok(bytes) => match serde_json::from_slice::<DirState>(&bytes) {
            Ok(state) if state.format == FORMAT && state.dir == dir => Ok(state),
            _ => Ok(DirState {
                recovered: true,
                ..DirState::fresh(dir)
            }),
        },
    }
}

/// Rename `tmp` over `path`, retrying briefly on transient Windows sharing
/// violations caused by lockless readers.
pub fn rename_with_retry(tmp: &Path, path: &Path) -> io::Result<()> {
    let mut delay = Duration::from_millis(5);
    for attempt in 0..6 {
        match fs::rename(tmp, path) {
            Ok(()) => return Ok(()),
            Err(e)
                if attempt < 5
                    && (platform::is_sharing_violation(&e)
                        || e.kind() == io::ErrorKind::PermissionDenied) =>
            {
                std::thread::sleep(delay);
                delay = (delay * 2).min(Duration::from_millis(40));
            }
            Err(e) => return Err(e),
        }
    }
    unreachable!()
}

fn write_atomic(
    path: &Path,
    state: &DirState,
    sync_file: bool,
    sync_parent: bool,
) -> Result<(), String> {
    let text = serde_json::to_vec(state).map_err(|e| e.to_string())?;
    let tmp = temp_path(path);
    let mut file = platform::create_private_file(&tmp)
        .map_err(|e| format!("没能写 {}：{e}", tmp.display()))?;
    let write_res = file
        .write_all(&text)
        .and_then(|()| if sync_file { file.sync_all() } else { Ok(()) });
    drop(file);
    if let Err(e) = write_res {
        let _ = fs::remove_file(&tmp);
        return Err(format!("没能写 {}：{e}", tmp.display()));
    }
    if let Err(e) = rename_with_retry(&tmp, path) {
        let _ = fs::remove_file(&tmp);
        return Err(format!("没能写 {}：{e}", path.display()));
    }
    if sync_parent && let Some(parent) = path.parent() {
        // Where directories cannot be opened this way the rename is as
        // durable as the system makes it.
        let _ = File::open(parent).and_then(|d| d.sync_all());
    }
    Ok(())
}

fn is_state_json(path: &Path) -> bool {
    path.file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.ends_with(".json") && !n.ends_with(".seen.json"))
}

/// Every directory's state, as last written (no locks taken).
pub fn all(data: &Path) -> Vec<DirState> {
    let dirs = home(data).join("dirs");
    let Ok(entries) = fs::read_dir(&dirs) else {
        return Vec::new();
    };
    let mut out: Vec<DirState> = entries
        .flatten()
        .filter(|e| is_state_json(&e.path()))
        .filter_map(|e| serde_json::from_slice(&fs::read(e.path()).ok()?).ok())
        .filter(|s: &DirState| s.format == FORMAT)
        .collect();
    out.sort_by(|a, b| a.dir.cmp(&b.dir));
    out
}

/// Lightweight per-directory metadata for `events.rs` target resolution (M-01/M-10).
#[derive(Debug)]
pub struct DirMeta {
    pub dir: String,
    pub change: Option<String>,
    pub request_entries: Vec<i64>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct MetaFile {
    format: u32,
    dir: String,
    repo: MetaRepo,
    landing: MetaLanding,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct MetaRepo {
    change: Option<String>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct MetaLanding {
    requests: Vec<MetaReq>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct MetaReq {
    entry: i64,
}

/// Scan every directory's lightweight metadata once (skips `seen`, `writers`, `words`).
pub fn all_meta(data: &Path) -> Vec<DirMeta> {
    let dirs = home(data).join("dirs");
    let Ok(entries) = fs::read_dir(&dirs) else {
        return Vec::new();
    };
    let mut out: Vec<DirMeta> = entries
        .flatten()
        .filter(|e| is_state_json(&e.path()))
        .filter_map(|e| serde_json::from_slice::<MetaFile>(&fs::read(e.path()).ok()?).ok())
        .filter(|m| m.format == FORMAT)
        .map(|m| DirMeta {
            dir: m.dir,
            change: m.repo.change,
            request_entries: m.landing.requests.into_iter().map(|r| r.entry).collect(),
        })
        .collect();
    out.sort_by(|a, b| a.dir.cmp(&b.dir));
    out
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct StatusFile {
    format: u32,
    dir: String,
    recovered: bool,
    session: StatusSession,
    repo: StatusRepo,
    landing: StatusLanding,
    inbox: Inbox,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct StatusSession {
    id: Option<String>,
    ended: Option<u64>,
    last_hook: u64,
    idle: Option<u64>,
    woken: Option<Woken>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct StatusRepo {
    change: Option<String>,
    version: Option<String>,
    version_tree: Option<String>,
    main: Option<String>,
    main_conflict: Option<MainConflict>,
    blocked: u64,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct StatusLanding {
    requests: Vec<Request>,
    landed_version: Option<String>,
}

/// Read every directory's status-relevant fields without allocating `writers`,
/// `seen`, `agents`, `last_files`, `opened`, or `batch` (M-10).
pub fn all_for_status(data: &Path) -> Vec<DirState> {
    let dirs = home(data).join("dirs");
    let Ok(entries) = fs::read_dir(&dirs) else {
        return Vec::new();
    };
    let mut out: Vec<DirState> = entries
        .flatten()
        .filter(|e| is_state_json(&e.path()))
        .filter_map(|e| serde_json::from_slice::<StatusFile>(&fs::read(e.path()).ok()?).ok())
        .filter(|s| s.format == FORMAT)
        .map(|s| DirState {
            format: s.format,
            dir: s.dir,
            recovered: s.recovered,
            session: Session {
                id: s.session.id,
                ended: s.session.ended,
                last_hook: s.session.last_hook,
                idle: s.session.idle,
                woken: s.session.woken,
                ..Session::default()
            },
            repo: RepoTrack {
                change: s.repo.change,
                version: s.repo.version,
                version_tree: s.repo.version_tree,
                main: s.repo.main,
                main_conflict: s.repo.main_conflict,
                blocked: s.repo.blocked,
                ..RepoTrack::default()
            },
            landing: LandingTrack {
                requests: s.landing.requests,
                landed_version: s.landing.landed_version,
                ..LandingTrack::default()
            },
            inbox: s.inbox,
        })
        .collect();
    out.sort_by(|a, b| a.dir.cmp(&b.dir));
    out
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
}
