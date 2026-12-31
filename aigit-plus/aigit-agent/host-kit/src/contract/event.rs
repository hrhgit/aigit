//! Host-neutral normalized event and fact data shared across all adapters and the core.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::PathBuf;

/// Lifecycle state reported by a host background-task management event.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskState {
    Running,
    Finished,
    Unknown,
}

/// When the host called us.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Moment {
    /// A session starts, resumes, or starts again after compaction.
    SessionStart,
    /// A host session has been disposed or is shutting down.
    SessionEnd,
    /// Someone starts a turn (the user's prompt).
    TurnStart,
    /// Inside a turn, right before the model is asked again
    /// (agy's PreInvocation).
    BeforeModel,
    /// A tool is about to run.
    BeforeTool,
    /// A tool has run.
    AfterTool,
    /// The host says the turn is over.
    TurnEnd,
    /// A host management/status tool reported background task progress.
    /// `task_id: None` with `TaskState::Finished` means zero background tasks remain running.
    TaskUpdate {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        task_id: Option<String>,
        state: TaskState,
    },
}

/// One call from a host, in the same shape for every host.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HookEvent {
    /// Host id used for repository registration.
    pub host: String,
    pub moment: Moment,
    /// Resolved hook name, including when the host only supplies it via argv.
    #[serde(default)]
    pub hook_name: String,
    /// The host's id for the session (session id, thread id,
    /// conversation id).
    pub session: Option<String>,
    /// Present when a child agent, rather than the top-level agent, caused
    /// this hook. Hosts that do not identify the caller leave this unknown.
    pub subagent: Option<Subagent>,
    /// The directory the session works in.
    pub cwd: Option<PathBuf>,
    /// For `BeforeTool` and `AfterTool`.
    pub tool: Option<Tool>,
    /// The user's original prompt when this hook reports it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt: Option<String>,
    /// For `TurnEnd`.
    pub turn_end: Option<TurnEnd>,
    /// The payload as the host sent it.
    #[serde(default)]
    pub raw: Value,
}

impl HookEvent {
    /// Host-provided start reason (such as startup, resume or compact).
    pub fn session_source(&self) -> Option<&str> {
        (self.moment == Moment::SessionStart)
            .then(|| self.raw.get("source")?.as_str())
            .flatten()
            .map(str::trim)
            .filter(|s| !s.is_empty())
    }

    /// Clone all structured fields while leaving native `raw` payload behind.
    pub(super) fn without_raw(&self) -> Self {
        Self {
            host: self.host.clone(),
            moment: self.moment.clone(),
            hook_name: self.hook_name.clone(),
            session: self.session.clone(),
            subagent: self.subagent.clone(),
            cwd: self.cwd.clone(),
            tool: self.tool.clone(),
            prompt: self.prompt.clone(),
            turn_end: self.turn_end.clone(),
            raw: Value::Null,
        }
    }

    pub fn is_subagent_end(&self) -> bool {
        self.moment == Moment::TurnEnd
            && self.subagent.as_ref().and_then(|actor| actor.moment) == Some(SubagentMoment::End)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Subagent {
    /// The host's id for this child agent, when available.
    pub id: Option<String>,
    /// The host's role or agent type, when available.
    pub kind: Option<String>,
    /// None means unknown, not necessarily the root agent.
    #[serde(default)]
    pub parent: Option<String>,
    /// True only when the host identifies the direct parent as the root.
    #[serde(default)]
    pub parent_is_root: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub moment: Option<SubagentMoment>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SubagentMoment {
    End,
}

/// One 1-based inclusive line range read by a partial file-reading tool call.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReadRange {
    pub path: PathBuf,
    pub start: usize,
    pub end: usize,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Tool {
    /// The host's name for the tool.
    pub name: String,
    /// The host's id for this call, when it has one.
    pub id: Option<String>,
    /// Files this call writes, creates, deletes or moves (both ends of a
    /// move), as the host gave them: absolute, or relative to `cwd`.
    /// `None` when the adapter cannot tell (shell commands, tools it does
    /// not know). `Some(vec![])` for a tool known not to write files.
    pub writes: Option<Vec<PathBuf>>,
    /// Files this call overwrites as a whole (e.g. Claude `Write`, agy
    /// `write_file`/`write_to_file`, dsh `write`, `apply_patch` `Add File`),
    /// compared at `AfterTool` with what main brought in and was not read yet.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub whole_file_writes: Vec<PathBuf>,
    /// Files this call reads whole, as the host gave them, for tools whose
    /// purpose is reading one file (Claude's `Read` and the like). Empty
    /// when the call reads no file or the adapter cannot tell which: such a
    /// call does not count as having read anything.
    #[serde(default)]
    pub reads: Vec<PathBuf>,
    /// Line ranges read by a partial file read (`start..=end`, 1-based
    /// inclusive), used to clear only the covered `caught-up` hunks.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub read_ranges: Vec<ReadRange>,
    /// Paths this call reads or searches, whole or in part (files, or the
    /// directories a search or listing looks in), as the host gave them:
    /// what `aigit agent status` lists as read. A search not given a path
    /// names none. A browsing hint cannot prove a file was read in full.
    #[serde(default)]
    pub looks: Vec<PathBuf>,
    /// The command line, for shell-like tools.
    pub command: Option<String>,
    /// After the call: did it succeed? `None` when the host does not say.
    pub ok: Option<bool>,
    /// Whether the call runs in the background: `Some(true)` = background,
    /// `Some(false)` = foreground/finished, `None` = unknown at `BeforeTool`
    /// (may transparently continue running asynchronously across `BeforeModel`).
    #[serde(default)]
    pub background: Option<bool>,
    /// Host-level task id associated with this call when derivable from the
    /// payload (e.g. agy `<conversationId>/task-<stepIdx>`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_id: Option<String>,
}

impl Tool {
    pub fn has_write_paths(&self) -> bool {
        self.writes.as_ref().is_some_and(|paths| !paths.is_empty())
            || !self.whole_file_writes.is_empty()
    }
}

/// How the turn itself stopped, independent of whether background work remains.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TurnOutcome {
    /// The host confirms the turn stopped normally (e.g. agy `NO_TOOL_CALL`,
    /// dsh `completed`, Claude/Codex normal `Stop` without failure markers).
    Normal,
    /// The turn stopped due to an error, interruption, or limit (e.g. Claude
    /// `StopFailure`, agy `Stop` with `error` or non-normal `terminationReason`,
    /// Codex `Interrupt`, dsh error/abort).
    Failed,
    /// The host did not provide enough information to prove whether the turn
    /// stopped normally.
    #[default]
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TurnEnd {
    /// How the turn itself stopped, orthogonal to [`Self::background`].
    #[serde(default)]
    pub outcome: TurnOutcome,
    /// Whether the host reports background work still running at turn end:
    /// `Some(true)` = background tasks/jobs/subagents are still running;
    /// `Some(false)` = host confirms none remain; `None` = host did not say.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub background: Option<bool>,
    /// The specific hook can keep this turn active by returning Continue.
    /// Some hosts report failed or post-hoc endings at the same moment.
    #[serde(default)]
    pub can_continue: bool,
    /// The assistant's last message when the host reports it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply: Option<String>,
    /// This turn was itself kept going by a `Reply::Continue` (Claude's
    /// `stop_hook_active`, agy's `continuationActive`).
    #[serde(default)]
    pub continued: bool,
}

/// Unified turn-end classification derived in one place from the orthogonal
/// [`TurnEnd::outcome`] and [`TurnEnd::background`] facts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TurnDisposition {
    /// The turn failed, was aborted, or hit a limit: never continue, stay busy.
    Failed,
    /// The turn did not fail, and the host reports background work still running.
    WaitingBackground,
    /// The turn ended normally and the host confirmed no background work remains.
    Complete,
    /// Neither failed nor confirmed complete (either outcome or background is unknown).
    Unverified,
}

impl TurnEnd {
    /// Classify this turn end from its orthogonal [`Self::outcome`] and
    /// [`Self::background`] facts.
    pub fn disposition(&self) -> TurnDisposition {
        if self.outcome == TurnOutcome::Failed {
            TurnDisposition::Failed
        } else if self.background == Some(true) {
            TurnDisposition::WaitingBackground
        } else if self.outcome == TurnOutcome::Normal && self.background == Some(false) {
            TurnDisposition::Complete
        } else {
            TurnDisposition::Unverified
        }
    }
}

/// Resolved subagent parent relationship returned by lazy lineage lookup.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Lineage {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parent: Option<String>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub parent_is_root: bool,
}
