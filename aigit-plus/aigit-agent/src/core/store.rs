//! On-disk persistence and OS file locking for per-directory [`DirState`].
//!
//! Files live under `<data>/agent/dirs/<hash>.json`, mutated only while holding
//! `<hash>.lock` and written atomically via `aigit_plugin_kit::fsutil`
//! (unique `*.tmp` + retry rename). Non-`NotFound` read errors propagate so
//! transient IO errors never overwrite live state with a blank file (M-12).

use super::seen_store;
use super::state::{
    DirState, FORMAT, Inbox, LandingTrack, MainConflict, RepoTrack, Request, Session, Woken,
};
use aigit_plugin_kit::fsutil;
use serde::Deserialize;
use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

pub use aigit_plugin_kit::fsutil::{
    STALE_TMP_AGE, prune_stale_temps, rename_with_retry, temp_path,
};

/// How long to wait for another process holding a directory's lock.
const LOCK_WAIT: Duration = Duration::from_secs(30);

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
    _lock: File,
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
    /// Sidecar is persisted or removed *before* `<key>.json` so a crash
    /// between the two writes never pairs a new main generation with an older
    /// sidecar (S-18), and `seen_dirty` is cleared after persisting (L-08).
    pub fn save(&mut self, durable: bool) -> Result<(), String> {
        seen_store::save_if_dirty(&self.path, &self.state.session, durable, durable)?;
        self.state.session.seen_dirty = false;
        write_atomic(&self.path, &self.state, durable, durable)
    }

    /// Write the state back with `file.sync_all()` + atomic rename, deferring
    /// the parent directory `sync_all()` to a single batch [`sync_dirs`] call (M-01).
    pub fn save_file_durable(&mut self) -> Result<(), String> {
        seen_store::save_if_dirty(&self.path, &self.state.session, true, false)?;
        self.state.session.seen_dirty = false;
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

    /// Remove a deleted worktree's sidecar, state file, and read log. Lock files
    /// (`.lock` / `.wake.lock`) are intentionally left in place so concurrent
    /// `flock` callers never lock different inodes.
    pub fn remove(self, data: &Path) -> Result<(), String> {
        let key = key(&self.state.dir);
        seen_store::remove(&self.path, false)?;
        if let Err(e) = fs::remove_file(&self.path)
            && e.kind() != io::ErrorKind::NotFound
        {
            return Err(format!("没能删 {}：{e}", self.path.display()));
        }
        let read_log = home(data).join("reads").join(format!("{key}.log"));
        let _ = fs::remove_file(read_log);
        Ok(())
    }
}

/// Fsync `<data>/agent/dirs` once after a batch of [`Locked::save_file_durable`] writes (M-01).
pub fn sync_dirs(data: &Path) {
    let dirs = home(data).join("dirs");
    let _ = fsutil::sync_dir(&dirs);
}

/// Take a non-blocking per-directory wake lock so concurrent `tell`/`on-event`
/// callers do not send duplicate wakes while `<key>.lock` is released during I/O.
pub fn try_lock_wake(data: &Path, dir: &str) -> Result<Option<File>, String> {
    let lock_path = home(data)
        .join("dirs")
        .join(format!("{}.wake.lock", key(dir)));
    fsutil::try_lock_file(&lock_path).map_err(|e| format!("没能锁上 {}：{e}", lock_path.display()))
}

/// Take a directory's lock and read its full state (including `<key>.seen.json`).
pub fn lock(data: &Path, dir: &str) -> Result<Locked, String> {
    lock_inner(data, dir, true)
}

/// Take a directory's lock without loading `<key>.seen.json` (for `on-event`
/// events that do not allocate word owners, and `hold`, M-10).
pub fn lock_light(data: &Path, dir: &str) -> Result<Locked, String> {
    lock_inner(data, dir, false)
}

enum ReadOutcome {
    Loaded(DirState),
    Fresh(DirState),
    Recovered(DirState),
}

fn lock_inner(data: &Path, dir: &str, load_seen: bool) -> Result<Locked, String> {
    let dirs = home(data).join("dirs");
    let key = key(dir);
    let lock_path = dirs.join(format!("{key}.lock"));
    let lock = fsutil::lock_file(&lock_path, LOCK_WAIT)
        .map_err(|e| format!("没能锁上 {}：{e}", lock_path.display()))?;
    let path = dirs.join(format!("{key}.json"));
    let (mut state, mut seen_loaded) = match read(&path, dir)? {
        ReadOutcome::Loaded(s) => (s, false),
        ReadOutcome::Fresh(mut s) => {
            // S-19(1): never attach an orphan sidecar to a brand-new state.
            if seen_store::sidecar_path(&path).exists() {
                s.session.seen_dirty = true;
            }
            (s, true)
        }
        ReadOutcome::Recovered(mut s) => {
            // S-19(1): never resurrect an orphan sidecar when rebuilding corrupt
            // or old-format state; force removal on next save.
            s.session.seen_dirty = true;
            (s, true)
        }
    };
    if !seen_loaded {
        if load_seen {
            if seen_store::load(&path, &mut state.session)? {
                state.recovered = true;
            }
            seen_loaded = true;
        } else if seen_store::check_legacy_inline(&path, &mut state.session)? {
            state.recovered = true;
            seen_loaded = true;
        }
    }
    Ok(Locked {
        _lock: lock,
        path,
        state,
        seen_loaded,
    })
}

/// Read a state file. Missing (`NotFound`): fresh state. Corrupt or wrong
/// format: fresh state marked `recovered`. Other IO errors (`PermissionDenied`,
/// `EIO`, `EISDIR`, etc.) fail loudly so live state is never overwritten.
fn read(path: &Path, dir: &str) -> Result<ReadOutcome, String> {
    match fs::read(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            Ok(ReadOutcome::Fresh(DirState::fresh(dir)))
        }
        Err(e) => Err(format!("没能读 {}：{e}", path.display())),
        Ok(bytes) => match serde_json::from_slice::<DirState>(&bytes) {
            Ok(state) if state.format == FORMAT && state.dir == dir => {
                Ok(ReadOutcome::Loaded(state))
            }
            _ => Ok(ReadOutcome::Recovered(DirState {
                recovered: true,
                ..DirState::fresh(dir)
            })),
        },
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
/// `seen`, `agents`, `last_files`, `opened`, or `batch` (M-10). Also returns
/// how many `.json` state files could not be read or parsed as JSON (L-11) so
/// `status` surfaces corruption immediately rather than silently hiding it.
pub fn all_for_status(data: &Path) -> (Vec<DirState>, usize) {
    let dirs = home(data).join("dirs");
    let Ok(entries) = fs::read_dir(&dirs) else {
        return (Vec::new(), 0);
    };
    let mut out = Vec::new();
    let mut corrupt = 0usize;
    for entry in entries.flatten() {
        let path = entry.path();
        if !is_state_json(&path) {
            continue;
        }
        let Ok(bytes) = fs::read(&path) else {
            corrupt += 1;
            continue;
        };
        let Ok(s) = serde_json::from_slice::<StatusFile>(&bytes) else {
            corrupt += 1;
            continue;
        };
        if s.format != FORMAT {
            continue;
        }
        out.push(DirState {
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
        });
    }
    out.sort_by(|a, b| a.dir.cmp(&b.dir));
    (out, corrupt)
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
