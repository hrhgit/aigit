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
use super::outcome;
use super::run::now;
use super::word::{CORE, Word};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

pub use super::store::{
    Locked, ReadResult, STALE_TMP_AGE, ScannedEntry, home, key, lock, lock_light, prune_missing,
    prune_stale_temps, read, read_path, rename_with_retry, scan_all, state_path, sync_dirs,
    temp_path, try_lock_wake,
};

/// The format of the files. A file of another format is rebuilt on the next hook.
pub const FORMAT: u32 = 7;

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

/// Whether the main session is currently busy or idle after a turn end.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum IdleState {
    #[default]
    Busy,
    Idle {
        since: u64,
        confirmed: bool,
    },
}

impl IdleState {
    pub fn is_busy(&self) -> bool {
        matches!(self, IdleState::Busy)
    }

    pub fn is_idle(&self) -> bool {
        matches!(self, IdleState::Idle { .. })
    }

    pub fn since(&self) -> Option<u64> {
        match *self {
            IdleState::Busy => None,
            IdleState::Idle { since, .. } => Some(since),
        }
    }

    pub fn is_unconfirmed(&self) -> bool {
        matches!(
            self,
            IdleState::Idle {
                confirmed: false,
                ..
            }
        )
    }
}

/// Kind of directory hold tracked in [`Session::holds`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum HoldKind {
    /// Short-lived foreground shell or multi-file edit tool hold (`BeforeTool`..`AfterTool`).
    ForegroundTool {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tool_id: Option<String>,
        /// True when an unclosed foreground hold at `BeforeModel` upgrades into
        /// a tracked background lease (e.g. agy async `run_command`, S-08).
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        may_promote_async: bool,
        /// Optional host task id (e.g. agy `<conv>/task-<stepIdx>`) carried across
        /// async promotion so `manage_task` can retire it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        task_id: Option<String>,
    },
    /// Background task or subagent lease for one agent.
    Background {
        /// True when acquired speculatively at `BeforeTool` before confirmation.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        provisional: bool,
        /// True when an untracked background source is active (e.g. Claude/Codex/dsh
        /// `AfterTool(background: true)` or `TurnEnd(background: true)` with no tracked
        /// `tool_ids`), so draining `tool_ids` alone does not release the lease.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        untracked: bool,
        /// In-flight tool call ids tracked under this background lease.
        #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
        tool_ids: BTreeSet<String>,
        /// Host task id (e.g. `<conv>/task-<stepIdx>`) -> tool call id.
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        task_ids: BTreeMap<String, String>,
    },
}

/// Active directory hold owned by one agent (`""` = main, non-empty = subagent).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Hold {
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub agent: String,
    pub key: String,
    pub kind: HoldKind,
    pub since: u64,
    /// Kernel `aigit hold` expiry (Unix seconds). `None` when `backgroundHold == 0`
    /// skipped spawning kernel `aigit hold`, or after a short kernel TTL expired
    /// while local background state remains active (S-07).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kernel_until: Option<u64>,
    /// Local state expiry (Unix seconds): equals `kernel_until` for foreground tools;
    /// decoupled from short `backgroundHold` TTL for background leases (S-07).
    pub active_until: u64,
    /// Target worktree root when holding another directory for a cross-dir visitor
    /// write (S-04); `None` means this directory itself.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_dir: Option<String>,
}

fn is_zero(n: &u64) -> bool {
    *n == 0
}

/// One-shot core note that the host could not carry at the moment it was
/// produced (e.g. agy `PostToolUse`), delivered on that agent's next moment
/// that can carry `Reply::Context` and cleared on turn/agent/session end (M-16).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct DeferredNote {
    /// Which agent should receive this note (`""` = main agent).
    pub agent: String,
    /// Unformatted core note body (rendered via `words::Message`).
    pub text: String,
}

/// One subagent registered in `session.agents`: its parent, last hook time,
/// whether it has ended, and whether host lineage lookup failed (cached so
/// subsequent hooks do not re-scan host storage).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AgentEntry {
    /// Direct superior (`""` = main agent).
    pub parent: String,
    /// When a hook from this subagent was last observed.
    pub last_seen: u64,
    /// Whether this subagent has finished.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub ended: bool,
    /// True when host lineage could not be resolved on disk.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub lineage_unknown: bool,
}

/// Unique subagent registry for a directory (`id -> {parent, last_seen, ended}`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct AgentRegistry(pub BTreeMap<String, AgentEntry>);

impl AgentRegistry {
    pub fn entry(&self, id: &str) -> Option<&AgentEntry> {
        self.0.get(id)
    }

    pub fn entry_mut(&mut self, id: &str) -> Option<&mut AgentEntry> {
        self.0.get_mut(id)
    }

    /// Transitional parent lookup for Round 10's unmodified `turn.rs:126`
    /// (`state.session.agents.get(agent)`).
    /// Deletion condition: remove once Round 10 updates `turn.rs` to use `entry`/`live_heir`.
    pub fn get(&self, id: &str) -> Option<&String> {
        self.0.get(id).map(|e| &e.parent)
    }

    pub fn contains_key(&self, id: &str) -> bool {
        self.0.contains_key(id)
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn clear(&mut self) {
        self.0.clear();
    }

    pub fn insert(&mut self, id: String, entry: AgentEntry) -> Option<AgentEntry> {
        self.0.insert(id, entry)
    }

    pub fn remove(&mut self, id: &str) -> Option<AgentEntry> {
        self.0.remove(id)
    }

    pub fn iter(&self) -> std::collections::btree_map::Iter<'_, String, AgentEntry> {
        self.0.iter()
    }

    pub fn keys(&self) -> std::collections::btree_map::Keys<'_, String, AgentEntry> {
        self.0.keys()
    }

    pub fn values(&self) -> std::collections::btree_map::Values<'_, String, AgentEntry> {
        self.0.values()
    }

    pub fn values_mut(&mut self) -> std::collections::btree_map::ValuesMut<'_, String, AgentEntry> {
        self.0.values_mut()
    }
}

/// Session-scoped state for one work directory. Reset in one place (`reset_for`).
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Session {
    /// The session last seen working here.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    /// Monotonic generation bumped on session reset/end so sidecar files from
    /// an earlier session or crashed write can never attach to this state (S-18).
    #[serde(default, skip_serializing_if = "is_zero")]
    pub session_gen: u64,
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
    /// Whether the main agent is busy or idle after a turn end.
    #[serde(default, skip_serializing_if = "IdleState::is_busy")]
    pub idle: IdleState,
    /// Result of the most recent attempt to wake an idle session.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub woken: Option<Woken>,
    /// Where to reach the session to wake it (`Host::wake_address`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub wake_to: Option<String>,
    /// Active foreground tool and per-agent background holds (`aigit hold`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub holds: Vec<Hold>,
    /// The reminder to commit was given in this session.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reminded: Option<String>,
    /// Size of the record of what was read (`readlog.rs`) after last rewrite.
    pub read_log: u64,
    /// Who last changed each file in this session: `""` main agent, else subagent.
    /// Persisted compactly in `<key>.seen.json` (`seen_store.rs`).
    #[serde(skip)]
    pub writers: BTreeMap<String, String>,
    /// Files each agent read or wrote, mapped to `HEAD` at that moment
    /// (`agent -> (path -> head)`). Persisted compactly in `<key>.seen.json`.
    #[serde(skip)]
    pub seen: BTreeMap<String, BTreeMap<String, String>>,
    /// Per-agent LRU access order for `seen` (oldest first), persisted in `<key>.seen.json`.
    #[serde(skip)]
    pub seen_order: BTreeMap<String, Vec<String>>,
    /// Write recency order for `writers` (oldest first), persisted in `<key>.seen.json`.
    #[serde(skip)]
    pub writers_order: Vec<String>,
    /// Whether `seen` / LRU order changed since loading and needs saving to `<key>.seen.json`.
    #[serde(skip)]
    pub seen_dirty: bool,
    /// Whether `reads/<key>.log` must be cleared alongside `<key>.seen.json` on next save.
    #[serde(skip)]
    pub(crate) readlog_reset: bool,
    /// Unique subagent registry (`id -> {parent, last_seen, ended}`).
    #[serde(skip_serializing_if = "AgentRegistry::is_empty")]
    pub agents: AgentRegistry,
    /// Files each agent's last tool call changed (for one-step-late delivery,
    /// keyed by agent id so concurrent subagents do not overwrite each other).
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub last_files: BTreeMap<String, Vec<String>>,
    /// One-shot core notes deferred for hosts that cannot reply after a tool.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub deferred_notes: Vec<DeferredNote>,
}

impl Session {
    /// Unified new-session / session-end reset for main state, sidecar
    /// (`<key>.seen.json`), and read log (`reads/<key>.log`).
    pub(crate) fn reset_session_generation(&mut self) {
        self.session_gen = self.session_gen.wrapping_add(1);
        self.read_log = 0;
        self.readlog_reset = true;
        self.holds.clear();
        self.writers.clear();
        self.seen.clear();
        self.seen_order.clear();
        self.writers_order.clear();
        self.seen_dirty = true;
        self.agents.clear();
        self.last_files.clear();
        self.deferred_notes.clear();
    }

    /// Reset all session-scoped fields when switching to a new session id,
    /// keeping monotonic `hook_seq`, current `host`, and `last_hook`.
    pub fn reset_for(&mut self, id: String) {
        self.id = Some(id);
        self.ended = None;
        self.idle = IdleState::Busy;
        self.woken = None;
        self.wake_to = None;
        self.reminded = None;
        self.reset_session_generation();
    }

    /// Clear active session state when the session ends.
    pub fn clear_on_end(&mut self, at: u64) {
        self.ended = Some(at);
        self.idle = IdleState::Busy;
        self.reset_session_generation();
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
    /// Cached `(main_commit, main_tree_sha)` so `same_as_main` skips `git rev-parse`
    /// while `main` has not moved (M-22).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub main_tree: Option<(String, String)>,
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
    /// Monotonic counter incremented on each main-agent `TurnStart` / `BeforeModel`.
    pub model_step: u64,
    /// Per-subagent `TurnStart` / `BeforeModel` step counters (isolated from main agent).
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub subagent_steps: BTreeMap<String, u64>,
    /// `model_step` (for `batch_agent`) when `batch` last received a non-test write.
    pub batch_step: u64,
    /// Agent that made the last non-test write into `batch` (`""` = main agent).
    #[serde(skip_serializing_if = "String::is_empty")]
    pub batch_agent: String,
    /// Whether this session has seen any `BeforeModel` boundary (per-batch separation).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub has_before_model: bool,
    /// Version that passed a foreground verification command with no later edits
    /// (Signal 3 lands it at `TurnEnd` instead of racing `git commit` mid-turn).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub checked_version: Option<String>,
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
    /// Workdir `HEAD` at the latest confirmed landing of this change, so later
    /// uncommitted edits never reuse an already-landed branch commit subject.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub landed_head: Option<String>,
    /// Highest landing queue entry already handled as terminal for this directory.
    pub handled_entry: i64,
}

impl LandingTrack {
    /// Current model step counter for `agent` (`""` = main agent).
    pub fn step_of(&self, agent: &str) -> u64 {
        if agent.is_empty() {
            self.model_step
        } else {
            self.subagent_steps.get(agent).copied().unwrap_or(0)
        }
    }

    /// Increment the model step counter for `agent` at `TurnStart` or `BeforeModel`.
    pub fn bump_step(&mut self, agent: &str, is_before_model: bool) {
        if is_before_model {
            self.has_before_model = true;
        }
        if agent.is_empty() {
            self.model_step = self.model_step.saturating_add(1);
        } else {
            let entry = self.subagent_steps.entry(agent.to_string()).or_insert(0);
            *entry = entry.saturating_add(1);
        }
    }

    /// Whether `agent` is still inside the same model step that last wrote to `batch`.
    pub fn same_model_step(&self, agent: &str) -> bool {
        let cur = self.step_of(agent);
        cur > 0 && cur == self.batch_step && self.batch_agent == agent
    }

    /// Record that `agent` made a non-test write into `batch` at its current step.
    pub fn record_batch_step(&mut self, agent: &str) {
        self.batch_step = self.step_of(agent);
        self.batch_agent.clear();
        self.batch_agent.push_str(agent);
    }

    /// Clear batched files and step metadata after enqueueing or settling.
    pub fn clear_batch(&mut self) {
        self.batch.clear();
        self.batch_step = 0;
        self.batch_agent.clear();
    }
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
    /// Workdir `HEAD` when this request was enqueued (recorded in `landed_head`
    /// once the request settles so its branch commit subject is not reused later).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub head: Option<String>,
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
        self.landing.clear_batch();
        self.landing.checked_version = None;
        self.landing.idle_steps = 0;
        self.landing.requests.clear();
        self.landing.last_rejected = None;
        self.landing.landed_version = None;
        // Keep `landed_head`: a catch-up merge commit created after closing
        // this change still has the already-landed local commit as its first
        // parent, so retaining `landed_head` prevents reusing its subject later.
        self.clear_alarm("conflict");
        self.clear_alarm("land_env");
        self.withdraw(CORE, conflict::FIRST);
        self.withdraw(CORE, conflict::AGAIN);
        self.withdraw(CORE, outcome::LAND_FAILED);
        self.withdraw(CORE, outcome::LAND_ENV);
        outcome::withdraw_queue_alarms(self);
    }

    /// Switch to a new session: close any unclosed prior session so its notes,
    /// background lease, writers, and subagents never leak into the new one.
    /// Unfinished todos from the last session count as unsaid and are delivered
    /// again by the usual rules.
    pub fn switch_session(&mut self, new_id: String) {
        let had_session = self.session.id.is_some();
        if had_session && self.session.ended.is_none() {
            self.close_session();
        } else {
            // Standalone subagents (session.id == None) or late subagents after
            // SessionEnd may still own todos, writers, or lineage (S-19).
            self.end_subagents();
        }
        self.session.reset_for(new_id);
        self.landing.subagent_steps.clear();
        self.landing.has_before_model = false;
        for w in self.inbox.words.iter_mut().filter(|w| w.todo && !w.done()) {
            w.said = None;
            w.told.clear();
            w.waking_until = None;
        }
        self.clear_due();
        super::caught_up::withdraw_all(self);
    }
}
