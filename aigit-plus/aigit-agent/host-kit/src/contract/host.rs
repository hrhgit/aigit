//! Native adapter trait and rendering output.

use super::event::{HookEvent, Moment, Tool};
use super::forward::{CONTRACT_VERSION, HookInput, Reply, ReplyCapabilities, ShellAction};
use super::wake::{SteerOutcome, WakeCall, WakeCapabilities, WakeOutcome, WakeWitness};
use serde_json::Value;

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
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize)]
pub struct ToolHoldSpec {
    /// Foreground shell / multi-file edit tool names held from `BeforeTool` to `AfterTool`.
    pub foreground_tools: &'static [&'static str],
    /// Exact tool names that declare background work at `BeforeTool`.
    pub background_tools: &'static [&'static str],
    /// Boolean `tool_input` / `args` keys that declare background work when `true`.
    pub background_bool_keys: &'static [&'static str],
    /// Tool names that overwrite whole files. They take no hold, and are parsed
    /// in full at `BeforeTool` so notes on the files about to be written get out.
    pub whole_file_write_tools: &'static [&'static str],
}

impl ToolHoldSpec {
    pub fn matches_tool_name(&self, name: &str) -> bool {
        self.foreground_tools.contains(&name)
            || self.background_tools.contains(&name)
            || self.whole_file_write_tools.contains(&name)
    }

    fn needs_foreground_hold(&self, name: &str) -> bool {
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

/// One host's adapter.
pub trait Host {
    /// Host id used for repository registration.
    fn name(&self) -> &'static str;

    /// Environment variables in which this host tells the commands it runs
    /// their session ID, most authoritative first. They are also cleared when
    /// another host is started from inside this one.
    fn session_env(&self) -> &'static [&'static str] {
        &[]
    }

    /// Identify this invocation without loading history.
    fn current_session(&self) -> Option<String> {
        self.session_env()
            .iter()
            .filter_map(|name| std::env::var(name).ok())
            .find(|id| !id.trim().is_empty())
    }

    /// Whether this invocation is known to originate from this host even
    /// without a session ID. A directory or saved session alone is no proof.
    fn in_agent(&self) -> bool {
        false
    }

    /// Read persisted session metadata without starting a model or returning
    /// transcript contents.
    fn sessions(&self) -> Result<Value, String> {
        Err(format!("{} 不支持读取会话历史", self.name()))
    }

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

    /// Payload keys whose values are file paths. Declaring them lets the
    /// Windows build hand events from a WSL share to the program registered
    /// inside the distribution.
    fn wsl_path_fields(&self) -> &'static [&'static str] {
        &[]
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

    /// Whether this host's own records tell when a tool call ended, for calls
    /// whose end it may never report with a hook.
    fn can_tell_ended_tools(&self) -> bool {
        false
    }

    /// Which of the calls `ids` have ended according to the host's structured
    /// records. None of them started before `since` (Unix seconds). A call
    /// without a record of its end is left out.
    fn ended_tools(&self, _event: &HookEvent, _ids: &[String], _since: u64) -> Vec<String> {
        Vec::new()
    }

    /// Explicit normalized session start source extracted from native payload.
    fn session_source(&self, event: &HookEvent) -> Option<String> {
        event.session_source().map(str::to_string)
    }

    /// Owning session when the native event uses a child's own conversation ID.
    /// The child's ID remains in `subagent.id` for holds, notes and handoffs.
    fn root_session(&self, _event: &HookEvent) -> Option<String> {
        None
    }

    /// Single-source `BeforeTool` hold table used by both the stdin fast-path
    /// scanner and `needs_foreground_hold`.
    fn before_tool_spec(&self) -> ToolHoldSpec {
        ToolHoldSpec::default()
    }

    /// Add native package fields to the serialized hold table and return the
    /// corresponding text section for `hosts --emit-matchers`.
    fn render_matchers(&self, _matchers: &mut Value) -> String {
        String::new()
    }

    /// Whether a foreground `BeforeTool` call should acquire a short-lived
    /// kernel `aigit hold` until `AfterTool` (shell commands and multi-file
    /// edits whose execution would be disrupted by a background catch-up merge).
    fn needs_foreground_hold(&self, tool: &Tool) -> bool {
        self.before_tool_spec().needs_foreground_hold(&tool.name)
    }

    fn background_cwd_unknown(&self, _event: &HookEvent) -> bool {
        false
    }

    fn command_origin(&self, _event: &HookEvent) -> Option<std::path::PathBuf> {
        None
    }

    /// Lifecycle and per-moment reply capabilities declared by this host.
    fn capabilities(&self) -> HostCapabilities;

    /// Exact POSIX command in the hook directory, never a reconstructed argv.
    fn shell_input<'a>(&self, _event: &'a HookEvent) -> Option<(ShellAction, &'a str)> {
        None
    }

    fn shell_action(&self, event: &HookEvent) -> Option<ShellAction> {
        if event.moment != Moment::BeforeTool {
            return None;
        }
        self.shell_input(event).map(|(action, _)| action)
    }

    /// Explicit reply variants available for this specific hook call.
    fn reply_capabilities(&self, event: &HookEvent) -> ReplyCapabilities {
        ReplyCapabilities {
            shell: self.shell_action(event),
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
            Reply::Rewrite { .. } => self.shell_action(event) == Some(ShellAction::Rewrite),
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

    /// Complete compiler output when available. It stays inside the adapter.
    fn compiler_output<'a>(&self, _event: &'a HookEvent) -> Option<&'a str> {
        None
    }

    /// Convert a parsed native [`HookEvent`] into normalized [`HookInput`] with
    /// explicit capabilities and without leaking `raw` into the core.
    fn normalize(&self, event: &HookEvent) -> HookInput {
        let mut clean = event.without_raw();
        if let Some(tool) = &mut clean.tool
            && let Some((_, source)) = self.shell_input(event)
        {
            // Both the retry and its result need the same literal arguments,
            // including an escaped trailing space.
            tool.command = Some(source.to_owned());
        }
        if event.subagent.is_some()
            && let Some(root) = self.root_session(event)
        {
            clean.session = Some(root);
        }
        if clean.host.is_empty() {
            clean.host = self.name().to_string();
        }
        let foreground_hold = event.moment == Moment::BeforeTool
            && event
                .tool
                .as_ref()
                .is_some_and(|tool| self.needs_foreground_hold(tool));
        let compiler = event
            .tool
            .as_ref()
            .filter(|t| t.ok == Some(false) && t.command.is_some())
            .and_then(|_| self.compiler_output(event))
            .map(|text| aigit_diagnostics_kit::cargo_output(text.as_bytes()))
            .unwrap_or_default();
        HookInput {
            version: CONTRACT_VERSION,
            diagnostics: compiler.diagnostics.unwrap_or_default(),
            failed_cargo_packages: compiler.failed_packages,
            event: clean,
            session_source: self.session_source(event),
            replies: self.reply_capabilities(event),
            before_model: self.capabilities().before_model,
            foreground_hold,
            background_cwd_unknown: self.background_cwd_unknown(event),
            command_origin: self.command_origin(event),
            wake_witness: self.wake_witness(event),
        }
    }

    /// The JSON to print for a non-empty reply this call can carry; `None`
    /// falls back to the host's empty/no-op rendering in [`Self::render_hook`].
    fn body(&self, event: &HookEvent, reply: &Reply) -> Option<Value>;

    /// A host-specific no-op may have a nonempty body. It never acknowledges notes.
    fn noop(&self, _event: Option<&HookEvent>, _hook: Option<&str>) -> Output {
        Output::quiet()
    }

    fn reply_body(&self, event: &HookEvent, reply: &Reply) -> Option<Value> {
        let reply = reply.non_empty();
        if matches!(reply, Reply::Nothing) || !self.can_reply(event, reply) {
            return None;
        }
        self.body(event, reply)
    }

    /// Only a rendered reply carries a receipt. Some hosts also require
    /// nonempty JSON to say nothing, for example to let a tool proceed.
    fn render_for_delivery(&self, event: &HookEvent, reply: &Reply) -> (Output, bool) {
        match self.reply_body(event, reply) {
            Some(body) => (Output::json(&body), true),
            None => (self.noop(Some(event), Some(&event.hook_name)), false),
        }
    }

    fn render_hook(&self, event: Option<&HookEvent>, hook: Option<&str>, reply: &Reply) -> Output {
        match event {
            Some(event) => self.render_for_delivery(event, reply).0,
            None => self.noop(None, hook),
        }
    }

    /// Convenience wrapper for rendering a parsed `event` and `reply`.
    fn render(&self, event: &HookEvent, reply: &Reply) -> Output {
        self.render_hook(Some(event), Some(&event.hook_name), reply)
    }

    /// Whether this host can start a new turn for an idle session from outside.
    fn can_wake(&self) -> bool {
        false
    }

    /// Queue a direct message to a saved session, including while a turn is busy.
    /// Hosts that implement this advertise session_queue in their sessions reply.
    fn queue(&self, _call: &WakeCall) -> WakeOutcome {
        WakeOutcome::Failed("这个宿主不支持向已有会话排入消息".into())
    }

    fn can_steer(&self) -> bool {
        false
    }

    /// Resolve the active turn, check the optional caller expectation, and
    /// confirm it stopped before starting a new turn in the same session.
    fn steer(&self, _call: &WakeCall, _expected_turn: Option<&str>) -> SteerOutcome {
        SteerOutcome::failed("steer_unsupported", "这个宿主不支持向当前回合插话")
    }

    /// Whether this adapter can prepare native commands for opening sessions.
    fn can_launch(&self) -> bool {
        false
    }

    /// Whether `launch` honours `LaunchRequest::unattended`.
    fn can_launch_unattended(&self) -> bool {
        false
    }

    /// Whether unattended launches can explicitly select a speed.
    fn can_select_launch_speed(&self) -> bool {
        false
    }

    /// Plan a new session or a resume without starting the host process.
    fn launch(
        &self,
        _request: &crate::launch::LaunchRequest,
    ) -> Result<crate::launch::LaunchPlan, crate::launch::LaunchError> {
        Err(crate::launch::LaunchError::new(
            "launch_unsupported",
            "这个宿主不支持从 aigit 启动会话",
        ))
    }

    /// Whether `models` can answer.
    fn can_list_models(&self) -> bool {
        false
    }

    /// The models and efforts `launch` accepts, without starting a session.
    fn models(&self) -> Result<crate::models::ModelList, crate::launch::LaunchError> {
        Err(crate::launch::LaunchError::new(
            "models_unsupported",
            "这个宿主不能列出模型",
        ))
    }

    fn can_quota(&self) -> bool {
        false
    }

    /// Query the selected model, or the default for the working directory.
    fn quota(
        &self,
        _model: Option<&str>,
    ) -> Result<crate::quota::Quota, crate::launch::LaunchError> {
        Err(crate::launch::LaunchError::new(
            "quota_unsupported",
            "这个宿主不支持查询额度",
        ))
    }

    fn can_stop_reason(&self) -> bool {
        false
    }

    /// Only report structured evidence for the requested turn's final outcome.
    fn stop_reason(
        &self,
        _session: &str,
        _selector: &crate::quota::TurnSelector,
    ) -> Result<crate::quota::TurnStop, crate::launch::LaunchError> {
        Err(crate::launch::LaunchError::new(
            "stop_reason_unsupported",
            "这个宿主不支持查询停止原因",
        ))
    }

    /// Whether `recent` can answer.
    fn can_read_recent(&self) -> bool {
        self.recent_logs().is_some()
    }

    /// File-backed sessions can compare log revisions before parsing the contents.
    fn recent_logs(&self) -> Option<crate::recent::LogLookup> {
        None
    }

    /// The last things said and done in a saved session, oldest first.
    fn recent(
        &self,
        session: &str,
        last: usize,
    ) -> Result<Vec<crate::recent::Said>, crate::launch::LaunchError> {
        let Some(mut lookup) = self.recent_logs() else {
            return Err(crate::launch::LaunchError::new(
                "recent_unsupported",
                "这个宿主不能读会话记录",
            ));
        };
        let log = lookup(session)?;
        let file = std::fs::File::open(log.path).map_err(crate::recent::unreadable)?;
        (log.read)(file, last).map_err(crate::recent::unreadable)
    }

    /// Find a literal marker in delivered input. A reader that cannot account
    /// for every delivery path may confirm a hit and must leave a miss unknown.
    fn recent_marker(
        &self,
        _session: &str,
        _marker: &str,
        _window: Option<crate::recent::MarkerWindow>,
    ) -> Result<crate::recent::MarkerMatch, crate::launch::LaunchError> {
        Ok(crate::recent::MarkerMatch::Unknown)
    }

    /// Whether `wake` itself makes sure the session is idle (or holds the notes
    /// until the running turn is over), so the core may wake after an unverified
    /// turn end. Hosts that would cut into a busy session say `false` and are
    /// woken only after a `TurnDisposition::Complete` turn end.
    fn wake_checks_idle(&self) -> bool {
        false
    }

    fn wake_capabilities(&self) -> WakeCapabilities {
        WakeCapabilities {
            can_wake: self.can_wake(),
            checks_idle: self.wake_checks_idle(),
        }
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
