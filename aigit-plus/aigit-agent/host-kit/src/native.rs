//! Shared native hook parsing from raw stdin bytes to [`HookEvent`] or an
//! immediate native [`Output`].
//!
//! Standalone adapters run this before opening a connection to the base.

use crate::before_tool_peek::{self, Peek};
use crate::contract::{HookEvent, Host, Output, Reply};
use crate::fields::USAGE_ERR_PREFIX;
use serde_json::Value;

/// Parse raw hook stdin bytes for `host`.
///
/// Returns `Ok(event)` only when the hook should proceed to the base.
/// Returns `Err(output)` with the exact native stdout, stderr, and exit code
/// to write immediately when the call short-circuits, is an unused hook, or
/// fails validation/JSON decoding.
///
/// A non-hold call can still report a planned write. Only hosts unable to
/// return context can discard all such calls before parsing tool facts.
pub fn parse(
    host: &dyn Host,
    hook: Option<&str>,
    raw: &[u8],
    fast: bool,
) -> Result<HookEvent, Output> {
    let mut preview_only = false;
    if fast {
        match before_tool_peek::check(host, hook, raw) {
            Peek::Skip(_) if host.capabilities().context_before_tool => preview_only = true,
            Peek::Skip(resolved) => {
                return Err(host.render_hook(None, Some(&resolved), &Reply::Nothing));
            }
            Peek::UsageError(e) => return Err(usage_error(host, &e)),
            Peek::FullParse => {}
        }
    }
    let payload = match serde_json::from_slice::<Value>(raw) {
        Ok(payload) => payload,
        Err(e) => {
            return Err(with_stderr(
                host.render_hook(None, hook, &Reply::Nothing),
                format!("aigit-agent: cannot read JSON payload: {e}"),
            ));
        }
    };
    let noop_hook = resolve_noop_hook(host, hook, &payload);
    match host.parse_owned(hook, payload) {
        Ok(Some(event))
            if preview_only && !event.tool.as_ref().is_some_and(|t| t.has_write_paths()) =>
        {
            Err(host.render_hook(None, noop_hook.as_deref(), &Reply::Nothing))
        }
        Ok(Some(event)) => Ok(event),
        Ok(None) => Err(host.render_hook(None, noop_hook.as_deref(), &Reply::Nothing)),
        Err(e) if e.starts_with(USAGE_ERR_PREFIX) => Err(usage_error(host, &e)),
        Err(e) => Err(with_stderr(
            host.render_hook(None, noop_hook.as_deref(), &Reply::Nothing),
            format!("aigit-agent: {}: {e}", host.name()),
        )),
    }
}

fn resolve_noop_hook(host: &dyn Host, hook: Option<&str>, payload: &Value) -> Option<String> {
    hook.map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| {
            let obj = payload.as_object()?;
            host.hook_field_keys()
                .iter()
                .find_map(|key| obj.get(*key)?.as_str())
                .map(|s| s.trim().to_string())
        })
}

fn usage_error(host: &dyn Host, err: &str) -> Output {
    Output {
        stdout: String::new(),
        stderr: format!("aigit-agent: {}: {err}\n", host.name()),
        code: 2,
    }
}

fn with_stderr(mut out: Output, line: String) -> Output {
    out.stderr.insert_str(0, &format!("{line}\n"));
    out
}
