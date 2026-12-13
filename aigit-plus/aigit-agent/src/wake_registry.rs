//! Default reverse-wake registry wiring external host bindings (`extension`)
//! and built-in hosts (`hosts`).
//!
//! Lookup is pure in-memory selection and never reads configuration, touches
//! the filesystem, or spawns a subprocess (safe while holding a directory state
//! lock). Bound sessions always take precedence over built-in host names;
//! registration and file-identity checks run outside the lock in `wake()`.

use crate::contract::{HostBinding, WakeAdapter, WakeRegistry};
use crate::{extension, hosts};

pub(crate) struct InstalledHosts;

impl WakeRegistry for InstalledHosts {
    fn bound(&self, host: &str, binding: Option<&HostBinding>) -> Option<Box<dyn WakeAdapter>> {
        match binding {
            Some(binding) => Some(extension::adapter(host, binding)),
            None => self.get(host),
        }
    }

    fn get(&self, host: &str) -> Option<Box<dyn WakeAdapter>> {
        hosts::wake_adapter(host)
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
    fn default_registry_prioritizes_binding_over_builtin_without_spawning() {
        let reg = InstalledHosts;
        let no_wake = sample_binding("/nonexistent/aigit-agent-ext", false, false);
        let checked = sample_binding("/nonexistent/aigit-agent-ext", true, true);

        // Unbound lookup matches built-in hosts and returns None for external/unknown names.
        assert_eq!(
            reg.bound("agy", None).unwrap().wake_capabilities(),
            WakeCapabilities {
                can_wake: true,
                checks_idle: false,
            }
        );
        assert_eq!(
            reg.bound("claude", None).unwrap().wake_capabilities(),
            WakeCapabilities {
                can_wake: true,
                checks_idle: true,
            }
        );
        assert!(reg.bound("alpha", None).is_none());
        assert!(reg.get("alpha").is_none());

        // Bound lookup always uses the binding's adapter & capabilities, even on built-in names.
        for host in ["agy", "claude", "codex", "dsh", "alpha"] {
            let adapter = reg.bound(host, Some(&no_wake)).expect("bound adapter");
            assert_eq!(
                adapter.wake_capabilities(),
                WakeCapabilities {
                    can_wake: false,
                    checks_idle: false,
                },
                "binding must override built-in capabilities for {host}"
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
