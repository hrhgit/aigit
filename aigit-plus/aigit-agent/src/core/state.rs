//! What the plugin remembers between hook calls, one file per work
//! directory under `<data>/agent/dirs/`.
//!
//! Every hook call is a new process, and several may run at once (parallel
//! tool calls, two sessions, `tell` from another plugin, `on-event`). A file
//! is changed only while holding its lock file (`<key>.lock`, an OS file
//! lock, released when the holder dies), and written the way git writes its
//! index: a new file, then a rename, so readers see the old or the new
//! whole file. Writes from hooks do not wait for the disk (like git); writes
//! whose success is told to someone outside (`tell`, `on-event`) do.
//!
//! After a power cut a file may be missing its last few writes, or be
//! empty or cut short. A file that fails to parse or has another format
//! version is taken as lost (`recovered` is set) and what it held is worked
//! out again from aigit; non-`NotFound` IO errors propagate so a transient
//! read error never overwrites live state with a blank file.

use super::conflict;
use super::run::now;
use super::timing;
use super::word::{CORE, Word};
use crate::platform;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime};

/// The format of the files. A file of another format is read as lost.
pub const FORMAT: u32 = 4;

/// How long to wait for another process holding a directory's lock.
const LOCK_WAIT: Duration = Duration::from_secs(30);

/// Default age after which crashed `*.tmp` leftovers are cleaned up.
pub const STALE_TMP_AGE: Duration = Duration::from_secs(3600);

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct DirState {
    pub format: u32,
    /// The work directory.
    pub dir: String,
    /// The file could not be read as valid current-format JSON and was started again.
    pub recovered: bool,
    /// Host session lifecycle, idle/background lease, and per-session context.
    pub session: Session,
    /// Observed repository, change, version, conflict, and catch-up tracking.
    pub repo: RepoTrack,
    /// Landing batch, signal counters, queue requests, and outcome tracking.
    pub landing: LandingTrack,
    /// Pending words, alarms, event cursor, and wake coordination.
    pub inbox: Inbox,
}

/// Active background command or subagent lease for a work directory.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Background {
    /// Since when the current background lease started (seconds since epoch).
    pub since: u64,
    /// True when acquired speculatively at `BeforeTool` before `AfterTool` or
    /// `TurnEnd(background: true)` confirmed that background work launched.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub provisional: bool,
    /// Tool call id from `BeforeTool` when supplied by the host.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_id: Option<String>,
}

/// Session-scoped state for one work directory. Reset in one place (`reset_for`).
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Session {
    /// The session last seen working here.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    /// When that session ended (`SessionEnd`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ended: Option<u64>,
    /// The host of the last hook seen here (`event.host`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    /// Monotonic counter incremented on every hook call in this directory,
    /// used for exact freshness checks across lock releases in `turn.rs` and `wake.rs`.
    pub hook_seq: u64,
    /// When a hook last ran here.
    pub last_hook: u64,
    /// When the main agent became idle after a turn end with nothing left to
    /// continue; cleared on any subsequent hook or session end.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub idle: Option<u64>,
    /// The turn end behind `idle` was not known to be settled (`settled()` was
    /// `None`), so only a host whose wake checks idleness may ring on it.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub idle_unsure: bool,
    /// Result of the most recent attempt to wake an idle session.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub woken: Option<Woken>,
    /// Where to reach the session to wake it (`Host::wake_address`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub wake_to: Option<String>,
    /// Active background work lease: while set, `hold.rs` keeps main from merging in.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub background: Option<Background>,
    /// The reminder to commit was given in this session.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reminded: Option<String>,
    /// Size of the record of what was read (`readlog.rs`) after last rewrite.
    pub read_log: u64,
    /// Who last changed each file in this session: `""` main agent, else subagent.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub writers: BTreeMap<String, String>,
    /// Files the current session read or wrote, mapped to `HEAD` at that moment.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub seen: BTreeMap<String, String>,
    /// The direct superior of each subagent seen (`""`: the main agent).
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub agents: BTreeMap<String, String>,
    /// Files the last tool call changed (for one-step-late delivery).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub last_files: Vec<String>,
}

impl Session {
    /// Reset all session-scoped fields when switching to a new session id,
    /// keeping monotonic `hook_seq`, current `host`, and `last_hook`.
    pub fn reset_for(&mut self, id: String) {
        self.id = Some(id);
        self.ended = None;
        self.idle = None;
        self.idle_unsure = false;
        self.woken = None;
        self.wake_to = None;
        self.background = None;
        self.reminded = None;
        self.read_log = 0;
        self.writers.clear();
        self.seen.clear();
        self.agents.clear();
        self.last_files.clear();
    }

    /// Clear active session state when the session ends.
    pub fn clear_on_end(&mut self, at: u64) {
        self.ended = Some(at);
        self.idle = None;
        self.idle_unsure = false;
        self.background = None;
        self.writers.clear();
        self.seen.clear();
        self.agents.clear();
        self.last_files.clear();
    }

    /// Record or refresh a speculative `BeforeTool` background lease without
    /// downgrading an already confirmed background lease.
    pub fn mark_background_provisional(&mut self, at: u64, tool_id: Option<String>) {
        match &mut self.background {
            Some(bg) if !bg.provisional => bg.since = at,
            _ => {
                self.background = Some(Background {
                    since: at,
                    provisional: true,
                    tool_id,
                });
            }
        }
    }

    /// Record or refresh a confirmed background lease (`AfterTool` or `TurnEnd`).
    pub fn mark_background_confirmed(&mut self, at: u64) {
        self.background = Some(Background {
            since: at,
            provisional: false,
            tool_id: None,
        });
    }

    /// Clear a speculative `BeforeTool` lease if no confirming hook arrived.
    pub fn clear_provisional_background(&mut self) {
        if self.background.as_ref().is_some_and(|b| b.provisional) {
            self.background = None;
        }
    }
}

/// Repository and open-change state observed from aigit/git.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct RepoTrack {
    /// The change this directory was last seen working on.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub change: Option<String>,
    /// The newest version of that change seen after a step, and its number.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    pub version_seq: i64,
    /// The tree of that version (`DirState::behind`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version_tree: Option<String>,
    /// The main commit that version is based on.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version_base: Option<String>,
    /// The newest main commit seen.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub main: Option<String>,
    /// HEAD and base (common ancestor with main) after the last step.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub head: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub base: Option<String>,
    /// The conflict with main, while there is one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub main_conflict: Option<MainConflict>,
    /// Landing moments that passed without landing because of a conflict with main.
    pub blocked: u64,
    /// Cached `opened` event `seq` per change for peer-conflict ordering.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub opened: BTreeMap<String, i64>,
    /// Main brought into this directory: up to which commit told (`caught_up_from`, base).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub caught_told: Option<(String, String)>,
    /// The newest version recorded here, of whatever change; kept when change closes.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub recorded: Option<String>,
}

/// Landing batching, signal counters, queue requests, and outcome tracking.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct LandingTrack {
    /// Files written since landing was last asked for (Signal 4/5 and `Request.files`).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub batch: Vec<String>,
    /// Monotonic counter incremented on each main-agent `BeforeModel`.
    pub model_step: u64,
    /// `model_step` when `batch` last received a non-test write.
    pub batch_step: u64,
    /// Steps in a row that touched none of `batch`.
    pub idle_steps: u32,
    /// Landings asked for whose result has not been dealt with.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub requests: Vec<Request>,
    /// Most recent rejected landing (`version`, `main`, `reason`, `env_fault`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_rejected: Option<RejectedLanding>,
    /// Latest version of the current change already confirmed as landed or noop.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub landed_version: Option<String>,
    /// Highest landing queue entry already handled as terminal for this directory.
    pub handled_entry: i64,
}

/// Pending words, alarms, event cursor, and wake coordination.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Inbox {
    /// Everything to be said: core words and `tell` words.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub words: Vec<Word>,
    /// Alarms kept until what caused them goes away.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub alarms: Vec<Alarm>,
    /// Highest kernel event sequence number already applied by `on-event`.
    pub event_seq: i64,
    /// When the event reader first noticed something for this directory.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stirred: Option<u64>,
    /// Monotonic counter incremented each time `on-event` marks `stirred`.
    pub stir_seq: u64,
    /// Another wake caller arrived while a wake pass was in flight.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub wake_dirty: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Request {
    pub entry: i64,
    pub version: String,
    /// Which signal asked: turn_end, commit, check, new_place, idle.
    pub signal: String,
    pub at: u64,
    /// The batch of files this landing carries: a failure is hung on them.
    pub files: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct RejectedLanding {
    pub version: String,
    pub main: String,
    pub reason: String,
    pub env_fault: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct MainConflict {
    pub paths: Vec<String>,
    /// Landing moments this conflict has blocked.
    pub count: u32,
    pub since: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Alarm {
    pub kind: String,
    pub text: String,
    pub since: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Woken {
    pub at: u64,
    pub ok: bool,
    pub why: String,
}

impl DirState {
    pub fn fresh(dir: &str) -> DirState {
        DirState {
            format: FORMAT,
            dir: dir.to_string(),
            ..DirState::default()
        }
    }

    /// Whether the directory currently has an open change whose latest recorded
    /// version has not yet landed.
    pub fn has_unlanded_work(&self) -> bool {
        match (&self.repo.change, &self.repo.version) {
            (Some(_), Some(ver)) => self.landing.landed_version.as_deref() != Some(ver.as_str()),
            _ => false,
        }
    }

    pub fn alarm_text(&self, kind: &str) -> Option<&str> {
        self.inbox
            .alarms
            .iter()
            .find(|a| a.kind == kind)
            .map(|a| a.text.as_str())
    }

    /// Put up an alarm of this kind, unless one is up already.
    pub fn raise(&mut self, kind: &str, text: String) {
        if !self.inbox.alarms.iter().any(|a| a.kind == kind) {
            self.inbox.alarms.push(Alarm {
                kind: kind.into(),
                text,
                since: now(),
            });
        }
    }

    pub fn clear_alarm(&mut self, kind: &str) {
        self.inbox.alarms.retain(|a| a.kind != kind);
    }

    /// Clear every field scoped to an open change. Shared by `events.rs`
    /// (`closed`), `record::switch`, and `deliver::refresh`.
    pub fn close_change(&mut self) {
        self.repo.change = None;
        self.repo.version = None;
        self.repo.version_seq = 0;
        self.repo.version_tree = None;
        self.repo.version_base = None;
        self.repo.main_conflict = None;
        self.landing.batch.clear();
        self.landing.batch_step = 0;
        self.landing.idle_steps = 0;
        self.landing.requests.clear();
        self.landing.last_rejected = None;
        self.landing.landed_version = None;
        self.clear_alarm("conflict");
        self.clear_alarm("land_env");
        self.withdraw(CORE, conflict::FIRST);
        self.withdraw(CORE, conflict::AGAIN);
        self.withdraw(CORE, timing::LAND_FAILED);
        self.withdraw(CORE, timing::LAND_ENV);
        timing::withdraw_queue_alarms(self);
    }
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
        write_atomic(&self.path, &self.state, durable)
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

    /// Remove a deleted worktree's state file and read log. Lock files
    /// (`.lock` / `.wake.lock`) are intentionally left in place so concurrent
    /// `flock` callers never lock different inodes.
    pub fn remove(self, data: &Path) -> Result<(), String> {
        let key = key(&self.state.dir);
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

/// Take a directory's lock and read its state.
pub fn lock(data: &Path, dir: &str) -> Result<Locked, String> {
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
    let state = read(&path, dir)?;
    Ok(Locked {
        _lock: lock,
        path,
        state,
    })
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

fn write_atomic(path: &Path, state: &DirState, durable: bool) -> Result<(), String> {
    let text = serde_json::to_vec(state).map_err(|e| e.to_string())?;
    let tmp = temp_path(path);
    let mut file = platform::create_private_file(&tmp)
        .map_err(|e| format!("没能写 {}：{e}", tmp.display()))?;
    let write_res = file
        .write_all(&text)
        .and_then(|()| if durable { file.sync_all() } else { Ok(()) });
    drop(file);
    if let Err(e) = write_res {
        let _ = fs::remove_file(&tmp);
        return Err(format!("没能写 {}：{e}", tmp.display()));
    }
    if let Err(e) = rename_with_retry(&tmp, path) {
        let _ = fs::remove_file(&tmp);
        return Err(format!("没能写 {}：{e}", path.display()));
    }
    if durable && let Some(parent) = path.parent() {
        // Where directories cannot be opened this way the rename is as
        // durable as the system makes it.
        let _ = File::open(parent).and_then(|d| d.sync_all());
    }
    Ok(())
}

/// Every directory's state, as last written (no locks taken).
pub fn all(data: &Path) -> Vec<DirState> {
    let dirs = home(data).join("dirs");
    let Ok(entries) = fs::read_dir(&dirs) else {
        return Vec::new();
    };
    let mut out: Vec<DirState> = entries
        .flatten()
        .filter(|e| e.path().extension().is_some_and(|x| x == "json"))
        .filter_map(|e| serde_json::from_slice(&fs::read(e.path()).ok()?).ok())
        .filter(|s: &DirState| s.format == FORMAT)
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

        // Non-zero max_age keeps a freshly created tmp file.
        prune_stale_temps(&root, Duration::from_secs(3600));
        assert!(old_tmp.exists());

        // Zero max_age prunes the tmp file while leaving json and lock untouched.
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
