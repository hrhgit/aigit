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
//! empty or cut short. A file that does not read is taken as lost
//! (`recovered` is set) and what it held is worked out again from aigit;
//! one that reads but is old is caught where it matters (see
//! `DirState::version_seq`).

use super::run::now;
use super::word::Word;
use crate::platform;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

/// The format of the files. A file of another format is read as lost.
pub const FORMAT: u32 = 3;

/// How long to wait for another process holding a directory's lock.
const LOCK_WAIT: Duration = Duration::from_secs(30);

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct DirState {
    pub format: u32,
    /// The work directory.
    pub dir: String,
    /// The file could not be read and was started again.
    pub recovered: bool,
    /// The change this directory was last seen working on.
    pub change: Option<String>,
    /// The newest version of that change seen after a step, and its number
    /// within the change. A version is landed as "the version before this
    /// step" only when the step's own version is the next number: so a file
    /// that lost its last writes never has an old version landed.
    pub version: Option<String>,
    pub version_seq: i64,
    /// The tree of that version: what the files held. Words told for a
    /// version are checked against it (`DirState::behind`).
    pub version_tree: Option<String>,
    /// The main commit that version is based on. What a command changed is
    /// told from what main brought in between two versions by their own
    /// bases: the directory's base may have moved on before the next
    /// version is recorded (main brought in, seen at the start of a turn).
    pub version_base: Option<String>,
    /// Since when a command the agent left running in the background uses
    /// the directory: while set, `hold.rs` keeps main from being brought in.
    pub background: Option<u64>,
    /// The newest main commit seen: as aigit said it at the last look
    /// (`main` in `publish` and `status`), as `tell --main` read it, or
    /// read again after landing at the end of a turn. Words told for an
    /// older main are checked against it (`DirState::behind`).
    pub main: Option<String>,
    /// HEAD and the base (common ancestor with main) after the last step.
    pub head: Option<String>,
    pub base: Option<String>,
    /// Files written since landing was last asked for (relative paths).
    pub batch: Vec<String>,
    /// Monotonic counter incremented on each main-agent `TurnStart` or
    /// `BeforeModel` (`PreInvocation`), so parallel multi-file edits within
    /// one model step do not trigger mid-step Signal 4 landings.
    #[serde(default)]
    pub model_step: u64,
    /// `model_step` when `batch` last received a non-test write.
    #[serde(default)]
    pub batch_step: u64,
    /// Steps in a row that touched none of `batch`.
    pub idle_steps: u32,
    /// Landings asked for whose result has not been dealt with.
    pub requests: Vec<Request>,
    /// Most recent rejected landing (`version`, `main`, `reason`, `env_fault`),
    /// preventing repeated auto-re-enqueue of the exact same `(version, main)`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_rejected: Option<RejectedLanding>,
    /// The conflict with main, while there is one.
    pub main_conflict: Option<MainConflict>,
    /// Landing moments that passed without landing because of a conflict
    /// with main, ever.
    pub blocked: u64,
    /// The change that started first, of this one and another: cached
    /// order of start (the `seq` of the change's `opened` event).
    pub opened: BTreeMap<String, i64>,
    /// Main brought into this directory: up to which main commit the agent
    /// has been told (`caught_up_from`, base).
    pub caught_told: Option<(String, String)>,
    /// The newest version recorded here, of whatever change: what the
    /// files held then. Kept when the change closes; what main brought in
    /// is compared with it.
    pub recorded: Option<String>,
    /// Everything to be said: the core's own words and those other plugins
    /// pass on (`aigit agent tell`), in one kind of record (see `word.rs`).
    pub words: Vec<Word>,
    /// Who last changed each file: `""` the main agent, else a subagent.
    /// Words hung on files belong to whoever changed them.
    pub writers: BTreeMap<String, String>,
    /// Files the current session has read or written, mapped to the work
    /// directory's `HEAD` commit at that moment. Main catching up only tells
    /// the agent about files it had already seen before the new main came in.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub seen: BTreeMap<String, String>,
    /// The direct superior of each subagent seen (`""`: the main agent).
    /// A subagent whose superior the host did not tell is not listed.
    pub agents: BTreeMap<String, String>,
    /// Files the last tool call changed: words hung on them later are said
    /// at the next tool call (one step late).
    pub last_files: Vec<String>,
    /// The session last seen working here, and whether it has ended.
    pub session: Option<String>,
    pub session_ended: Option<u64>,
    /// The host of the last hook seen here (`event.host`).
    pub host: Option<String>,
    /// When the main agent became idle after a settled turn end with nothing
    /// left to continue; cleared on any subsequent hook or session end.
    pub idle: Option<u64>,
    /// The turn end behind `idle` was not known to be settled (`settled` was
    /// unknown), so only a host whose wake checks idleness may ring on it.
    pub idle_unsure: bool,
    /// Result of the most recent attempt to wake an idle session.
    pub woken: Option<Woken>,
    /// Where to reach the session to wake it (`Host::wake_address`).
    pub wake_to: Option<String>,
    /// When a hook last ran here.
    pub last_hook: u64,
    /// When the event reader first noticed something for this directory
    /// that no hook has looked at since.
    pub stirred: Option<u64>,
    /// Monotonic counter incremented each time `on-event` marks this directory
    /// `stirred`, so lockless wake refreshes can verify freshness.
    #[serde(default)]
    pub stir_seq: u64,
    /// Another wake caller arrived while a wake pass was in flight; re-check
    /// before releasing the wake lock.
    #[serde(default)]
    pub wake_dirty: bool,
    /// Highest landing queue entry already handled as terminal for this
    /// directory (used to reconcile lost `requests` after recovery without
    /// duplicating old rejections).
    #[serde(default)]
    pub handled_entry: i64,
    /// The reminder to commit was given in this session.
    pub reminded: Option<String>,
    /// Alarms kept until what caused them goes away.
    pub alarms: Vec<Alarm>,
    /// Size of the record of what was read (`readlog.rs`) after it was
    /// last rewritten.
    pub read_log: u64,
    /// Highest kernel event sequence number already applied to this directory
    /// by `on-event` (so retried event batches stay idempotent).
    #[serde(default)]
    pub event_seq: i64,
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

    /// Put up an alarm of this kind, unless one is up already.
    pub fn raise(&mut self, kind: &str, text: String) {
        if !self.alarms.iter().any(|a| a.kind == kind) {
            self.alarms.push(Alarm {
                kind: kind.into(),
                text,
                since: now(),
            });
        }
    }

    pub fn clear_alarm(&mut self, kind: &str) {
        self.alarms.retain(|a| a.kind != kind);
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

    /// Let go of the lock while `meanwhile` runs (what is held written back
    /// first), then take it again and read the state as others left it.
    pub fn pause(self, data: &Path, meanwhile: impl FnOnce()) -> Result<Locked, String> {
        let _ = self.save(false);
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
            && e.kind() != std::io::ErrorKind::NotFound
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
    let state = read(&path, dir);
    Ok(Locked {
        _lock: lock,
        path,
        state,
    })
}

/// A directory's state as last written, without its lock; `None` when there
/// is none or it does not read.
pub fn peek(data: &Path, dir: &str) -> Option<DirState> {
    let path = home(data).join("dirs").join(format!("{}.json", key(dir)));
    let state: DirState = serde_json::from_slice(&fs::read(path).ok()?).ok()?;
    (state.format == FORMAT && state.dir == dir).then_some(state)
}

/// Read a state file. Missing: a fresh state. Unreadable (cut short by a
/// power cut, another format): a fresh state marked `recovered`.
fn read(path: &Path, dir: &str) -> DirState {
    match fs::read(path) {
        Err(_) => DirState::fresh(dir),
        Ok(bytes) => match serde_json::from_slice::<DirState>(&bytes) {
            Ok(state) if state.format == FORMAT && state.dir == dir => state,
            _ => DirState {
                recovered: true,
                ..DirState::fresh(dir)
            },
        },
    }
}

fn write_atomic(path: &Path, state: &DirState, durable: bool) -> Result<(), String> {
    let text = serde_json::to_vec_pretty(state).map_err(|e| e.to_string())?;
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
    if let Err(e) = fs::rename(&tmp, path) {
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
