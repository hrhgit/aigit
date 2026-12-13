//! The contract between the host adapters and the core of aigit-agent.
//!
//! Every host (Claude Code, Codex, agy, dsh) runs
//! `aigit-agent hook <host> [<hook>]` with its own hook payload on stdin.
//! The host's adapter turns the payload into a `HookEvent`, the core decides
//! a `Reply`, and the adapter turns the reply into what the host expects on
//! stdout, plus the exit code.
//!
//! This is the shared interface for every adapter. Host-specific behavior
//! belongs in the corresponding file under `hosts/`.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::{Path, PathBuf};

/// Schema version for normalized [`HookInput`] passed across the adapter/core boundary.
pub const CONTRACT_VERSION: u32 = 1;

fn default_contract_version() -> u32 {
    CONTRACT_VERSION
}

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
    /// Host id, either built in or selected in this repository.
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
    pub fn without_raw(&self) -> Self {
        Self {
            host: self.host.clone(),
            moment: self.moment.clone(),
            hook_name: self.hook_name.clone(),
            session: self.session.clone(),
            subagent: self.subagent.clone(),
            cwd: self.cwd.clone(),
            tool: self.tool.clone(),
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
    /// checked at `BeforeTool` against unread `caught-up` notes.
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
    /// names none. Only recorded, never used to say anything.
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

/// What the core wants said back.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Reply {
    /// Say nothing; the host goes on as usual.
    Nothing,
    /// Text the agent reads now: next to a tool's result, or at the start
    /// of a session, a turn or a model call.
    Context { text: String },
    /// Before a tool runs: refuse the call and show `reason` as an error.
    Deny { reason: String },
    /// At the end of a turn: do not end it; go on with `reason`.
    Continue { reason: String },
}

/// What the adapter prints and the exit code.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Output {
    pub stdout: String,
    pub stderr: String,
    pub code: i32,
}

impl Output {
    /// Nothing on stdout, exit 0: the host goes on as usual.
    pub fn quiet() -> Output {
        Output::default()
    }

    /// One line of JSON on stdout, exit 0.
    pub fn json(value: &Value) -> Output {
        Output {
            stdout: format!("{value}\n"),
            ..Output::default()
        }
    }
}

/// Single-source declaration of which `BeforeTool` calls need parsing / holds.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ToolHoldSpec {
    /// Foreground shell / multi-file edit tool names held from `BeforeTool` to `AfterTool`.
    pub foreground_tools: &'static [&'static str],
    /// Exact tool names that declare background work at `BeforeTool`.
    pub background_tools: &'static [&'static str],
    /// Boolean `tool_input` / `args` keys that declare background work when `true`.
    pub background_bool_keys: &'static [&'static str],
    /// Tool names that overwrite whole files and must be checked against unread
    /// `caught-up` notes at `BeforeTool` (without acquiring a foreground hold).
    pub whole_file_write_tools: &'static [&'static str],
}

impl ToolHoldSpec {
    pub fn matches_tool_name(&self, name: &str) -> bool {
        self.foreground_tools.contains(&name)
            || self.background_tools.contains(&name)
            || self.whole_file_write_tools.contains(&name)
    }

    pub fn needs_foreground_hold(&self, name: &str) -> bool {
        self.foreground_tools.contains(&name)
    }
}

/// Host-declared lifecycle and reply capabilities.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct HostCapabilities {
    /// Whether this host emits `BeforeModel` hooks between tool batches in
    /// normal operation (Codex omits `PreModelRequest`, so denied foreground
    /// holds are reclaimed on subsequent `AfterTool` progress, M-06).
    pub before_model: bool,
    /// Per-moment capability to return `Reply::Context` directly to the agent.
    pub context_session_start: bool,
    pub context_turn_start: bool,
    pub context_before_model: bool,
    pub context_before_tool: bool,
    pub context_after_tool: bool,
    pub context_task_update: bool,
}

impl HostCapabilities {
    pub fn can_context(&self, moment: &Moment) -> bool {
        match moment {
            Moment::SessionStart => self.context_session_start,
            Moment::TurnStart => self.context_turn_start,
            Moment::BeforeModel => self.context_before_model,
            Moment::BeforeTool => self.context_before_tool,
            Moment::AfterTool => self.context_after_tool,
            Moment::TaskUpdate { .. } => self.context_task_update,
            Moment::SessionEnd | Moment::TurnEnd => false,
        }
    }
}

/// Reply variants this specific hook invocation can return to its host.
/// `Reply::Nothing` is always valid.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ReplyCapabilities {
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub context: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub deny: bool,
    #[serde(rename = "continue", skip_serializing_if = "std::ops::Not::not")]
    pub continue_turn: bool,
}

impl ReplyCapabilities {
    /// Whether this invocation can carry `reply` back to the host.
    pub fn allows(&self, reply: &Reply) -> bool {
        match reply {
            Reply::Nothing => true,
            Reply::Context { .. } => self.context,
            Reply::Deny { .. } => self.deny,
            Reply::Continue { .. } => self.continue_turn,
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

/// Wake-address witness extracted from a hook event without expensive I/O.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum WakeWitness {
    /// No wake address observed on this call; preserve any stored address.
    #[default]
    Keep,
    /// Explicit opaque wake address witnessed by this hook.
    Address { address: String },
    /// Stateful or deferred wake address (e.g. cached port discovery).
    Deferred {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        hint: Option<String>,
    },
}

/// Reverse-wake capabilities declared independently of hook parsing/rendering.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct WakeCapabilities {
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub can_wake: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub checks_idle: bool,
}

/// The program that opened a session. This evidence lives inside the base,
/// separately from the public HookInput wire format.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostBinding {
    pub program: PathBuf,
    pub stamp: aigit_plugin_kit::platform::FileStamp,
    pub wake: WakeCapabilities,
}

/// Normalized, host-neutral facts and per-call capabilities consumed by the core.
/// Native `raw` payloads stay inside the host adapter (`event.raw == Value::Null`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HookInput {
    #[serde(default = "default_contract_version")]
    pub version: u32,
    pub event: HookEvent,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_source: Option<String>,
    #[serde(default)]
    pub replies: ReplyCapabilities,
    #[serde(default)]
    pub before_model: bool,
    #[serde(default)]
    pub foreground_hold: bool,
    #[serde(default)]
    pub wake_witness: WakeWitness,
}

/// Lazy lookups invoked by the core ONLY when directory state proves an
/// expensive host query is needed (always called outside the directory lock).
pub trait HookResolvers {
    /// Trusted selection made by the base, never deserialized from an event.
    fn binding(&self) -> Option<&HostBinding> {
        None
    }

    fn can_resolve_lineage(&self) -> bool {
        false
    }

    fn resolve_lineage(&self) -> Option<Lineage> {
        None
    }

    fn needs_wake_resolve(&self, _prev: Option<&str>) -> bool {
        false
    }

    fn resolve_wake_address(&self, _prev: Option<&str>) -> Option<String> {
        None
    }
}

/// Zero-cost resolver for adapters with no deferred lookups.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoResolvers;

impl HookResolvers for NoResolvers {}

/// Thin bridge adapting a native [`Host`] + [`HookEvent`] into [`HookResolvers`].
pub struct HostHookResolvers<'a> {
    host: &'a dyn Host,
    event: &'a HookEvent,
}

impl<'a> HostHookResolvers<'a> {
    pub fn new(host: &'a dyn Host, event: &'a HookEvent) -> Self {
        Self { host, event }
    }
}

impl HookResolvers for HostHookResolvers<'_> {
    fn can_resolve_lineage(&self) -> bool {
        self.host.can_resolve_lineage()
    }

    fn resolve_lineage(&self) -> Option<Lineage> {
        self.host
            .resolve_lineage(self.event)
            .map(|(parent, parent_is_root)| Lineage {
                parent,
                parent_is_root,
            })
    }

    fn needs_wake_resolve(&self, prev: Option<&str>) -> bool {
        self.host.needs_wake_resolve(self.event, prev)
    }

    fn resolve_wake_address(&self, prev: Option<&str>) -> Option<String> {
        self.host.wake_address_with_prev(self.event, prev)
    }
}

/// Minimal reverse-wake interface consumed by `core/wake.rs`.
pub trait WakeAdapter {
    fn wake_capabilities(&self) -> WakeCapabilities;
    fn wake(&self, call: &WakeCall) -> WakeOutcome;
}

/// Lookup table resolving a stored `session.host` id to its [`WakeAdapter`].
pub trait WakeRegistry {
    /// This is a pure lookup. Any filesystem or adapter work belongs in wake().
    fn bound(&self, host: &str, binding: Option<&HostBinding>) -> Option<Box<dyn WakeAdapter>> {
        if binding.is_some() {
            return None;
        }
        self.get(host)
    }

    fn get(&self, host: &str) -> Option<Box<dyn WakeAdapter>>;
}

/// Adapts a boxed native [`Host`] into [`WakeAdapter`].
pub struct HostWakeAdapter(pub Box<dyn Host>);

impl WakeAdapter for HostWakeAdapter {
    fn wake_capabilities(&self) -> WakeCapabilities {
        WakeCapabilities {
            can_wake: self.0.can_wake(),
            checks_idle: self.0.wake_checks_idle(),
        }
    }

    fn wake(&self, call: &WakeCall) -> WakeOutcome {
        self.0.wake(call)
    }
}

/// Normalize a reply by turning whitespace-only `Context`/`Continue` into `Nothing`.
pub fn normalize_reply(reply: &Reply) -> &Reply {
    crate::hosts::non_empty_reply(reply)
}

/// One host's adapter.
pub trait Host {
    /// Host id, either built in or selected in this repository.
    fn name(&self) -> &'static str;

    /// Extract structured fields from `payload` without cloning `payload` into
    /// `raw`. `hook` is the hook name given on the command line.
    /// `Ok(None)`: a hook this adapter does not use.
    fn parse_fields(
        &self,
        hook: Option<&str>,
        payload: &Value,
    ) -> Result<Option<HookEvent>, String>;

    /// Turn the host's payload into an event, moving a clone into `HookEvent::raw`.
    /// Shares the exact same single parse path as [`Self::parse_owned`].
    fn parse(&self, hook: Option<&str>, payload: &Value) -> Result<Option<HookEvent>, String> {
        self.parse_owned(hook, payload.clone())
    }

    /// Same as [`Self::parse`], taking ownership of `payload` so hook calls move
    /// it into `HookEvent::raw` without deep-cloning. Disk-based subagent
    /// lineage resolution is always deferred to [`Self::resolve_lineage`].
    fn parse_owned(&self, hook: Option<&str>, payload: Value) -> Result<Option<HookEvent>, String> {
        let Some(mut ev) = self.parse_fields(hook, &payload)? else {
            return Ok(None);
        };
        ev.raw = payload;
        Ok(Some(ev))
    }

    /// Payload keys carrying the hook name for this host (checked in order).
    fn hook_field_keys(&self) -> &'static [&'static str] {
        &["hook_event_name"]
    }

    /// Whether two hook names refer to the same hook for this host.
    fn same_hook_name(&self, cli: &str, payload: &str) -> bool {
        cli == payload
    }

    /// Whether `hook_name` is this host's `BeforeTool` hook.
    fn is_before_tool_hook(&self, hook_name: &str) -> bool {
        hook_name == "PreToolUse"
    }

    /// Whether this host supports lazy disk-based lineage resolution when
    /// subagent parent fields are absent.
    fn can_resolve_lineage(&self) -> bool {
        true
    }

    /// Lazily resolve a subagent's `(parent, parent_is_root)` from host disk
    /// logs only when the core has not yet recorded that subagent in state (L-11).
    fn resolve_lineage(&self, _event: &HookEvent) -> Option<(Option<String>, bool)> {
        None
    }

    /// Explicit normalized session start source extracted from native payload.
    fn session_source(&self, event: &HookEvent) -> Option<String> {
        event.session_source().map(str::to_string)
    }

    /// Single-source `BeforeTool` hold table used by both the stdin fast-path
    /// scanner and `needs_foreground_hold`.
    fn before_tool_spec(&self) -> ToolHoldSpec {
        ToolHoldSpec::default()
    }

    /// Whether a foreground `BeforeTool` call should acquire a short-lived
    /// kernel `aigit hold` until `AfterTool` (shell commands and multi-file
    /// edits whose execution would be disrupted by a background catch-up merge).
    fn needs_foreground_hold(&self, tool: &Tool) -> bool {
        self.before_tool_spec().needs_foreground_hold(&tool.name)
    }

    /// Lifecycle and per-moment reply capabilities declared by this host.
    fn capabilities(&self) -> HostCapabilities;

    /// Explicit reply variants available for this specific hook call.
    fn reply_capabilities(&self, event: &HookEvent) -> ReplyCapabilities {
        ReplyCapabilities {
            context: self.can_reply(
                event,
                &Reply::Context {
                    text: String::new(),
                },
            ),
            deny: self.can_reply(
                event,
                &Reply::Deny {
                    reason: String::new(),
                },
            ),
            continue_turn: self.can_reply(
                event,
                &Reply::Continue {
                    reason: String::new(),
                },
            ),
        }
    }

    /// Can this particular hook call carry this reply? When it cannot, the
    /// core keeps the note in `inbox.notes` for a later moment.
    fn can_reply(&self, event: &HookEvent, reply: &Reply) -> bool {
        match reply {
            Reply::Nothing => true,
            Reply::Context { .. } => self.capabilities().can_context(&event.moment),
            Reply::Deny { .. } => event.moment == Moment::BeforeTool,
            Reply::Continue { .. } => {
                event.moment == Moment::TurnEnd
                    && event.turn_end.as_ref().is_some_and(|t| t.can_continue)
            }
        }
    }

    /// Cheap wake-address witness extracted from `event` without expensive I/O.
    fn wake_witness(&self, event: &HookEvent) -> WakeWitness {
        if event.subagent.is_some() || event.moment == Moment::SessionEnd {
            return WakeWitness::Keep;
        }
        match self.wake_address(event) {
            Some(address) if !address.is_empty() => WakeWitness::Address { address },
            _ => WakeWitness::Keep,
        }
    }

    /// Whether resolving `WakeWitness::Deferred` requires I/O outside the directory lock.
    fn needs_wake_resolve(&self, _event: &HookEvent, _prev: Option<&str>) -> bool {
        false
    }

    /// Convert a parsed native [`HookEvent`] into normalized [`HookInput`] with
    /// explicit capabilities and without leaking `raw` into the core.
    fn normalize(&self, event: &HookEvent) -> HookInput {
        let mut clean = event.without_raw();
        if clean.host.is_empty() {
            clean.host = self.name().to_string();
        }
        let foreground_hold = event.moment == Moment::BeforeTool
            && event
                .tool
                .as_ref()
                .is_some_and(|tool| self.needs_foreground_hold(tool));
        HookInput {
            version: CONTRACT_VERSION,
            event: clean,
            session_source: self.session_source(event),
            replies: self.reply_capabilities(event),
            before_model: self.capabilities().before_model,
            foreground_hold,
            wake_witness: self.wake_witness(event),
        }
    }

    /// The JSON to print for a non-empty reply this call can carry; `None`
    /// falls back to the host's empty/no-op rendering in [`Self::render_hook`].
    fn body(&self, event: &HookEvent, reply: &Reply) -> Option<Value>;

    /// Render any hook outcome — including quiet replies, unused hooks,
    /// short-circuited `BeforeTool`, and malformed-input no-ops (`event: None`).
    fn render_hook(&self, event: Option<&HookEvent>, _hook: Option<&str>, reply: &Reply) -> Output {
        let reply = normalize_reply(reply);
        if let Some(ev) = event
            && self.can_reply(ev, reply)
            && let Some(body) = self.body(ev, reply)
        {
            return Output::json(&body);
        }
        Output::quiet()
    }

    /// Convenience wrapper for rendering a parsed `event` and `reply`.
    fn render(&self, event: &HookEvent, reply: &Reply) -> Output {
        self.render_hook(Some(event), Some(&event.hook_name), reply)
    }

    /// Whether this host can start a new turn for an idle session from outside.
    fn can_wake(&self) -> bool {
        false
    }

    /// Whether `wake` itself makes sure the session is idle (or holds the notes
    /// until the running turn is over), so the core may wake after an unverified
    /// turn end. Hosts that would cut into a busy session say `false` and are
    /// woken only after a `TurnDisposition::Complete` turn end.
    fn wake_checks_idle(&self) -> bool {
        false
    }

    /// Where to reach this session later to wake it, read from the main
    /// agent's hook payload (a socket, a home directory, ...). The core keeps
    /// the latest one per directory and hands it back in `WakeCall::address`.
    /// Opaque to the core; `None` keeps what was recorded before.
    fn wake_address(&self, _event: &HookEvent) -> Option<String> {
        None
    }

    /// Update the stored `wake_to` address given the previous value (allows
    /// hosts like `agy` to merge/cache discovered port info without rescanning
    /// logs on hot tool hooks). Defaults to [`Self::wake_address`].
    fn wake_address_with_prev(&self, event: &HookEvent, _prev: Option<&str>) -> Option<String> {
        self.wake_address(event)
    }

    /// Start a new turn for an idle session from outside, handing `call.text`
    /// over as a user message.
    fn wake(&self, _call: &WakeCall) -> WakeOutcome {
        WakeOutcome::Failed("这个宿主不能从外面开一轮".into())
    }
}

/// Outcome of asking a host to wake an idle session from outside.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WakeOutcome {
    /// The host confirmed it accepted the wake message.
    Delivered,
    /// Definite failure before delivery or explicit refusal by the host: safe
    /// to keep the todos undelivered and retry later.
    Failed(String),
    /// The complete request was already written to a live local endpoint, then
    /// reading the reply timed out (`LOCAL_TCP_TIMEOUT`): the host may already
    /// be acting on it, so retries must not deliver the same todos twice.
    Uncertain(String),
    /// No proof of delivery. Retain for the next normal hook but do not
    /// issue another automatic wake for these same notes.
    Unconfirmed(String),
}

impl From<Result<(), String>> for WakeOutcome {
    fn from(res: Result<(), String>) -> Self {
        match res {
            Ok(()) => Self::Delivered,
            Err(why) => Self::Failed(why),
        }
    }
}

/// What a host gets when asked to wake an idle session (docs/plus/agent/wake.md).
#[derive(Debug, Clone, Copy)]
pub struct WakeCall<'a> {
    /// The main agent's session id, as the host's hooks reported it.
    pub session: &'a str,
    /// The working directory the session runs in.
    pub dir: &'a Path,
    /// The repository's aigit data directory (`.git/aigit`).
    pub data: &'a Path,
    /// The repository's wake token (`aigit agent wake-token`), if one exists.
    /// Hosts that need no token ignore it.
    pub token: Option<&'a str>,
    /// What `Host::wake_address` last returned for this session, if anything.
    pub address: Option<&'a str>,
    /// The words to hand over, the same text turn end would give.
    pub text: &'a str,
}

#[cfg(test)]
mod tests {
    use super::{TurnDisposition, TurnEnd, TurnOutcome};
    use serde_json::json;

    #[test]
    fn disposition_is_derived_from_orthogonal_outcome_and_background() {
        let cases = [
            (TurnOutcome::Normal, Some(false), TurnDisposition::Complete),
            (
                TurnOutcome::Normal,
                Some(true),
                TurnDisposition::WaitingBackground,
            ),
            (TurnOutcome::Normal, None, TurnDisposition::Unverified),
            (TurnOutcome::Failed, Some(false), TurnDisposition::Failed),
            (TurnOutcome::Failed, Some(true), TurnDisposition::Failed),
            (TurnOutcome::Failed, None, TurnDisposition::Failed),
            (
                TurnOutcome::Unknown,
                Some(false),
                TurnDisposition::Unverified,
            ),
            (
                TurnOutcome::Unknown,
                Some(true),
                TurnDisposition::WaitingBackground,
            ),
            (TurnOutcome::Unknown, None, TurnDisposition::Unverified),
        ];
        for (outcome, background, expected) in cases {
            let te = TurnEnd {
                outcome,
                background,
                can_continue: false,
                continued: false,
            };
            assert_eq!(te.disposition(), expected, "{outcome:?} / {background:?}");
            let encoded = serde_json::to_value(&te).unwrap();
            let decoded: TurnEnd = serde_json::from_value(encoded).unwrap();
            assert_eq!(decoded, te);
        }

        let minimal: TurnEnd = serde_json::from_value(json!({})).unwrap();
        assert_eq!(minimal.outcome, TurnOutcome::Unknown);
        assert_eq!(minimal.background, None);
        assert_eq!(minimal.disposition(), TurnDisposition::Unverified);
        assert!(!minimal.can_continue);
        assert!(!minimal.continued);
    }
}
