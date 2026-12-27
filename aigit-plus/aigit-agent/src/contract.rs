//! The base owns program binding and invokes deferred lookups. Only the
//! host-neutral facts and native adapter interface are shared with adapters.

pub use aigit_host_kit::contract::*;
use serde::{Deserialize, Serialize};

#[cfg(test)]
mod tests;

/// The protocol version and wake capabilities of the host that opened a session.
/// Sessions stay bound to `(host_id, version, session_id, session_gen)` so patch
/// upgrades of a v1 adapter continue active sessions smoothly without restarts.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostBinding {
    pub(crate) version: u32,
    pub(crate) wake: WakeCapabilities,
}

/// Minimal reverse-wake interface consumed by `core/wake.rs`.
pub trait WakeAdapter {
    fn wake_capabilities(&self) -> WakeCapabilities;
    fn wake(&self, call: &WakeCall) -> WakeOutcome;
}

/// Lookup table resolving a stored `session.host` id to its [`WakeAdapter`].
pub trait WakeRegistry {
    /// This is a pure lookup. Any filesystem or adapter work belongs in wake().
    /// A production registry must reject an absent binding. Test registries
    /// may provide a synthetic binding boundary without adding a name-only
    /// fallback to the shared contract.
    fn bound(&self, host: &str, binding: Option<&HostBinding>) -> Option<Box<dyn WakeAdapter>>;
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

    /// `None` is a successful lookup with an unknown parent. A transport
    /// failure must not register an unknown parent and suppress later lookups.
    fn try_resolve_lineage(&self) -> Result<Option<Lineage>, String> {
        Ok(self.resolve_lineage())
    }

    fn can_tell_ended_tools(&self) -> bool {
        false
    }

    /// Which of the calls `ids`, none started before `since` (Unix seconds),
    /// ended according to the host's own records.
    fn try_ended_tools(&self, _ids: &[String], _since: u64) -> Result<Vec<String>, String> {
        Ok(Vec::new())
    }

    fn needs_wake_resolve(&self, _prev: Option<&str>) -> bool {
        false
    }

    fn resolve_wake_address(&self, _prev: Option<&str>) -> Option<String> {
        None
    }

    /// Like `try_resolve_lineage`, distinguish no new evidence from a broken exchange.
    fn try_resolve_wake_address(&self, prev: Option<&str>) -> Result<Option<String>, String> {
        Ok(self.resolve_wake_address(prev))
    }
}

/// Zero-cost resolver for adapters with no deferred lookups.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoResolvers;

impl HookResolvers for NoResolvers {}

/// Thin bridge adapting a native [`Host`] + [`HookEvent`] into [`HookResolvers`].
pub(crate) struct HostHookResolvers<'a> {
    host: &'a dyn Host,
    event: &'a HookEvent,
    binding: Option<HostBinding>,
}

impl<'a> HostHookResolvers<'a> {
    pub(crate) fn new(host: &'a dyn Host, event: &'a HookEvent) -> Self {
        Self {
            host,
            event,
            binding: None,
        }
    }

    pub(crate) fn bound(host: &'a dyn Host, event: &'a HookEvent, binding: HostBinding) -> Self {
        Self {
            host,
            event,
            binding: Some(binding),
        }
    }
}

impl HookResolvers for HostHookResolvers<'_> {
    fn binding(&self) -> Option<&HostBinding> {
        self.binding.as_ref()
    }

    fn can_resolve_lineage(&self) -> bool {
        self.host.can_resolve_lineage()
    }

    fn resolve_lineage(&self) -> Option<Lineage> {
        self.host
            .resolve_lineage(self.event)
            .and_then(|(parent, parent_is_root)| {
                (parent.is_some() || parent_is_root).then_some(Lineage {
                    parent,
                    parent_is_root,
                })
            })
    }

    fn can_tell_ended_tools(&self) -> bool {
        self.host.can_tell_ended_tools()
    }

    fn try_ended_tools(&self, ids: &[String], since: u64) -> Result<Vec<String>, String> {
        Ok(self.host.ended_tools(self.event, ids, since))
    }

    fn needs_wake_resolve(&self, prev: Option<&str>) -> bool {
        self.host.needs_wake_resolve(self.event, prev)
    }

    fn resolve_wake_address(&self, prev: Option<&str>) -> Option<String> {
        self.host
            .wake_address_with_prev(self.event, prev)
            .filter(|addr| !addr.trim().is_empty() && !addr.contains(['\r', '\n', '\0']))
    }
}
