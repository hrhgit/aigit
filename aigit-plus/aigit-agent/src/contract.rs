//! The base owns program binding and invokes deferred lookups. Only the
//! host-neutral facts and native adapter interface are shared with adapters.

pub use aigit_host_kit::contract::*;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[cfg(test)]
mod tests;

/// The program that opened a session. This evidence lives inside the base,
/// separately from the public HookInput wire format.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostBinding {
    pub(crate) program: PathBuf,
    pub(crate) stamp: aigit_plugin_kit::platform::FileStamp,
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
    fn bound(&self, host: &str, binding: Option<&HostBinding>) -> Option<Box<dyn WakeAdapter>> {
        if binding.is_some() {
            return None;
        }
        self.get(host)
    }

    fn get(&self, host: &str) -> Option<Box<dyn WakeAdapter>>;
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

    /// Re-check an external program after an opening waited for the directory
    /// lock. Native adapters have no registration to verify.
    fn verify_binding(&self) -> Result<(), String> {
        Ok(())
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
}

impl<'a> HostHookResolvers<'a> {
    pub(crate) fn new(host: &'a dyn Host, event: &'a HookEvent) -> Self {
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

/// Adapts a boxed native [`Host`] into [`WakeAdapter`].
pub(crate) struct HostWakeAdapter(pub(crate) Box<dyn Host>);

impl WakeAdapter for HostWakeAdapter {
    fn wake_capabilities(&self) -> WakeCapabilities {
        self.0.wake_capabilities()
    }

    fn wake(&self, call: &WakeCall) -> WakeOutcome {
        self.0.wake(call)
    }
}
