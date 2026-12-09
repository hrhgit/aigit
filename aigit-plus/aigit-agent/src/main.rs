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

/// Single-pass, zero-allocation structural JSON scanner for `BeforeTool` stdin
/// using the host adapter's [`ToolHoldSpec`] (L-12).
///
/// Ordinary single-file / read-only calls (`Write` with a 200 KB `"content"`
/// containing literal `"Bash"` or `"run_in_background": true`) skip string
/// values completely and short-circuit without JSON deserialization, directory
/// locks, or subprocesses. Any escaped relevant key/value or malformed JSON
/// conservatively returns `true` so full `serde_json` parsing handles it with
/// zero false negatives.
fn may_need_before_tool(host: &dyn aigit_agent::contract::Host, raw: &[u8]) -> bool {
    before_tool_scan::may_need(host.before_tool_spec(), raw)
}

mod before_tool_scan {
    use aigit_agent::contract::ToolHoldSpec;

    const MAX_DEPTH: usize = 64;

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Scan {
        Skip,
        Matched,
        Fallback,
    }

    pub(super) fn may_need(spec: ToolHoldSpec, raw: &[u8]) -> bool {
        let mut i = 0;
        skip_ws(raw, &mut i);
        match scan_root(raw, &mut i, spec) {
            Scan::Skip => {
                skip_ws(raw, &mut i);
                i != raw.len()
            }
            Scan::Matched | Scan::Fallback => true,
        }
    }

    fn scan_root(raw: &[u8], i: &mut usize, spec: ToolHoldSpec) -> Scan {
        if raw.get(*i) != Some(&b'{') {
            return Scan::Fallback;
        }
        *i += 1;
        skip_ws(raw, i);
        if raw.get(*i) == Some(&b'}') {
            *i += 1;
            return Scan::Skip;
        }
        loop {
            let Some((ks, ke, k_esc)) = scan_string(raw, i) else {
                return Scan::Fallback;
            };
            if k_esc {
                return Scan::Fallback;
            }
            skip_ws(raw, i);
            if raw.get(*i) != Some(&b':') {
                return Scan::Fallback;
            }
            *i += 1;
            skip_ws(raw, i);
            let key = &raw[ks..ke];
            let res = match key {
                b"tool_name" | b"name" => match_tool_name(raw, i, spec),
                b"toolCall" => match raw.get(*i) {
                    Some(b'{') => scan_tool_call(raw, i, spec),
                    _ => Scan::Fallback,
                },
                b"tool_input" | b"arguments" => match raw.get(*i) {
                    Some(b'{') => scan_bg_args(raw, i, spec),
                    Some(b'n' | b'"') => skip_or_fallback(raw, i, 1),
                    _ => Scan::Fallback,
                },
                _ => skip_or_fallback(raw, i, 1),
            };
            if res != Scan::Skip {
                return res;
            }
            if !next_entry(raw, i) {
                return if raw.get(*i) == Some(&b'}') {
                    *i += 1;
                    Scan::Skip
                } else {
                    Scan::Fallback
                };
            }
        }
    }

    fn scan_tool_call(raw: &[u8], i: &mut usize, spec: ToolHoldSpec) -> Scan {
        *i += 1; // '{'
        skip_ws(raw, i);
        if raw.get(*i) == Some(&b'}') {
            *i += 1;
            return Scan::Skip;
        }
        loop {
            let Some((ks, ke, k_esc)) = scan_string(raw, i) else {
                return Scan::Fallback;
            };
            if k_esc {
                return Scan::Fallback;
            }
            skip_ws(raw, i);
            if raw.get(*i) != Some(&b':') {
                return Scan::Fallback;
            }
            *i += 1;
            skip_ws(raw, i);
            let res = match &raw[ks..ke] {
                b"name" => match_tool_name(raw, i, spec),
                b"args" => match raw.get(*i) {
                    Some(b'{') => scan_bg_args(raw, i, spec),
                    Some(b'n') => skip_or_fallback(raw, i, 2),
                    _ => Scan::Fallback,
                },
                _ => skip_or_fallback(raw, i, 2),
            };
            if res != Scan::Skip {
                return res;
            }
            if !next_entry(raw, i) {
                return if raw.get(*i) == Some(&b'}') {
                    *i += 1;
                    Scan::Skip
                } else {
                    Scan::Fallback
                };
            }
        }
    }

    fn scan_bg_args(raw: &[u8], i: &mut usize, spec: ToolHoldSpec) -> Scan {
        *i += 1; // '{'
        skip_ws(raw, i);
        if raw.get(*i) == Some(&b'}') {
            *i += 1;
            return Scan::Skip;
        }
        loop {
            let Some((ks, ke, k_esc)) = scan_string(raw, i) else {
                return Scan::Fallback;
            };
            if k_esc {
                return Scan::Fallback;
            }
            skip_ws(raw, i);
            if raw.get(*i) != Some(&b':') {
                return Scan::Fallback;
            }
            *i += 1;
            skip_ws(raw, i);
            let key = &raw[ks..ke];
            let is_bg_key = spec
                .background_bool_keys
                .iter()
                .any(|bk| bk.as_bytes() == key);
            if is_bg_key && raw[*i..].starts_with(b"true") {
                return Scan::Matched;
            }
            if skip_value(raw, i, 3).is_none() {
                return Scan::Fallback;
            }
            if !next_entry(raw, i) {
                return if raw.get(*i) == Some(&b'}') {
                    *i += 1;
                    Scan::Skip
                } else {
                    Scan::Fallback
                };
            }
        }
    }

    fn match_tool_name(raw: &[u8], i: &mut usize, spec: ToolHoldSpec) -> Scan {
        let Some((vs, ve, v_esc)) = scan_string(raw, i) else {
            return Scan::Fallback;
        };
        if v_esc {
            return Scan::Fallback;
        }
        let Ok(name) = std::str::from_utf8(&raw[vs..ve]) else {
            return Scan::Fallback;
        };
        if spec.matches_tool_name(name.trim()) {
            Scan::Matched
        } else {
            Scan::Skip
        }
    }

    fn next_entry(raw: &[u8], i: &mut usize) -> bool {
        skip_ws(raw, i);
        if raw.get(*i) == Some(&b',') {
            *i += 1;
            skip_ws(raw, i);
            true
        } else {
            false
        }
    }

    fn skip_or_fallback(raw: &[u8], i: &mut usize, depth: usize) -> Scan {
        if skip_value(raw, i, depth).is_some() {
            Scan::Skip
        } else {
            Scan::Fallback
        }
    }

    fn skip_ws(raw: &[u8], i: &mut usize) {
        while let Some(&b) = raw.get(*i) {
            if matches!(b, b' ' | b'\t' | b'\r' | b'\n') {
                *i += 1;
            } else {
                break;
            }
        }
    }

    fn scan_string(raw: &[u8], i: &mut usize) -> Option<(usize, usize, bool)> {
        if raw.get(*i) != Some(&b'"') {
            return None;
        }
        *i += 1;
        let start = *i;
        let mut escaped = false;
        while *i < raw.len() {
            let b = raw[*i];
            if b == b'"' {
                let end = *i;
                *i += 1;
                return Some((start, end, escaped));
            }
            if b == b'\\' {
                escaped = true;
                *i += 2;
                if *i > raw.len() {
                    return None;
                }
                continue;
            }
            if b < 0x20 {
                return None;
            }
            *i += 1;
        }
        None
    }

    fn skip_value(raw: &[u8], i: &mut usize, depth: usize) -> Option<()> {
        if depth > MAX_DEPTH {
            return None;
        }
        match *raw.get(*i)? {
            b'"' => {
                scan_string(raw, i)?;
                Some(())
            }
            b'{' => {
                *i += 1;
                skip_ws(raw, i);
                if raw.get(*i) == Some(&b'}') {
                    *i += 1;
                    return Some(());
                }
                loop {
                    scan_string(raw, i)?;
                    skip_ws(raw, i);
                    if raw.get(*i) != Some(&b':') {
                        return None;
                    }
                    *i += 1;
                    skip_ws(raw, i);
                    skip_value(raw, i, depth + 1)?;
                    if !next_entry(raw, i) {
                        if raw.get(*i) == Some(&b'}') {
                            *i += 1;
                            return Some(());
                        }
                        return None;
                    }
                }
            }
            b'[' => {
                *i += 1;
                skip_ws(raw, i);
                if raw.get(*i) == Some(&b']') {
                    *i += 1;
                    return Some(());
                }
                loop {
                    skip_value(raw, i, depth + 1)?;
                    if !next_entry(raw, i) {
                        if raw.get(*i) == Some(&b']') {
                            *i += 1;
                            return Some(());
                        }
                        return None;
                    }
                }
            }
            b't' if raw[*i..].starts_with(b"true") => {
                *i += 4;
                Some(())
            }
            b'f' if raw[*i..].starts_with(b"false") => {
                *i += 5;
                Some(())
            }
            b'n' if raw[*i..].starts_with(b"null") => {
                *i += 4;
                Some(())
            }
            b'-' | b'0'..=b'9' => {
                *i += 1;
                while let Some(&b) = raw.get(*i) {
                    if matches!(b, b'0'..=b'9' | b'.' | b'e' | b'E' | b'+' | b'-') {
                        *i += 1;
                    } else {
                        break;
                    }
                }
                Some(())
            }
            _ => None,
        }
    }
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

#[cfg(test)]
mod tests {
    use super::may_need_before_tool;
    use aigit_agent::hosts;

    #[test]
    fn fast_scan_skips_string_literals_and_matches_structural_keys() {
        let claude = hosts::by_name("claude").unwrap();
        let big = format!(
            r#"{{"tool_input":{{"file_path":"a.rs","content":"{} \"Bash\" \"run_in_background\": true"}},"tool_name":"Write"}}"#,
            "x".repeat(64 * 1024)
        );
        assert!(!may_need_before_tool(&*claude, big.as_bytes()));
        assert!(!may_need_before_tool(
            &*claude,
            br#"{"tool_name":"Write","tool_input":{"name":"Bash","run_in_background":false}}"#
        ));
        assert!(may_need_before_tool(
            &*claude,
            br#"{"tool_input":{"command":"ls"},"tool_name":"Bash"}"#
        ));
        assert!(may_need_before_tool(
            &*claude,
            br#"{"tool_name":"Agent","tool_input":{"run_in_background":true}}"#
        ));
        // Escaped key or value conservatively falls back to full JSON parse.
        assert!(may_need_before_tool(
            &*claude,
            br#"{"tool_\u006eame":"Write","tool_input":{}}"#
        ));
        assert!(may_need_before_tool(
            &*claude,
            br#"{"tool_name":"Ba\u0073h","tool_input":{}}"#
        ));
        assert!(may_need_before_tool(&*claude, br#"{broken json"#));

        let agy = hosts::by_name("agy").unwrap();
        assert!(!may_need_before_tool(
            &*agy,
            br#"{"toolCall":{"name":"write_to_file","args":{"CodeContent":"run_command IsDaemon: true"}}}"#
        ));
        assert!(may_need_before_tool(
            &*agy,
            br#"{"toolCall":{"name":"run_command","args":{"CommandLine":"ls"}}}"#
        ));
        assert!(may_need_before_tool(
            &*agy,
            br#"{"toolCall":{"name":"custom","args":{"IsDaemon":true}}}"#
        ));

        let dsh = hosts::by_name("dsh").unwrap();
        assert!(!may_need_before_tool(
            &*dsh,
            br#"{"tool_name":"subagent","tool_input":{"prompt":"hi"}}"#
        ));
        assert!(may_need_before_tool(
            &*dsh,
            br#"{"tool_name":"subagent","tool_input":{"run_in_background":true}}"#
        ));
    }
}
