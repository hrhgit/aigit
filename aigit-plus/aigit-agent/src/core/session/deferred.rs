//! Lock-free deferred lookups for session admission (`resolve_lineage` and
//! `resolve_wake_address`) and for calls whose end was never reported
//! (`ended_tools`), with unified out-of-lock re-verification.

use super::{BindingKey, binding_key, intercept_late_after_end, same_binding};
use crate::contract::{
    HookEvent, HookInput, HookResolvers, HostBinding, Lineage, Moment, WakeWitness,
};

use crate::core::hold;
use crate::core::place::Place;
use crate::core::state::{self, DirState, Locked};
use std::path::Path;

/// Snapshot of session ownership captured before releasing the directory lock.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct SessionGuard {
    pub(super) id: Option<String>,
    session_gen: u64,
    generation: u64,
    ended: Option<u64>,
    pub(super) host: Option<String>,
    binding: Option<BindingKey>,
}

pub(super) enum LineageLookup {
    NotRun,
    Resolved(Option<Lineage>),
}

impl SessionGuard {
    pub(super) fn capture(state: &DirState) -> Self {
        Self {
            id: state.session.id.clone(),
            session_gen: state.session.session_gen,
            generation: state.session.generation,
            ended: state.session.ended,
            host: state.session.host.clone(),
            binding: binding_key(state.session.binding.as_ref()),
        }
    }

    pub(super) fn matches(
        &self,
        state: &DirState,
        event: &HookEvent,
        binding: Option<&HostBinding>,
        allow_attach: bool,
    ) -> bool {
        if state.session.generation != self.generation
            || state.session.session_gen != self.session_gen
            || state.session.ended != self.ended
        {
            return false;
        }
        let id_ok = match &self.id {
            Some(id) => state.session.id.as_ref() == Some(id),
            None if !allow_attach => state.session.id.is_none(),
            None => {
                state.session.id.is_none()
                    || (binding.is_none() && event.session.is_none())
                    || state.session.id == event.session
            }
        };
        let host_ok = match &self.host {
            Some(host) => {
                state.session.host.as_ref() == Some(host)
                    && binding_key(state.session.binding.as_ref()) == self.binding
            }
            None if !allow_attach => {
                state.session.host.is_none() && state.session.binding.is_none()
            }
            None => {
                state.session.host.is_none()
                    || (state.session.host.as_deref() == Some(event.host.as_str())
                        && same_binding(state.session.binding.as_ref(), binding))
            }
        };
        id_ok && host_ok
    }
}

fn relock(data: &Path, dir: &str, load_seen: bool) -> Result<Locked, String> {
    if load_seen {
        state::lock(data, dir)
    } else {
        state::lock_light(data, dir)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RelockPolicy {
    /// Silently drop on any ownership change.
    Strict,
    /// Allow an unowned directory to attach to this same host/session.
    AllowAttach,
}

struct OutsideLock {
    at: u64,
    keep_seen_loaded: bool,
    save_before: bool,
    policy: RelockPolicy,
}

/// Drop the directory lock while running an expensive resolver, then relock,
/// expire stale holds, intercept late arrivals after `SessionEnd`, and verify
/// session identity, host, binding, and generation before resuming.
fn resolve_outside_lock<T>(
    mut locked: Locked,
    place: &Place,
    event: &HookEvent,
    binding: Option<&HostBinding>,
    opts: OutsideLock,
    resolve: impl FnOnce() -> Result<T, String>,
) -> Result<Option<(Locked, T)>, String> {
    let dir = locked.state.dir.clone();
    if opts.save_before {
        locked.save(false)?;
    }
    let guard = SessionGuard::capture(&locked.state);
    let allow_attach = opts.policy == RelockPolicy::AllowAttach;
    drop(locked);
    let value = resolve();
    let mut locked = relock(&place.data(), &dir, opts.keep_seen_loaded)?;
    locked.state.session.select_event(event);
    hold::expire_stale(&mut locked.state, opts.at);
    if intercept_late_after_end(&mut locked, place, event, opts.at) {
        return Ok(None);
    }
    if guard.matches(&locked.state, event, binding, allow_attach) {
        return Ok(Some((locked, value?)));
    }
    Ok(None)
}

fn needs_deferred_lineage(state: &DirState, event: &HookEvent) -> bool {
    let Some(sub) = &event.subagent else {
        return false;
    };
    let id = state.session.actor(event);
    sub.id.is_some()
        && sub.parent.is_none()
        && !sub.parent_is_root
        && !state.session.agents.contains_key(&id)
}

/// Resolve missing subagent lineage outside the directory lock, verifying
/// session identity, host, binding, and generation before resuming.
pub(super) fn resolve_deferred_lineage(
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
    let Some((locked, lineage)) = resolve_outside_lock(
        locked,
        place,
        event,
        resolvers.binding(),
        OutsideLock {
            at,
            keep_seen_loaded,
            save_before: false,
            policy: RelockPolicy::AllowAttach,
        },
        || resolvers.try_resolve_lineage(),
    )?
    else {
        return Ok(None);
    };
    Ok(Some((locked, LineageLookup::Resolved(lineage))))
}

/// Apply an inline or deferred wake-address witness, running expensive
/// discovery outside the directory lock and verifying the owning host/session
/// before writing `session.wake_to`.
pub(super) fn apply_wake_witness(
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
                if let Some(to) = resolvers.try_resolve_wake_address(prev.as_deref())? {
                    locked.state.session.wake_to = Some(to);
                }
                return Ok(Some(locked));
            }
            let Some((mut locked, resolved)) = resolve_outside_lock(
                locked,
                place,
                &input.event,
                resolvers.binding(),
                OutsideLock {
                    at,
                    keep_seen_loaded,
                    save_before: true,
                    policy: RelockPolicy::Strict,
                },
                || resolvers.try_resolve_wake_address(prev.as_deref()),
            )?
            else {
                return Ok(None);
            };
            if let Some(to) = resolved
                && locked.state.session.wake_to == prev
            {
                locked.state.session.wake_to = Some(to);
            }
            Ok(Some(locked))
        }
    }
}

/// Before deciding at a moment that may land or let main in, ask the host
/// about calls still held without a report of their end, and release the ended
/// ones. Returns whether that closed the directory's last open task.
pub(in crate::core) fn settle_ended_tools(
    locked: Locked,
    place: &Place,
    event: &HookEvent,
    resolvers: &dyn HookResolvers,
    at: u64,
) -> Result<Option<(Locked, bool)>, String> {
    if !matches!(
        event.moment,
        Moment::TurnStart | Moment::AfterTool | Moment::TurnEnd
    ) || !resolvers.can_tell_ended_tools()
    {
        return Ok(Some((locked, false)));
    }
    let agent = locked.state.session.actor(event);
    let current = event.tool.as_ref().and_then(|tool| tool.id.as_deref());
    let Some((ids, since)) = hold::unreported_calls(&locked.state, &agent, current, at) else {
        return Ok(Some((locked, false)));
    };
    let Some((mut locked, ended)) = resolve_outside_lock(
        locked,
        place,
        event,
        resolvers.binding(),
        OutsideLock {
            at,
            keep_seen_loaded: false,
            save_before: true,
            policy: RelockPolicy::Strict,
        },
        || resolvers.try_ended_tools(&ids, since),
    )?
    else {
        return Ok(None);
    };
    let freed = hold::release_ended(&mut locked.state, place, &agent, &ended, at);
    Ok(Some((locked, freed)))
}
