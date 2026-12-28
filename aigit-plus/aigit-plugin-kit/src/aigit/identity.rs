//! Identity shared by local commands and the host event recorder.

use std::path::Path;

pub fn environment_agent() -> Option<String> {
    std::env::var("AIGIT_AGENT")
        .ok()
        .filter(|agent| !agent.trim().is_empty())
}

/// Resolve a command's Agent address. An explicitly empty address selects
/// machine-only identity. The Agent plugin can be installed independently.
pub fn current_agent(cwd: &Path, explicit: Option<&str>) -> Option<String> {
    if let Some(address) = explicit {
        return (!address.trim().is_empty()).then(|| address.to_owned());
    }
    environment_agent().or_else(|| {
        let (ok, reply) = super::json(cwd, &["agent", "whoami", "--json"])?;
        if !ok || reply["ok"] != true {
            return None;
        }
        reply["agent"]
            .as_str()
            .filter(|id| !id.is_empty())
            .map(str::to_owned)
    })
}

/// Use the same address syntax for a host query and a hook-recorded version.
pub fn host_agent(host: &str, session: &str) -> Option<String> {
    let plain = host.starts_with(|c: char| c.is_ascii_alphanumeric())
        && host
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'));
    let session = session.trim();
    if !plain || session.is_empty() || session.contains(['\n', '\r', '\0']) {
        return None;
    }
    Some(format!("{host}/{session}"))
}
