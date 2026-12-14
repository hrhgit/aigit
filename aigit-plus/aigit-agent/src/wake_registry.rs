//! Default reverse-wake registry wiring external host bindings (`extension`).
//!
//! Lookup is pure in-memory selection and never reads configuration, touches
//! the filesystem, or spawns a subprocess (safe while holding a directory state
//! lock). Registration and file-identity checks run outside the lock in
//! `wake()`.

use crate::contract::{HostBinding, WakeAdapter, WakeRegistry};
use crate::extension;

pub(crate) struct InstalledHosts;

impl WakeRegistry for InstalledHosts {
    fn bound(&self, host: &str, binding: Option<&HostBinding>) -> Option<Box<dyn WakeAdapter>> {
        binding.map(|binding| extension::adapter(host, binding))
    }

    fn get(&self, _host: &str) -> Option<Box<dyn WakeAdapter>> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::contract::WakeCapabilities;
    use serde_json::json;
    fn sample_binding(program: &str, can_wake: bool, checks_idle: bool) -> HostBinding {
        serde_json::from_value(json!({
            "program": program,
            "stamp": {"id": {"a": 1, "b": 2}, "len": 64, "modified": 1000},
            "wake": {"can_wake": can_wake, "checks_idle": checks_idle}
        }))
        .unwrap()
    }

    #[test]
    fn default_registry_uses_external_bindings_without_spawning() {
        let reg = InstalledHosts;
        let no_wake = sample_binding("/nonexistent/aigit-agent-ext", false, false);
        let checked = sample_binding("/nonexistent/aigit-agent-ext", true, true);

        for host in crate::hosts::names().into_iter().chain(["demo"]) {
            assert!(reg.bound(host, None).is_none());
            assert!(reg.get(host).is_none());
            let adapter = reg.bound(host, Some(&no_wake)).expect("bound adapter");
            assert_eq!(
                adapter.wake_capabilities(),
                WakeCapabilities {
                    can_wake: false,
                    checks_idle: false,
                },
                "binding must supply disabled capabilities for {host}"
            );
            let adapter = reg.bound(host, Some(&checked)).expect("bound adapter");
            assert_eq!(
                adapter.wake_capabilities(),
                WakeCapabilities {
                    can_wake: true,
                    checks_idle: true,
                },
                "binding must supply checked capabilities for {host}"
            );
        }
    }
}
