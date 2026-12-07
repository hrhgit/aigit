//! Between the adapters and the core.
//!
//! Two switches for the adapters' tests:
//! - `AIGIT_AGENT_LOG` names a file: each event is appended to it as one
//!   JSON line.
//! - `AIGIT_AGENT_REPLY` holds a `Reply` as JSON: it is the reply to every
//!   event instead of the core's, so a test can check how the adapter
//!   renders it.

use crate::contract::{HookEvent, Host, Reply};
use std::io::Write;

pub fn decide(host: &dyn Host, event: &HookEvent) -> Reply {
    if let Some(path) = std::env::var_os("AIGIT_AGENT_LOG")
        && let Ok(line) = serde_json::to_string(event)
        && let Ok(mut file) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
    {
        let _ = writeln!(file, "{line}");
    }
    if let Some(reply) = std::env::var("AIGIT_AGENT_REPLY")
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
    {
        return reply;
    }
    crate::core::decide(host, event)
}
