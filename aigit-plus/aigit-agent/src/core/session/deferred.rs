//! Lock-free deferred lookups for session admission (`resolve_lineage`,
//! `resolve_wake_address`, and external opening verification) with unified
//! out-of-lock re-verification.

use super::{BindingKey, binding_key, intercept_late_after_end, same_binding};
use crate::contract::{HookEvent, HookInput, HookResolvers, HostBinding, Lineage, WakeWitness};
use crate::core::delivery::note::agent_of;
use crate::core::hold;
use crate::core::place::Place;
use crate::core::state::{self, DirState, Locked};
use std::path::Path;

/// Snapshot of session ownership captured before releasing the directory lock.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct SessionGuard {
    id: Option<String>,
    session_gen: u64,
    ended: Option<u64>,
    host: Option<String>,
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
        if state.session.session_gen != self.session_gen || state.session.ended != self.ended {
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

    /// A normal `SessionEnd` advances the generation by one, clears the
    /// binding, marks `ended`, and leaves the ended owner's id and host intact.
    fn ended_normally(&self, state: &DirState) -> bool {
        self.ended.is_none()
            && self.host.is_some()
            && state.session.ended.is_some()
            && state.session.id == self.id
            && state.session.host == self.host
            && state.session.binding.is_none()
            && state.session.session_gen == self.session_gen.wrapping_add(1)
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
    /// Named external `SessionStart`: re-verify once if the previous active
    /// session ended normally while unlocked, and report any takeover.
    Opening,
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
    mut resolve: impl FnMut() -> Result<T, String>,
) -> Result<Option<(Locked, T)>, String> {
    let dir = locked.state.dir.clone();
    if opts.save_before {
        locked.save(false)?;
    }
    let mut guard = SessionGuard::capture(&locked.state);
    let mut allow_end_recheck = opts.policy == RelockPolicy::Opening;
    let allow_attach = opts.policy == RelockPolicy::AllowAttach;
    loop {
        drop(locked);
        let value = resolve();
        locked = relock(&place.data(), &dir, opts.keep_seen_loaded)?;
        hold::expire_stale(&mut locked.state, opts.at);
        if intercept_late_after_end(&mut locked, place, event, opts.at) {
            return Ok(None);
        }
        if guard.matches(&locked.state, event, binding, allow_attach) {
            return Ok(Some((locked, value?)));
        }
        if allow_end_recheck && value.is_ok() && guard.ended_normally(&locked.state) {
            allow_end_recheck = false;
            guard = SessionGuard::capture(&locked.state);
            continue;
        }
        if opts.policy == RelockPolicy::Opening {
            value?;
            return Err("宿主开场在锁外校验期间已被其他会话接管，请重新开始会话".into());
        }
        return Ok(None);
    }
}

/// Re-verify an external adapter's registration outside the directory lock
/// before admitting a named `SessionStart`.
pub(super) fn verify_opening(
    locked: Locked,
    place: &Place,
    event: &HookEvent,
    resolvers: &dyn HookResolvers,
    at: u64,
    keep_seen_loaded: bool,
) -> Result<Option<Locked>, String> {
    let Some((locked, ())) = resolve_outside_lock(
        locked,
        place,
        event,
        resolvers.binding(),
        OutsideLock {
            at,
            keep_seen_loaded,
            save_before: false,
            policy: RelockPolicy::Opening,
        },
        || resolvers.verify_binding(),
    )?
    else {
        return Ok(None);
    };
    Ok(Some(locked))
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
