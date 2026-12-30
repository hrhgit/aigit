//! Between the adapters and the core.
//!
//! Two switches for the adapters' tests:
//! - `AIGIT_AGENT_LOG` names a file: each event is appended to it as one
//!   JSON line.
//! - `AIGIT_AGENT_REPLY` holds a `Reply` as JSON: it is the reply to every
//!   event instead of the core's, so a test can check how the adapter
//!   renders it.

use crate::contract::{HookEvent, Host, HostHookResolvers, Reply};
use crate::core::delivery::receipt::{Receipt, decide_bound};

pub fn decide(host: &dyn Host, event: &HookEvent) -> (Reply, Option<Receipt>) {
    if let Some(reply) = aigit_host_kit::replay::observe(event) {
        return (reply, None);
    }
    let agent = event.session.as_deref();
    let agent = agent.and_then(|id| aigit_plugin_kit::aigit::identity::host_agent(host.name(), id));
    aigit_plugin_kit::log::about(event.cwd.as_deref(), agent);
    let input = host.normalize(event);
    let resolvers = HostHookResolvers::new(host, event);
    decide_bound(&input, &resolvers).unwrap_or_else(|e| {
        aigit_plugin_kit::warn!("aigit-agent: {e}");
        (Reply::Nothing, None)
    })
}
