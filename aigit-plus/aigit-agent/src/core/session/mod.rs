//! Session lifecycle, stale/late-event filtering, host & binding ownership,
//! and subagent identity registration. Out-of-lock deferred resolution lives
//! in [`deferred`].

mod deferred;
mod roster;

pub(super) use self::deferred::settle_ended_tools;
use self::deferred::{LineageLookup, apply_wake_witness, resolve_deferred_lineage};
use super::alarms;
use super::config::Config;
use super::delivery;
use super::delivery::note::{CORE, agent_of, recipient_of};
use super::hold;
use super::hook::{Call, record_agent_head, snapshot_now};
use super::landing;
use super::looklog;
use super::place::Place;
use super::snapshot::Snapshot;
use super::state::{self, DirState, IdleState, Locked, Session};
use super::texts;
use crate::contract::{HookEvent, HookInput, HookResolvers, HostBinding, Moment, Reply};
use aigit_plugin_kit::center::Client;

type BindingKey = u32;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Ownership {
    different_host: bool,
    changed_boundary: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PreCheck {
    Admit(Ownership),
    Ignore,
}

/// Remove state files for deleted workdirs on `SessionStart` without touching
/// the current directory's files.
pub(super) fn prune_stale_dirs(place: &Place, dir: &str) {
    let cur_key = state::key(dir);
    let _ = state::prune_missing(&place.data(), Some(&cur_key));
}

/// Value for `AIGIT_AGENT` (`<host>/<session>`) when recording versions.
pub(super) fn agent_env(event: &HookEvent, session: Option<&str>) -> Option<String> {
    aigit_plugin_kit::aigit::identity::host_agent(&event.host, session?)
}

/// Resolve `AIGIT_AGENT` for an admitted local hook using the owning session id
/// when present, falling back to `event.session`.
pub(super) fn agent_env_for(state: &DirState, event: &HookEvent) -> Option<String> {
    let session_id = state.session.id.as_deref().or(event.session.as_deref());
    agent_env(event, session_id)
}

/// Whether `event` is a late arrival for an already-ended session: releases
/// only this actor's holds without landing, resurrecting `session.ended`, or
/// mutating other state. (`clear_on_end` clears `session.binding`, so host
/// matching here intentionally checks `session.host`.)
fn is_late_after_end(state: &DirState, event: &HookEvent) -> bool {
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

fn intercept_late_after_end(
    locked: &mut Locked,
    place: &Place,
    event: &HookEvent,
    at: u64,
) -> bool {
    if !is_late_after_end(&locked.state, event) {
        return false;
    }
    let agent = locked.state.session.actor(event);
    hold::drain_agent_all(&mut locked.state, place, &agent, at);
    locked.state.session.select_active();
    if let Err(e) = locked.save(false) {
        aigit_plugin_kit::warn!("aigit-agent: {e}");
    }
    true
}

fn binding_key(binding: Option<&HostBinding>) -> Option<BindingKey> {
    binding.map(|b| b.version)
}

fn same_binding(a: Option<&HostBinding>, b: Option<&HostBinding>) -> bool {
    binding_key(a) == binding_key(b)
}

/// A cross-directory write must not establish or replace the origin's owner.
/// Persist its warning only for an identified, still active source session.
pub(super) fn owns_visit(
    session: &Session,
    event: &HookEvent,
    binding: Option<&HostBinding>,
) -> bool {
    session.ended.is_none()
        && session.id.as_ref().is_some_and(|id| !id.trim().is_empty())
        && session.id == event.session
        && session.host.as_ref() == Some(&event.host)
        && same_binding(session.binding.as_ref(), binding)
}

/// Whether `event` is a named main-session `SessionStart` allowed to establish
/// or switch the directory's owning session.
fn is_named_session_start(event: &HookEvent) -> bool {
    event.moment == Moment::SessionStart && event.subagent.is_none() && event.session.is_some()
}

/// A child with a distinct, explicit owning session cannot join a different
/// session. An adapter with only the child's own ID makes no such claim.
fn conflicts_with_active_owner(session: &Session, event: &HookEvent) -> bool {
    session.ended.is_none()
        && match (&event.subagent, &event.session) {
            (Some(child), Some(owner)) => child.id.as_ref() != Some(owner),
            _ => event.moment == Moment::SessionStart,
        }
}

/// Pure host/binding/session ownership check shared across hook entry and
/// read-only `BeforeTool` preflight.
fn assess_ownership(
    session: &Session,
    event: &HookEvent,
    binding: Option<&HostBinding>,
) -> Result<PreCheck, String> {
    // Session ids are local to a host. A delayed tool, child or end from a
    // different host cannot replace the active owner or its wake address.
    let different_host = session.host.as_ref().is_some_and(|host| {
        host != &event.host || !same_binding(session.binding.as_ref(), binding)
    });
    // Existing native callers can report the same session through different
    // tool shims. A new SessionStart, or either side being an independently
    // installed program, establishes a distinct session boundary.
    let changed_boundary = different_host
        && (event.moment == Moment::SessionStart || binding.is_some() || session.binding.is_some());
    // Child completion is a subagent turn-end. A later disposal signal must
    // neither close the main session nor re-register a child as busy.
    if event.moment == Moment::SessionEnd
        && (event.subagent.is_some()
            || different_host
            || (event.session.is_some() && event.session != session.id))
    {
        return Ok(PreCheck::Ignore);
    }
    let named_start = is_named_session_start(event);
    if changed_boundary && !named_start {
        return Err("该目录已有其他宿主或版本的会话，请由当前宿主重新发出 session_start".into());
    }
    let session_mismatch = session.id.is_some() && session.id != event.session;
    if session_mismatch
        && !named_start
        && (binding.is_some() || conflicts_with_active_owner(session, event))
    {
        return Err(
            "宿主会话号缺失或尚未登记，请先由所属主会话发出带会话号的 session_start".into(),
        );
    }
    Ok(PreCheck::Admit(Ownership {
        different_host,
        changed_boundary,
    }))
}

/// Read-only session gate for `BeforeTool`: intercepts late arrivals after
/// `SessionEnd` and verifies host/binding/session ownership without mutating
/// `hook_seq`, `idle`, or `host` when the call does not need to enter `enter`.
pub(super) fn preflight(
    mut locked: Locked,
    place: &Place,
    event: &HookEvent,
    binding: Option<&HostBinding>,
    at: u64,
) -> Result<Option<Locked>, String> {
    locked.state.session.select_event(event);
    if intercept_late_after_end(&mut locked, place, event, at) {
        return Ok(None);
    }
    match assess_ownership(&locked.state.session, event, binding)? {
        PreCheck::Admit(_) => Ok(Some(locked)),
        PreCheck::Ignore => Ok(None),
    }
}

/// Admit a hook into this directory's session: filter late/stale events,
/// enforce host and binding ownership, run deferred lineage/wake lookups
/// outside the directory lock with full re-verification, and apply session
/// transitions (`SessionEnd`, mid-session attach, or `switch_session`).
/// Returns `Ok(None)` for a handled `SessionEnd`, a stale event, or a hook
/// superseded during an out-of-lock lookup.
pub(super) fn enter(
    mut locked: Locked,
    place: &Place,
    input: &HookInput,
    resolvers: &dyn HookResolvers,
    at: u64,
) -> Result<Option<Locked>, String> {
    let event = &input.event;
    locked.state.session.select_event(event);
    if intercept_late_after_end(&mut locked, place, event, at) {
        return Ok(None);
    }
    let binding = resolvers.binding();
    let PreCheck::Admit(ownership) = assess_ownership(&locked.state.session, event, binding)?
    else {
        return Ok(None);
    };
    if event.subagent.is_some() {
        return enter_subagent(locked, place, event, resolvers, at);
    }
    if is_named_session_start(event) && locked.state.session.id.is_some() {
        let state = &mut locked.state;
        if state.session.host.as_ref() != Some(&event.host) || state.session.id != event.session {
            state.session.add_root(event);
        } else if state.session.ended.is_some() {
            state.session.woken = None;
            for note in &mut state.inbox.notes {
                if note.todo
                    && note.for_root(state.session.slot)
                    && event.session.as_ref().is_some_and(|id| note.to.matches(id))
                {
                    note.due_next_turn = false;
                }
            }
        }
    }
    let idle = locked.state.session.idle;
    touch_hook(&mut locked.state, at);
    if input.session_source.as_deref() == Some("compact") {
        // 压缩不开新回合，之后不会有 Stop 来标回空闲。
        locked.state.session.idle = idle;
    }
    if event.moment == Moment::SessionEnd {
        on_end(locked, place, at)?;
        return Ok(None);
    }
    let reset = ownership.changed_boundary && locked.state.session.id != event.session;
    sync_session_id(&mut locked, place, event, at, reset)?;
    // Persist selection together with the hook. Session switches clear any
    // old endpoint before the new host contributes its own witness.
    if ownership.different_host {
        locked.state.session.wake_to = None;
    }
    locked.state.session.host = Some(event.host.clone());
    locked.state.session.binding = binding.cloned();
    locked.state.session.ended = None;
    apply_wake_witness(locked, place, input, resolvers, at)
}

fn touch_hook(state: &mut DirState, at: u64) {
    state.session.hook_seq = state.session.hook_seq.saturating_add(1);
    state.session.last_hook = at;
    state.session.idle = IdleState::Busy;
    state.withdraw(CORE, alarms::WAKE_FAILED);
}

fn touch_subagent_hook(state: &mut DirState, at: u64) {
    state.session.hook_seq = state.session.hook_seq.saturating_add(1);
    state.session.last_hook = at;
}

fn enter_subagent(
    locked: Locked,
    place: &Place,
    event: &HookEvent,
    resolvers: &dyn HookResolvers,
    at: u64,
) -> Result<Option<Locked>, String> {
    let Some((mut locked, lineage)) =
        resolve_deferred_lineage(locked, place, event, resolvers, at)?
    else {
        return Ok(None);
    };
    let state = &mut locked.state;
    touch_subagent_hook(state, at);
    register_subagent(state, event, lineage, at);
    reopen_standalone_subagent(state, event);
    Ok(Some(locked))
}

/// Multi-turn standalone worktree subagent resuming after an earlier exit:
/// reopen `session.ended` only when no main session owns this directory.
/// If a different standalone subagent takes over an ended directory, reset the
/// read log so the prior subagent's reads do not carry over.
fn reopen_standalone_subagent(state: &mut DirState, event: &HookEvent) {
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
}

fn register_subagent(state: &mut DirState, event: &HookEvent, lookup: LineageLookup, at: u64) {
    let Some(sub) = &event.subagent else {
        return;
    };
    let id = state.session.actor(event);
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
    let parent = parent
        .filter(|p| Some(p) != state.session.id.as_ref())
        .map(|p| state.session.scoped(&p));
    state.register_agent(&id, parent.as_deref(), is_root, unknown, at);
}

/// Finish the session before unlocking. A new session can reuse the same hold
/// keys, and reverts discovered at this point are informational notes (X35).
fn on_end(mut locked: Locked, place: &Place, at: u64) -> Result<(), String> {
    locked.ensure_seen_loaded()?;
    let root = locked.state.session.scoped("");
    hold::drain_subtree_all(&mut locked.state, place, &root, at);
    locked.state.close_session();
    if locked.state.session.active() {
        locked.state.session.select_active();
        return locked.save(false);
    }
    locked.save(false)?;

    let dir = locked.state.dir.clone();
    let owner = deferred::SessionGuard::capture(&locked.state);
    let hook_seq = locked.state.session.hook_seq;
    let snap_main = locked.state.repo.main.clone();
    drop(locked);

    let view = match Client::new(&place.root).status() {
        Ok(raw) => Snapshot::from(&raw).landing_view(),
        Err(error) => {
            aigit_plugin_kit::warn!(
                code = error.code,
                "aigit-agent: 会话结束时读取撤回记录失败：{}",
                error.message
            );
            return Ok(());
        }
    };

    // Guard on session ownership + hook_seq rather than file_stamp so a
    // concurrent `tell` never cancels X35 revert-as-note settlement.
    let mut locked = state::lock_light(&place.data(), &dir)?;
    locked
        .state
        .session
        .select_root(owner.host.as_deref(), owner.id.as_deref());
    if locked.state.session.active()
        || locked.state.session.hook_seq != hook_seq
        || deferred::SessionGuard::capture(&locked.state) != owner
    {
        return Ok(());
    }
    let main_guard = if locked.state.repo.main != snap_main && view.main != locked.state.repo.main {
        landing::MainGuard::Preserve
    } else {
        landing::MainGuard::Advance(None)
    };
    landing::settle_precomputed(
        &mut locked.state,
        &view,
        None,
        landing::SettleAt::MidTurn,
        main_guard,
    );
    locked.state.session.select_active();
    locked.save(false)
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
        // The first named owner inherits live subagents and their read log,
        // but an anonymous in-flight reply cannot speak for this session.
        // Leave session_gen alone so concurrent lineage lookups can attach.
        for note in &mut locked.state.inbox.notes {
            note.pending.clear();
        }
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

/// Deliver notices due at the next opening together with the one-time session
/// reminder (`Moment::SessionStart`).
pub(super) fn on_start(call: &Call, locked: &mut Locked) -> Result<Reply, String> {
    let agent = locked.state.session.actor(call.event);
    if call.event.subagent.is_some() {
        record_agent_head(&mut locked.state, &agent, call.place.head_fast().as_deref());
        return Ok(Reply::Nothing);
    }
    locked.ensure_seen_loaded()?;
    let state = &mut locked.state;
    if let Some(snap) = snapshot_now(call, state) {
        if state.session.reminded.is_none() && snap.landing_view().has_unlanded_work() {
            super::origin::handoff(state, &call.place, &snap);
        }
        let h = state.repo.head.clone();
        record_agent_head(state, &agent, h.as_deref());
    } else {
        record_agent_head(state, &agent, call.place.head_fast().as_deref());
    }

    let session = call.event.session.clone().unwrap_or_default();
    let recipient = recipient_of(call.event);
    if state.session.reminded.as_deref() == Some(session.as_str()) {
        return Ok(delivery::hook::say(
            state,
            call.carry(),
            call.event,
            recipient,
            &[],
            || Config::load_for(&call.place).wait,
        ));
    }
    let mut reply = Reply::Context {
        text: texts::SESSION_START.into(),
    };
    if !call.replies.allows(&reply) {
        return Ok(Reply::Nothing);
    }
    if let Reply::Context { text } =
        delivery::hook::say(state, call.carry(), call.event, recipient, &[], || {
            Config::load_for(&call.place).wait
        })
    {
        reply = Reply::Context {
            text: format!("{}\n{text}", texts::SESSION_START),
        };
    }
    let others = state
        .session
        .peers
        .iter()
        .filter(|r| r.ended.is_none())
        .filter_map(|r| Some(format!("{}/{}", r.host.as_deref()?, r.id.as_deref()?)))
        .collect::<Vec<_>>();
    if !others.is_empty()
        && let Reply::Context { text } = &mut reply
    {
        text.push_str(&format!("\n{} 也在用这个目录。文件只有一份，测试会互相影响，改动会一起落地。要分开请用 aigit connect 另开目录。", others.join("、")));
    }
    state.session.reminded = Some(session);
    Ok(reply)
}

#[cfg(test)]
mod tests;
