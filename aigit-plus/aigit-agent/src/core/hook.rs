//! What the core does at each moment a host calls.

use super::alarms;
use super::config::Config;
use super::deliver::{self, refresh};
use super::hold;
use super::hook_after::after_tool;
use super::hook_before::{before_tool, visitor_after_tool};
use super::looklog;
use super::note::{CORE, agent_of};
use super::outcome;
use super::place::Place;
use super::premise::Wait;
use super::receipt::Ticket;
use super::record;
use super::run::now;
use super::snapshot::Snapshot;
use super::state::{self, DirState, IdleState, Locked};
use super::texts;
use super::turn;
use super::where_dir::{self, Target};
use crate::contract::{
    HookEvent, HookInput, HookResolvers, Host, HostHookResolvers, Lineage, Moment, Reply,
    ReplyCapabilities, WakeWitness,
};
use aigit_plugin_kit::center::Client;
use std::path::Path;

pub use super::hook_land::{land_now, may_land};

/// One hook call in one workdir.
pub struct Call<'a> {
    pub event: &'a HookEvent,
    pub replies: ReplyCapabilities,
    /// Set when an external adapter confirms the write (`receipt.rs`).
    pub ticket: Option<&'a Ticket>,
    pub before_model: bool,
    pub place: Place,
    pub aigit: Client,
}

/// Backward-compatible wrapper normalizing a native [`Host`] + [`HookEvent`]
/// into [`decide_input`].
pub fn decide(host: &dyn Host, event: &HookEvent) -> Reply {
    let input = host.normalize(event);
    let resolvers = HostHookResolvers::new(host, event);
    decide_input(&input, &resolvers)
}

/// Core decision entry point taking normalized facts, per-call capabilities,
/// and optional lazy resolvers without depending on native [`Host`].
pub fn decide_input(input: &HookInput, resolvers: &dyn HookResolvers) -> Reply {
    decide_with(input, resolvers, None).unwrap_or_else(|e| {
        eprintln!("aigit-agent: {e}");
        Reply::Nothing
    })
}

/// [`decide_input`], with the notes of the reply held for `ticket` when given.
pub(super) fn decide_with(
    input: &HookInput,
    resolvers: &dyn HookResolvers,
    ticket: Option<&Ticket>,
) -> Result<Reply, String> {
    let event = &input.event;
    if event.moment == Moment::BeforeTool {
        return match event.tool.as_ref() {
            Some(tool) => before_tool(input, resolvers, tool),
            None => Ok(Reply::Nothing),
        };
    }
    let cwd = event.cwd.clone().or_else(|| std::env::current_dir().ok());
    let Some(resolved) = where_dir::resolve(event, cwd) else {
        return Ok(Reply::Nothing);
    };
    let (place, visitor) = match resolved.target {
        Target::Local(place) => (place, false),
        Target::Visitor(place) => (place, true),
        Target::OutsideMainWrite => {
            let agent = agent_of(event);
            return Ok(deliver::deliver_notes(
                input.replies,
                Reply::Nothing,
                None,
                &agent,
                &resolved.main_warnings,
            ));
        }
    };
    let mut call = Call {
        event,
        replies: input.replies,
        ticket,
        before_model: input.before_model,
        aigit: Client::new(&place.root),
        place,
    };
    if let Some(ticket) = ticket {
        ticket.bind(&call.place);
    }
    let dir = call.place.root.to_string_lossy().into_owned();
    if event.moment == Moment::SessionStart {
        let cur_key = state::key(&dir);
        let _ = state::prune_missing(&call.place.data(), Some(&cur_key));
    }
    // Use `lock_light` by default and lazily load `<key>.seen.json` only on
    // paths that read or write `seen`/`writers`.
    let mut locked = state::lock_light(&call.place.data(), &dir)?;
    let at = now();
    if visitor {
        return Ok(decide_visitor(
            &mut call,
            locked,
            at,
            resolved.cwd_place.as_ref(),
            &resolved.main_warnings,
        ));
    }
    hold::expire_stale(&mut locked.state, at);
    if is_late_after_end(&locked.state, event) {
        handle_late_after_end(&mut locked, &call.place, event, at);
        return Ok(Reply::Nothing);
    }
    let Some(locked) = seen(locked, &call.place, input, resolvers, at, false)? else {
        return Ok(Reply::Nothing);
    };
    let session_id = locked
        .state
        .session
        .id
        .as_deref()
        .or(event.session.as_deref());
    call.aigit.set_agent(agent_env(event, session_id));
    Ok(dispatch_moment(&call, locked, at, &resolved.main_warnings))
}

fn decide_visitor(
    call: &mut Call,
    mut locked: Locked,
    at: u64,
    cwd_place: Option<&Place>,
    main_warnings: &[String],
) -> Reply {
    if let Err(e) = locked.ensure_seen_loaded() {
        eprintln!("aigit-agent: {e}");
        return Reply::Nothing;
    }
    call.aigit
        .set_agent(agent_env(call.event, call.event.session.as_deref()));
    let reply = visitor_after_tool(call, &mut locked.state, at);
    if let Err(e) = locked.save(false) {
        eprintln!("aigit-agent: {e}");
    }
    drop(locked);
    let agent = agent_of(call.event);
    deliver::deliver_notes(call.replies, reply, cwd_place, &agent, main_warnings)
}

fn dispatch_moment(call: &Call, mut locked: Locked, at: u64, main_warnings: &[String]) -> Reply {
    let reply = match &call.event.moment {
        Moment::SessionStart => {
            if let Err(e) = locked.ensure_seen_loaded() {
                eprintln!("aigit-agent: {e}");
                return Reply::Nothing;
            }
            session_start(call, &mut locked.state)
        }
        Moment::SessionEnd | Moment::BeforeTool => Reply::Nothing,
        Moment::TurnStart | Moment::BeforeModel => match due(call, &mut locked, at) {
            Ok(reply) => reply,
            Err(e) => {
                eprintln!("aigit-agent: {e}");
                return Reply::Nothing;
            }
        },
        Moment::AfterTool => match after_tool(call, &mut locked, at, main_warnings) {
            Ok(reply) => reply,
            Err(e) => {
                eprintln!("aigit-agent: {e}");
                return Reply::Nothing;
            }
        },
        Moment::TaskUpdate { task_id, state } => {
            let agent = agent_of(call.event);
            let held_before = hold::has_open_task(&locked.state, at);
            hold::on_task_update(
                &mut locked.state,
                &call.place,
                &agent,
                task_id.as_deref(),
                *state,
                at,
            );
            let freed = held_before && !hold::has_open_task(&locked.state, at);
            if freed
                && (locked.state.landing.checked_version.is_some()
                    || locked.state.landing.pending.is_some())
            {
                if let Err(e) = locked.ensure_seen_loaded() {
                    eprintln!("aigit-agent: {e}");
                    return Reply::Nothing;
                }
                let actor = locked.state.actor_role(call.event, at);
                super::hook_land::maybe_land_checked_on_task_update(call, &mut locked, &actor);
            }
            record_agent_head(&mut locked.state, &agent, call.place.head_fast().as_deref());
            Reply::Nothing
        }
        Moment::TurnEnd => return turn::turn_end(call, locked, at),
    };
    if let Err(e) = locked.save(false) {
        eprintln!("aigit-agent: {e}");
    }
    reply
}

/// Whether `event` is a late arrival for an already-ended session. Handled once
/// at hook entry (`decide` and `before_tool_hold`): releases only this actor's
/// holds without landing, resurrecting `session.ended`, or mutating other state.
pub(super) fn is_late_after_end(state: &DirState, event: &HookEvent) -> bool {
    if state.session.ended.is_none()
        || state
            .session
            .host
            .as_ref()
            .is_some_and(|h| h != &event.host)
    {
        return false;
    }
    if event.subagent.is_some() {
        return state.session.id.is_some();
    }
    let same_session = event.session.is_none() || event.session == state.session.id;
    same_session
        && matches!(
            event.moment,
            Moment::BeforeTool
                | Moment::BeforeModel
                | Moment::AfterTool
                | Moment::TaskUpdate { .. }
                | Moment::TurnEnd
        )
}

/// Unified late-after-end handler: release only this actor's holds and persist.
pub(super) fn handle_late_after_end(
    locked: &mut Locked,
    place: &Place,
    event: &HookEvent,
    at: u64,
) {
    let agent = agent_of(event);
    hold::drain_agent_all(&mut locked.state, place, &agent, at);
    if let Err(e) = locked.save(false) {
        eprintln!("aigit-agent: {e}");
    }
}

/// Record the HEAD observed by `agent` at an admitted hook (read directly from
/// `.git` with zero subprocesses when `head` comes from `Place::head_fast`).
pub(super) fn record_agent_head(state: &mut DirState, agent: &str, head: Option<&str>) {
    let Some(h) = head.filter(|s| !s.is_empty()) else {
        return;
    };
    state
        .session
        .agent_heads
        .insert(agent.to_string(), h.to_string());
}

/// Value for `AIGIT_AGENT` (`<host>/<session>`) when recording versions.
fn agent_env(event: &HookEvent, session: Option<&str>) -> Option<String> {
    let vendor = event.host.as_str();
    let plain = vendor.starts_with(|c: char| c.is_ascii_alphanumeric())
        && vendor
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'));
    if !plain {
        return None;
    }
    let session = session?.trim();
    if session.is_empty() || session.contains(['\n', '\r', '\0']) {
        return None;
    }
    Some(format!("{vendor}/{session}"))
}

struct SessionGuard {
    id: Option<String>,
    session_gen: u64,
    ended: Option<u64>,
}

impl SessionGuard {
    fn capture(state: &DirState) -> Self {
        Self {
            id: state.session.id.clone(),
            session_gen: state.session.session_gen,
            ended: state.session.ended,
        }
    }

    fn matches(&self, state: &DirState) -> bool {
        state.session.session_gen == self.session_gen
            && state.session.ended == self.ended
            && (self.id.is_none() || state.session.id == self.id)
    }
}

enum LineageLookup {
    NotRun,
    Resolved(Option<Lineage>),
}

fn relock(data: &Path, dir: &str, load_seen: bool) -> Result<Locked, String> {
    if load_seen {
        state::lock(data, dir)
    } else {
        state::lock_light(data, dir)
    }
}

fn needs_deferred_lineage(state: &DirState, event: &HookEvent) -> bool {
    let Some(sub) = &event.subagent else {
        return false;
    };
    let id = agent_of(event);
    sub.id.is_some()
        && sub.parent.is_none()
        && !sub.parent_is_root
        && !state.session.agents.contains_key(&id)
}

/// Resolve missing subagent lineage outside the directory lock, verifying
/// session identity and generation before resuming.
fn resolve_deferred_lineage(
    locked: Locked,
    place: &Place,
    event: &HookEvent,
    resolvers: &dyn HookResolvers,
    at: u64,
    keep_seen_loaded: bool,
) -> Result<Option<(Locked, LineageLookup)>, String> {
    if !needs_deferred_lineage(&locked.state, event) || !resolvers.can_resolve_lineage() {
        return Ok(Some((locked, LineageLookup::NotRun)));
    }
    let snap = SessionGuard::capture(&locked.state);
    let dir = locked.state.dir.clone();
    drop(locked);
    let lineage = resolvers.resolve_lineage();
    let mut locked = relock(&place.data(), &dir, keep_seen_loaded)?;
    hold::expire_stale(&mut locked.state, at);
    if is_late_after_end(&locked.state, event) {
        handle_late_after_end(&mut locked, place, event, at);
        return Ok(None);
    }
    if !snap.matches(&locked.state) {
        return Ok(None);
    }
    Ok(Some((locked, LineageLookup::Resolved(lineage))))
}

fn register_subagent(state: &mut DirState, event: &HookEvent, lookup: LineageLookup, at: u64) {
    let Some(sub) = &event.subagent else {
        return;
    };
    let id = agent_of(event);
    let (parent, is_root, unknown) = if sub.parent_is_root {
        (None, true, false)
    } else if sub.parent.is_some() {
        (sub.parent.clone(), false, false)
    } else {
        match lookup {
            LineageLookup::Resolved(Some(l)) => (l.parent, l.parent_is_root, false),
            LineageLookup::Resolved(None) => (None, false, true),
            LineageLookup::NotRun if !state.session.agents.contains_key(&id) => (None, false, true),
            LineageLookup::NotRun => (None, false, false),
        }
    };
    state.register_agent(&id, parent.as_deref(), is_root, unknown, at);
}

fn handle_session_end(state: &mut DirState, place: &Place, event: &HookEvent, at: u64) {
    if event.session.is_none() || event.session == state.session.id {
        hold::drain_all(state, place, at);
        // Close the session BEFORE settling so any revert discovered at
        // `SessionEnd` is recorded as a post-session informational note
        // (`todo = false`) instead of a blocking todo (X35).
        state.close_session();
        state.landing.reset_session();
        let client = Client::new(&place.root);
        match client.status() {
            Ok(raw) => {
                let snap = Snapshot::from(&raw);
                outcome::settle(
                    state,
                    place,
                    &snap.landing_view(),
                    outcome::SettleAt::MidTurn,
                );
            }
            Err(error) => {
                eprintln!("aigit-agent: 会话结束时读取撤回记录失败：{}", error.message)
            }
        }
    }
}

fn sync_session_id(
    locked: &mut Locked,
    place: &Place,
    event: &HookEvent,
    at: u64,
    changed: bool,
) -> Result<(), String> {
    let Some(new_id) = &event.session else {
        return Ok(());
    };
    if !changed && locked.state.session.id.as_deref() == Some(new_id.as_str()) {
        return Ok(());
    }
    // A mid-session main-agent hook arriving before any `SessionStart` (e.g.
    // a shared-dir subagent hook arrived first) attaches `session.id` without
    // ending live subagents; an explicit `SessionStart`, post-`SessionEnd`
    // restart, or genuine session change runs full `switch_session` (S-19).
    let is_attach = !changed
        && locked.state.session.id.is_none()
        && locked.state.session.ended.is_none()
        && event.moment != Moment::SessionStart;
    if is_attach {
        locked.ensure_seen_loaded()?;
        let old_tag = locked.state.session.looklog_tag();
        looklog::retag(
            &place.data(),
            &mut locked.state,
            old_tag.as_deref(),
            Some(new_id),
        )?;
        locked.state.session.id = Some(new_id.clone());
        locked.state.session.look_agent = None;
        if !locked.state.session.seen.is_empty() || !locked.state.session.writers.is_empty() {
            locked.state.session.seen_dirty = true;
        }
    } else {
        hold::drain_all(&mut locked.state, place, at);
        locked.state.switch_session(new_id.clone());
    }
    Ok(())
}

fn apply_wake_witness(
    mut locked: Locked,
    place: &Place,
    input: &HookInput,
    resolvers: &dyn HookResolvers,
    at: u64,
    keep_seen_loaded: bool,
) -> Result<Option<Locked>, String> {
    match &input.wake_witness {
        WakeWitness::Keep => Ok(Some(locked)),
        WakeWitness::Address { address } => {
            if !address.is_empty() {
                locked.state.session.wake_to = Some(address.clone());
            }
            Ok(Some(locked))
        }
        WakeWitness::Deferred { .. } => {
            let prev = locked.state.session.wake_to.clone();
            if !resolvers.needs_wake_resolve(prev.as_deref()) {
                if let Some(to) = resolvers.resolve_wake_address(prev.as_deref()) {
                    locked.state.session.wake_to = Some(to);
                }
                return Ok(Some(locked));
            }
            let snap = SessionGuard::capture(&locked.state);
            let dir = locked.state.dir.clone();
            locked.save(false)?;
            drop(locked);
            let resolved = resolvers.resolve_wake_address(prev.as_deref());
            locked = relock(&place.data(), &dir, keep_seen_loaded)?;
            hold::expire_stale(&mut locked.state, at);
            if is_late_after_end(&locked.state, &input.event) {
                handle_late_after_end(&mut locked, place, &input.event, at);
                return Ok(None);
            }
            if !snap.matches(&locked.state) {
                return Ok(None);
            }
            if let Some(to) = resolved
                && locked.state.session.wake_to == prev
            {
                locked.state.session.wake_to = Some(to);
            }
            Ok(Some(locked))
        }
    }
}

/// Note which session works here, whether it has ended, and who is above a
/// subagent. Late events after `SessionEnd` have already been intercepted by
/// [`is_late_after_end`] before reaching here. Returns `Ok(None)` if the
/// session ended or switched while an out-of-lock lookup ran.
pub(super) fn seen(
    locked: Locked,
    place: &Place,
    input: &HookInput,
    resolvers: &dyn HookResolvers,
    at: u64,
    keep_seen_loaded: bool,
) -> Result<Option<Locked>, String> {
    let event = &input.event;
    let session = &locked.state.session;
    let binding = resolvers.binding();
    // Session ids are local to a host. A delayed tool, child or end from a
    // different host cannot replace the active owner or its wake address.
    let different = session.host.as_ref().is_some_and(|host| {
        host != &event.host
            || session.binding.as_ref().map(|b| (&b.program, b.stamp))
                != binding.map(|b| (&b.program, b.stamp))
    });
    // Existing native callers can report the same session through different
    // tool shims. A new SessionStart, or either side being an independently
    // installed program, establishes a distinct session boundary.
    let changed = different
        && (event.moment == Moment::SessionStart || binding.is_some() || session.binding.is_some());
    if event.moment == Moment::SessionEnd
        && (different || (event.session.is_some() && event.session != session.id))
    {
        return Ok(None);
    }
    if binding.is_some()
        && event.moment != Moment::SessionStart
        && session.id.is_some()
        && session.id != event.session
    {
        return Err("宿主会话号已变化，请从当前会话发出 session_start".into());
    }
    if changed
        && (event.subagent.is_some()
            || event.session.is_none()
            || (session.ended.is_none() && event.moment != Moment::SessionStart))
    {
        return Err("该目录已有其他宿主或版本的会话，请由当前宿主重新发出 session_start".into());
    }
    let Some((mut locked, lineage)) =
        resolve_deferred_lineage(locked, place, event, resolvers, at, keep_seen_loaded)?
    else {
        return Ok(None);
    };
    let state = &mut locked.state;
    state.session.hook_seq = state.session.hook_seq.saturating_add(1);
    state.session.last_hook = at;
    state.session.idle = IdleState::Busy;
    state.withdraw(CORE, alarms::WAKE_FAILED);
    register_subagent(state, event, lineage, at);
    if event.subagent.is_some() {
        // Multi-turn standalone worktree subagent resuming after an earlier exit:
        // reopen `session.ended` only when no main session owns this directory.
        // If a different standalone subagent takes over an ended directory,
        // reset the read log so the prior subagent's reads do not carry over.
        if state.session.id.is_none() && !event.is_subagent_end() {
            let id = agent_of(event);
            if state.session.ended.is_some()
                && !id.is_empty()
                && state.session.look_agent.as_deref() != Some(id.as_str())
            {
                state.session.look_agent = Some(id);
                state.session.look_log = 0;
                state.session.looklog_reset = true;
            }
            state.session.ended = None;
        }
        return Ok(Some(locked));
    }
    if event.moment == Moment::SessionEnd {
        handle_session_end(state, place, event, at);
        return Ok(Some(locked));
    }
    sync_session_id(&mut locked, place, event, at, changed)?;
    // Persist selection together with the hook. Session switches clear any
    // old endpoint before the new host contributes its own witness.
    if different {
        locked.state.session.wake_to = None;
    }
    locked.state.session.host = Some(event.host.clone());
    locked.state.session.binding = binding.cloned();
    locked.state.session.ended = None;
    apply_wake_witness(locked, place, input, resolvers, at, keep_seen_loaded)
}

/// How the directory is now, and what is to be said caught up.
/// This is also the HEAD and version the next step is compared with.
pub fn snapshot_now(call: &Call, state: &mut DirState) -> Option<Snapshot> {
    snapshot_now_at(&call.place, &call.aigit, state)
}

pub(super) fn snapshot_now_at(
    place: &Place,
    aigit: &Client,
    state: &mut DirState,
) -> Option<Snapshot> {
    let snap = Snapshot::from(&aigit.status().ok()?);
    refresh(state, place, aigit, &snap);
    record::observe(state, &snap, snap.head.clone());
    Some(snap)
}

/// Deliver notices due at the next opening together with the session reminder.
fn session_start(call: &Call, state: &mut DirState) -> Reply {
    let agent = agent_of(call.event);
    if call.event.subagent.is_some() {
        record_agent_head(state, &agent, call.place.head_fast().as_deref());
        return Reply::Nothing;
    }
    if snapshot_now(call, state).is_some() {
        let h = state.repo.head.clone();
        record_agent_head(state, &agent, h.as_deref());
    } else {
        record_agent_head(state, &agent, call.place.head_fast().as_deref());
    }
    state.session.last_files.clear();
    let session = call.event.session.clone().unwrap_or_default();
    if state.session.reminded.as_deref() == Some(session.as_str()) {
        return deliver::say(state, call.carry(), call.event, &agent, &[], || {
            Config::load_for(&call.place).wait
        });
    }
    let mut reply = Reply::Context {
        text: texts::SESSION_START.into(),
    };
    if !call.replies.allows(&reply) {
        return Reply::Nothing;
    }
    if let Reply::Context { text } =
        deliver::say(state, call.carry(), call.event, &agent, &[], || {
            Config::load_for(&call.place).wait
        })
    {
        reply = Reply::Context {
            text: format!("{}\n{text}", texts::SESSION_START),
        };
    }
    state.session.reminded = Some(session);
    reply
}

/// Start of a turn, or before a model call: promote/drain holds per host policy,
/// record current HEAD directly from `.git` (so external commits between turns
/// are never misattributed as agent commits), and deliver due notes without
/// reading `.seen.json` on ordinary `BeforeModel` calls.
fn due(call: &Call, locked: &mut Locked, at: u64) -> Result<Reply, String> {
    let agent = agent_of(call.event);
    if call.event.moment == Moment::TurnStart {
        hold::on_turn_start(&mut locked.state, &call.place, &agent, at);
    } else {
        hold::on_before_model(&mut locked.state, &call.place, &agent, at);
    }
    locked
        .state
        .landing
        .bump_step(&agent, call.event.moment == Moment::BeforeModel);
    if call.event.moment == Moment::TurnStart
        || (call.event.moment == Moment::BeforeModel && has_due_landing_failure(&locked.state))
    {
        locked.ensure_seen_loaded()?;
        snapshot_now(call, &mut locked.state);
        let h = locked
            .state
            .repo
            .head
            .clone()
            .or_else(|| call.place.head_fast());
        record_agent_head(&mut locked.state, &agent, h.as_deref());
    } else {
        let h = call.place.head_fast();
        if let Some(h) = h.as_deref() {
            locked.state.repo.head = Some(h.to_string());
            record_agent_head(&mut locked.state, &agent, Some(h));
        }
    }
    Ok(deliver::say(
        &mut locked.state,
        call.carry(),
        call.event,
        &agent,
        &[],
        || Config::load_for(&call.place).wait,
    ))
}

pub(super) fn has_due_landing_failure(state: &DirState) -> bool {
    state.inbox.notes.iter().any(|w| {
        (!w.finished() && w.due_next_turn) || (w.from == CORE && w.todo && !w.due.is_empty())
    })
}

/// How long notes wait for their teller (`aigit-agent.confirmWait`,
/// `aigit-agent.checkWait`). The configuration is read only when some note
/// not delivered yet may wait (see `premise.rs`): most calls have none.
pub fn confirm_wait(call: &Call, state: &DirState) -> Wait {
    if state.inbox.notes.iter().any(|w| state.awaits(w)) {
        Config::load_for(&call.place).wait
    } else {
        Wait::default()
    }
}
