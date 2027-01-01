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
//! empty or cut short. A file that fails to parse as JSON (or fails current
//! schema checks) is taken as lost (`recovered` is set) and what it held is
//! worked out again from aigit; a file carrying another `format` version is
//! rejected loudly and preserved untouched on disk, and non-`NotFound` IO
//! errors propagate so a transient read error never overwrites live state.

use super::alarms;
use super::conflict;
use super::delivery::note::{CORE, Note};
use super::landing::{self, LandingTrack};
use super::snapshot::LandingView;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub use super::agents::{AgentEntry, AgentRegistry};
pub use super::prune::prune_missing;
pub use super::store::{
    Locked, ReadResult, STALE_TMP_AGE, ScannedEntry, home, key, lock, lock_light,
    prune_stale_temps, read, read_path, rename_with_retry, scan_all, state_path, sync_dirs,
    temp_path, try_lock_wake,
};

/// The only accepted on-disk format for per-directory state files.
/// Any other format version is rejected explicitly and preserved untouched.
pub const FORMAT: u32 = 13;

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct DirState {
    pub format: u32,
    /// The work directory.
    pub dir: String,
    /// The file could not be read as valid current-format JSON and was started again.
    pub recovered: bool,
    /// Host session lifecycle, idle/background holds, and per-session context.
    pub session: Session,
    /// Observed repository, change, version, conflict, and catch-up tracking.
    pub repo: RepoTrack,
    /// Landing batch, signal counters, check-start snapshots, and env report cursor.
    pub(super) landing: LandingTrack,
    /// Pending notes, alarms, event cursor, and wake coordination.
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

/// Confirmation state of one source keeping a background hold alive.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BgState {
    Pending,
    Confirmed,
}

/// Kind of directory hold tracked in [`Session::holds`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum HoldKind {
    /// Short-lived foreground shell or multi-file edit tool hold (`BeforeTool`..`AfterTool`).
    ForegroundTool {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tool_id: Option<String>,
        /// True when `Tool::background` was `None` (unknown sync vs async at
        /// `BeforeTool`), so an unclosed hold at `BeforeModel`/`TurnEnd(bg)`
        /// upgrades into a confirmed background source instead of draining.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        may_promote_async: bool,
        /// Optional host task id (e.g. agy `<conv>/task-<stepIdx>`) carried across
        /// async promotion so `Moment::TaskUpdate` can retire it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        task_id: Option<String>,
    },
    /// Background task or subagent hold for one agent, alive while any
    /// source remains (`source_id -> Pending | Confirmed`).
    Background {
        /// Active background sources keyed by `tool_id` (or `"call:<seq>"` for
        /// id-less pending `BeforeTool`, or `"turn-end"` for host-reported
        /// `TurnEnd(background: true)`).
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        sources: BTreeMap<String, BgState>,
        /// Host task id (e.g. `<conv>/task-<stepIdx>`) -> source key in `sources`.
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        task_ids: BTreeMap<String, String>,
        /// Per-source expiry timestamps (Unix seconds) so adding a new task
        /// never endlessly extends an older unclosed source; empty falls back
        /// to [`Hold::until`] (format-11 compatible).
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        source_until: BTreeMap<String, u64>,
    },
}

/// Active directory hold owned by one agent (`""` = main, non-empty = subagent
/// or `"visitor:..."` for a cross-directory visitor).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Hold {
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub agent: String,
    pub key: String,
    pub kind: HoldKind,
    pub since: u64,
    /// Single shared expiry timestamp (Unix seconds) for both local state and
    /// the kernel `aigit hold`.
    pub until: u64,
}

impl Hold {
    /// Single liveness predicate used for local checks, expiry, and kernel
    /// release. The 1-second grace avoids skipping `--release` or losing a
    /// hold across Unix second boundaries.
    pub fn is_live(&self, at: u64) -> bool {
        self.until.saturating_add(1) > at
    }

    /// Whether a specific background source key is still live at `at`.
    pub fn source_is_live(&self, source_key: &str, at: u64) -> bool {
        let HoldKind::Background { source_until, .. } = &self.kind else {
            return false;
        };
        source_until
            .get(source_key)
            .copied()
            .unwrap_or(self.until)
            .saturating_add(1)
            > at
    }

    /// Whether this hold is a background hold with at least one confirmed source.
    pub fn has_confirmed_background(&self) -> bool {
        matches!(
            &self.kind,
            HoldKind::Background { sources, .. }
                if sources.values().any(|s| *s == BgState::Confirmed)
        )
    }

    /// Whether this hold represents a live task currently running in the
    /// directory: an unclosed foreground tool hold (e.g. a parallel command
    /// before `BeforeModel` promotes it) or a background hold with active sources.
    pub fn is_open_task(&self, at: u64) -> bool {
        if !self.is_live(at) {
            return false;
        }
        match &self.kind {
            HoldKind::ForegroundTool { .. } => true,
            HoldKind::Background { sources, .. } => {
                sources.keys().any(|k| self.source_is_live(k, at))
            }
        }
    }
}

fn is_zero(n: &u64) -> bool {
    *n == 0
}

/// Session-scoped state for one work directory. Reset in one place (`reset_for`).
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Session {
    /// File sources observed during this session, stored with seen paths.
    #[serde(skip)]
    pub(super) origins: Vec<super::origin::Origin>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub(super) has_origins: bool,
    /// Work whose purpose each receiver already knows, stored with seen paths.
    #[serde(skip)]
    pub(super) introduced: super::origin::Introduced,
    /// Main's content dropped by whole-file writes and not checked off yet.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(super) overwrites: Vec<super::overwrite::Overwrite>,
    /// Cursor into the session roster. Selecting another root only swaps records.
    #[serde(flatten)]
    pub current: Root,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub peers: Vec<Root>,
    /// Directory lifetime of shared observations and receipts.
    #[serde(skip_serializing_if = "is_zero")]
    pub session_gen: u64,
    /// Actors with unfinished writes, expiring on the existing foreground clock.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub writing: BTreeMap<String, u64>,
    /// Active foreground tool and per-agent background holds (`aigit hold`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub holds: Vec<Hold>,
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
    /// path -> whose command was running when the file changed. Not proof of
    /// who wrote it, but someone to tell when `writers` has no answer.
    #[serde(skip)]
    pub during: BTreeMap<String, String>,
    /// Whether `seen` / LRU order changed since loading and needs saving to `<key>.seen.json`.
    #[serde(skip)]
    pub seen_dirty: bool,
    /// Whether `reads/<key>.log` must be cleared alongside `<key>.seen.json` on next save.
    #[serde(skip)]
    pub(crate) looklog_reset: bool,
    /// Unique subagent registry (`id -> {parent, last_seen, ended}`).
    #[serde(skip_serializing_if = "AgentRegistry::is_empty")]
    pub agents: AgentRegistry,
    /// Last HEAD observed by each agent (`""` = main) at any admitted hook,
    /// used to detect agent-initiated commits without misattributing external commits.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub agent_heads: BTreeMap<String, String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Root {
    #[serde(skip_serializing_if = "is_zero")]
    pub slot: u64,
    #[serde(skip_serializing_if = "is_zero")]
    pub generation: u64,
    /// The session last seen working here.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,

    /// When that session ended (`SessionEnd`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ended: Option<u64>,
    /// Host of the owning session. A subagent must never redirect its wake.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    /// Only a session with a verified program binding can be woken.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub binding: Option<crate::contract::HostBinding>,
    /// Monotonic counter incremented on every hook call in this session,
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
    /// The reminder to commit was given in this session.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reminded: Option<String>,
    /// Size of the look log (`looklog.rs`) after last rewrite.
    pub look_log: u64,
    /// Active standalone subagent identity for `looklog` when `session.id` is `None`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub look_agent: Option<String>,
    /// Tool call id for which `onWrite` already ran at `BeforeTool`, avoiding a
    /// duplicate `AfterTool` invocation for the same write call.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_write_hook_tool: Option<String>,
}

impl std::ops::Deref for Session {
    type Target = Root;
    fn deref(&self) -> &Root {
        &self.current
    }
}
impl std::ops::DerefMut for Session {
    fn deref_mut(&mut self) -> &mut Root {
        &mut self.current
    }
}

impl Session {
    /// Loading the sidecar is read-only. Callers that edit origins mark it dirty.
    pub(super) fn replace_origins(&mut self, origins: Vec<super::origin::Origin>) {
        self.has_origins = !origins.is_empty();
        self.origins = origins;
    }

    /// Start a fresh file context before loading a sidecar or switching sessions.
    /// Mark dirty only if the on-disk copy needs replacement or removal.
    pub(super) fn reset_file_context(&mut self, origins: Vec<super::origin::Origin>, dirty: bool) {
        self.replace_origins(origins);
        self.introduced.clear();
        self.seen.clear();
        self.seen_order.clear();
        self.writers.clear();
        self.writers_order.clear();
        self.during.clear();
        self.seen_dirty = dirty;
    }

    /// Identity tag written to the read-log header: the main session id when
    /// present, otherwise `agent:<id>` for a standalone subagent.
    pub fn looklog_tag(&self) -> Option<String> {
        if let Some(id) = self.id.as_deref() {
            Some(id.to_string())
        } else {
            self.look_agent.as_deref().map(|a| format!("agent:{a}"))
        }
    }

    /// Unified new-session / session-end reset for main state, sidecar
    /// (`<key>.seen.json`), and read log (`reads/<key>.log`).
    pub(crate) fn reset_session_generation(&mut self) {
        self.session_gen = self.session_gen.wrapping_add(1);
        self.binding = None;
        self.last_write_hook_tool = None;
        self.look_log = 0;
        self.look_agent = None;
        self.looklog_reset = true;
        // Preserve cross-directory visitor holds when the local session resets.
        self.holds
            .retain(|h| super::hold::is_visitor_agent(&h.agent));
        self.reset_file_context(Vec::new(), true);
        self.agents.clear();
        self.overwrites.clear();
        self.writing.clear();

        self.agent_heads.clear();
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

    /// Elapsed seconds since `last_hook` when `lim > 0`, `last_hook > 0`, and
    /// the session has been quiet for at least `lim` seconds.
    pub fn quiet_secs(&self, at: u64, lim: u64) -> Option<u64> {
        if lim == 0 || self.last_hook == 0 {
            return None;
        }
        let elapsed = at.saturating_sub(self.last_hook);
        (elapsed >= lim).then_some(elapsed)
    }

    /// Clear active session state when the session ends.
    pub fn clear_on_end(&mut self, at: u64) {
        self.reminded = None;
        self.ended = Some(at);
        self.idle = IdleState::Busy;
        self.wake_to = None;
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
    /// Main caught up into this directory: up to which commit told (`caught_up_from`, base).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub caught_told: Option<(String, String)>,
}

/// Pending notes, event cursor, and wake coordination.
/// Alarms are never persisted here; all alarms are computed dynamically in `alarms::compute`.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Inbox {
    /// Everything to be said: core notes and `tell` notes.
    pub notes: Vec<Note>,
    /// Revert commit SHAs already acknowledged in the CLI history window. None until the first snapshot.
    pub reverted_seen: Option<std::collections::BTreeSet<String>>,
    /// Total reverted landings reported by CLI on the last snapshot (`reverted_total`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reverted_total: Option<usize>,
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
pub struct MainConflict {
    pub paths: Vec<String>,
    /// Landing moments this conflict has blocked.
    pub count: u32,
    pub since: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Woken {
    pub at: u64,
    pub ok: bool,
    pub why: String,
}

/// The unlanded alarm applies only when no landing or conflict is pending.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum RepoWork {
    Clear,
    Unlanded,
    LandingOrConflict,
}

impl DirState {
    pub fn fresh(dir: &str) -> DirState {
        DirState {
            format: FORMAT,
            dir: dir.to_string(),
            ..DirState::default()
        }
    }

    /// Whether this directory currently has an open change whose latest version
    /// has not landed yet (using the kernel `LandingView` when available).
    pub fn has_unlanded_work(&self, view: Option<&LandingView>) -> bool {
        match view {
            Some(v) => v.has_unlanded_work(),
            None => self.repo.change.is_some() && self.repo.version.is_some(),
        }
    }

    /// Whether the kernel view shows an active in-flight landing request.
    pub fn has_active_landing(view: Option<&LandingView>) -> bool {
        view.and_then(|v| v.last_entry.as_ref())
            .is_some_and(|e| e.is_active_landing())
    }

    pub(super) fn repo_work(&self, view: Option<&LandingView>) -> RepoWork {
        if self.repo.main_conflict.is_some() || Self::has_active_landing(view) {
            RepoWork::LandingOrConflict
        } else if self.has_unlanded_work(view) {
            RepoWork::Unlanded
        } else {
            RepoWork::Clear
        }
    }

    pub fn has_publish_failed(&self) -> bool {
        self.note(CORE, super::turn::PUBLISH_FAILED).is_some()
    }

    /// Dormant directory: no unlanded work, no active landing request, no main
    /// conflict, no open task hold, and the session is either idle or quiet
    /// past a positive `alarm_after`. `caught_up` uses it to skip writing new
    /// `caught-up` notes; `status` uses it to keep a dormant directory's
    /// pending `caught-up` notes out of the top-level `held` (they stay listed
    /// under `dirs[].held` because they are still delivered on the next touch).
    pub fn is_idle_without_work(
        &self,
        view: Option<&LandingView>,
        at: u64,
        alarm_after: impl FnOnce() -> u64,
    ) -> bool {
        if self.repo_work(view) != RepoWork::Clear || super::hold::has_open_task(self, at) {
            return false;
        }
        if self.session.idle.is_idle() {
            return true;
        }
        self.session.quiet_secs(at, alarm_after()).is_some()
    }

    /// Clear every field scoped to an open change. Shared by `events.rs`
    /// (`closed`), `record::switch`, `landing::settle`, and `deliver::refresh`.
    pub fn close_change(&mut self) {
        self.session.woken = None;
        self.withdraw(CORE, alarms::WAKE_FAILED);
        self.repo.change = None;
        self.repo.version = None;
        self.repo.version_seq = 0;
        self.repo.version_tree = None;
        self.repo.version_base = None;
        self.repo.main_conflict = None;
        self.withdraw(CORE, conflict::FIRST);
        self.withdraw(CORE, conflict::AGAIN);
        landing::on_change_closed(self);
    }

    /// Switch to a new session: close any unclosed prior session so its notes,
    /// background holds, writers, and subagents never leak into the new one.
    /// Unfinished todos from the last session count as unsaid and are delivered
    /// again by the usual rules.
    pub fn switch_session(&mut self, new_id: String) {
        self.inbox.notes.retain(|note| note.access.is_none());
        let had_session = self.session.id.is_some();
        if had_session && self.session.ended.is_none() {
            self.close_session();
        }
        self.session.reset_for(new_id);
        landing::on_session_reset(self);
        self.withdraw(CORE, alarms::WAKE_FAILED);
        for w in self
            .inbox
            .notes
            .iter_mut()
            .filter(|w| w.is_unfinished_todo())
        {
            w.due_next_turn = false;
            w.said = None;
            w.told.clear();
            w.reset_delivery();
        }
        self.clear_due();
        super::caught_up::withdraw_all(self);
    }
}
