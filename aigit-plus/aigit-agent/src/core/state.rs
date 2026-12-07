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
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// The format of the files. A file of another format is read as lost.
pub const FORMAT: u32 = 1;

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
    /// HEAD and the base (common ancestor with main) after the last step.
    pub head: Option<String>,
    pub base: Option<String>,
    /// Files written since landing was last asked for (relative paths).
    pub batch: Vec<String>,
    /// Steps in a row that touched none of `batch`.
    pub idle_steps: u32,
    /// Landings asked for whose result has not been dealt with.
    pub requests: Vec<Request>,
    /// The conflict with main, while there is one.
    pub main_conflict: Option<MainConflict>,
    /// Landing moments that passed without landing because of a conflict
    /// with main, ever.
    pub blocked: u64,
    /// Conflicts with other open changes already mentioned: `with` and paths.
    pub peers_told: Vec<PeerTold>,
    /// The change that started first, of this one and another: cached
    /// order of start (the `seq` of the change's `opened` event).
    pub opened: BTreeMap<String, i64>,
    /// Main brought into this directory: up to which main commit the agent
    /// has been told (`caught_up_from`, base).
    pub caught_told: Option<(String, String)>,
    /// Where the stretch of main not yet handed over starts, and what the
    /// directory held before it (a version; `None`: main as it was).
    pub caught_start: Option<String>,
    pub caught_before: Option<String>,
    /// The newest version recorded here, of whatever change: what the
    /// files held then. Kept when the change closes; what main brought in
    /// is compared with it.
    pub recorded: Option<String>,
    /// Messages from other plugins (`aigit agent tell`), by key.
    pub notes: BTreeMap<String, Note>,
    /// What the core has to say and has not said yet.
    pub said: Vec<Said>,
    /// The session last seen working here, and whether it has ended.
    pub session: Option<String>,
    pub session_ended: Option<u64>,
    /// When a hook last ran here.
    pub last_hook: u64,
    /// When the event reader first noticed something for this directory
    /// that no hook has looked at since.
    pub stirred: Option<u64>,
    /// The reminder to commit was given in this session.
    pub reminded: Option<String>,
    /// Alarms kept until what caused them goes away.
    pub alarms: Vec<Alarm>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Request {
    pub entry: i64,
    pub version: String,
    /// Which signal asked: turn_end, commit, check, new_place, idle.
    pub signal: String,
    pub at: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct MainConflict {
    pub paths: Vec<String>,
    /// Landing moments this conflict has blocked.
    pub count: u32,
    /// Files whose editing was refused once.
    pub denied: Vec<String>,
    pub since: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PeerTold {
    pub with: String,
    pub paths: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Note {
    pub text: String,
    pub interrupt: bool,
    pub since: u64,
    /// When it was handed to the agent; `None` while it waits.
    pub delivered: Option<u64>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Said {
    /// What it is about, so that a newer one replaces it.
    pub key: String,
    pub text: String,
    /// A request to act on, rather than a note to read.
    pub interrupt: bool,
    pub since: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Alarm {
    pub kind: String,
    pub text: String,
    pub since: u64,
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

    /// Something to say that replaces what was waiting under the same key.
    /// Once the session has ended, notes are not kept (see `drop_notes`).
    pub fn say(&mut self, key: &str, interrupt: bool, text: String) {
        if self.session_ended.is_some() && !interrupt {
            self.unsay(key);
            return;
        }
        let since = self
            .said
            .iter()
            .find(|s| s.key == key)
            .map_or_else(now, |s| s.since);
        self.said.retain(|s| s.key != key);
        self.said.push(Said {
            key: key.into(),
            text,
            interrupt,
            since,
        });
    }

    pub fn unsay(&mut self, key: &str) {
        self.said.retain(|s| s.key != key);
    }

    /// The session ended: notes waiting to be said are dropped, nobody will
    /// read them. The core's own are taken out, as when handed over; those
    /// from other plugins are marked handed over, so `tell` answers
    /// `waiting: false` and the same words are not said again until
    /// `--clear`. Interrupts wait for the next session.
    pub fn drop_notes(&mut self) {
        self.said.retain(|s| s.interrupt);
        let at = now();
        for note in self.notes.values_mut() {
            if note.delivered.is_none() && !note.interrupt {
                note.delivered = Some(at);
            }
        }
    }

    /// Messages from other plugins that have not been handed over.
    pub fn waiting_notes(&self) -> impl Iterator<Item = (&String, &Note)> {
        self.notes.iter().filter(|(_, n)| n.delivered.is_none())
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

/// One directory's state, with its lock held until this is dropped.
pub struct Locked {
    _lock: File,
    path: PathBuf,
    pub state: DirState,
}

impl Locked {
    /// Write the state back. `durable`: wait for the disk, for what is
    /// about to be told as done to someone outside.
    pub fn save(&self, durable: bool) -> Result<(), String> {
        write_atomic(&self.path, &self.state, durable)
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
    let tmp = path.with_extension("json.new");
    let mut file = File::create(&tmp).map_err(|e| format!("没能写 {}：{e}", tmp.display()))?;
    file.write_all(&text)
        .and_then(|()| if durable { file.sync_all() } else { Ok(()) })
        .map_err(|e| format!("没能写 {}：{e}", tmp.display()))?;
    drop(file);
    fs::rename(&tmp, path).map_err(|e| format!("没能写 {}：{e}", path.display()))?;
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
