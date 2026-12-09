use aigit_agent::{core, decide, hosts, usage};
use aigit_plugin_kit::out::line;
use serde_json::{Value, json};
use std::io::{Read, Write};

fn main() {
    aigit_plugin_kit::version::handle(env!("CARGO_PKG_NAME"), env!("CARGO_PKG_VERSION"));
    let raw_args: Vec<String> = std::env::args().skip(1).collect();
    let mut leading_json = false;
    let mut start = 0;
    while raw_args.get(start).is_some_and(|a| a == "--json") {
        leading_json = true;
        start += 1;
    }
    let args = &raw_args[start..];
    // Asked for help: say how to use it and do nothing else.
    if usage::asked(args) {
        let command = args.first().map(String::as_str);
        line(usage::text(command));
        return;
    }
    match args.first().map(String::as_str) {
        Some("hook") => std::process::exit(hook(&args[1..])),
        Some("hosts") => {
            let names: Vec<&str> = hosts::all().iter().map(|h| h.name()).collect();
            if leading_json || args[1..].iter().any(|a| a == "--json") {
                line(json!({"ok": true, "hosts": names}));
            } else {
                for name in names {
                    line(name);
                }
            }
        }
        _ => match core::command_with_json(args, leading_json) {
            Some(code) => std::process::exit(code),
            None => {
                let text = usage::text(None);
                if leading_json {
                    line(json!({"ok": false, "error": "usage", "message": text, "data": null}));
                } else {
                    eprintln!("{text}");
                }
                std::process::exit(2);
            }
        },
    }
}

/// Whether this hook is a guaranteed no-op `BeforeTool` call that can bypass
/// `host.parse()` and subagent lineage disk reads when no test override is set.
fn is_before_tool(hook_name: Option<&str>, payload: Option<&Value>) -> bool {
    let name = hook_name
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            let obj = payload?.as_object()?;
            ["hookEventName", "hook_event_name", "hook", "event"]
                .iter()
                .find_map(|key| obj.get(*key)?.as_str())
                .map(str::trim)
        });
    matches!(
        name,
        Some("PreToolUse" | "before-tool" | "tools/pre-execute")
    )
}

/// Fast byte-level scan on raw `BeforeTool` stdin using the host adapter's own
/// needle table: ordinary single-file/read-only tool calls match none of the
/// host's needles and short-circuit without JSON parsing, directory locks, or
/// subprocesses (M-05).
fn may_need_before_tool(host: &dyn aigit_agent::contract::Host, raw: &[u8]) -> bool {
    host.before_tool_needles()
        .iter()
        .any(|needle| raw.windows(needle.len()).any(|w| w == *needle))
}

/// Report diagnostics on stderr and return the host's normal no-op on errors.
fn hook(args: &[String]) -> i32 {
    let Some(host) = args.first().and_then(|name| hosts::by_name(name)) else {
        eprintln!("aigit-agent: unknown host");
        return 0;
    };
    let hook_name = args.get(1).map(String::as_str);
    let override_active = std::env::var_os("AIGIT_AGENT_LOG").is_some()
        || std::env::var_os("AIGIT_AGENT_REPLY").is_some();
    let mut raw = Vec::new();
    let _ = std::io::stdin().lock().read_to_end(&mut raw);
    if !override_active && is_before_tool(hook_name, None) && !may_need_before_tool(&*host, &raw) {
        let out = host.noop(hook_name, None);
        let _ = std::io::stdout().write_all(out.stdout.as_bytes());
        let _ = std::io::stderr().write_all(out.stderr.as_bytes());
        return out.code;
    }
    let out = match serde_json::from_slice::<Value>(&raw) {
        Ok(payload)
            if !override_active
                && is_before_tool(hook_name, Some(&payload))
                && !may_need_before_tool(&*host, &raw) =>
        {
            host.noop(hook_name, Some(&payload))
        }
        Ok(payload) => {
            let fallback_hook = hook_name
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .is_none()
                .then(|| {
                    let obj = payload.as_object()?;
                    ["hookEventName", "hook_event_name", "hook", "event"]
                        .iter()
                        .find_map(|key| obj.get(*key)?.as_str())
                        .map(|s| s.trim().to_string())
                })
                .flatten();
            let parsed = if override_active {
                host.parse(hook_name, &payload)
            } else {
                host.parse_owned(hook_name, payload)
            };
            let noop_name = hook_name.or(fallback_hook.as_deref());
            match parsed {
                Ok(Some(event)) => host.render(&event, &decide::decide(&*host, &event)),
                Ok(None) => host.noop(noop_name, None),
                Err(e) => {
                    eprintln!("aigit-agent: {}: {e}", host.name());
                    host.noop(noop_name, None)
                }
            }
        }
        Err(e) => {
            eprintln!("aigit-agent: cannot read JSON payload: {e}");
            host.noop(hook_name, None)
        }
    };
    let _ = std::io::stdout().write_all(out.stdout.as_bytes());
    let _ = std::io::stderr().write_all(out.stderr.as_bytes());
    out.code
}
