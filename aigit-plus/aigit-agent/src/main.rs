use aigit_agent::contract::{Output, Reply};
use aigit_agent::core::delivery::receipt::Receipt;
use aigit_agent::{core, decide, extension, hosts, usage};
use aigit_host_kit::before_tool_peek;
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
        let command = usage::help_target(args);
        line(usage::text(command));
        return;
    }
    match args.first().map(String::as_str) {
        Some("hook") => std::process::exit(hook(&args[1..])),
        Some("host") if args.get(1).is_some_and(|op| op == "hook") => {
            std::process::exit(extension::serve(&args[2..]));
        }
        Some("host") if args.get(1).is_some_and(|op| op == "setup") => {
            let response = extension::setup(std::io::stdin().lock(), &args[2..]);
            let success = response["ok"] == true;
            line(response);
            std::process::exit(i32::from(!success));
        }
        Some("hosts") => {
            let json_mode = leading_json || args[1..].iter().any(|a| a == "--json");
            if args[1..].iter().any(|a| a == "--emit-matchers") {
                if json_mode {
                    line(hosts::emit_matchers_json());
                } else {
                    line(hosts::emit_matchers_text());
                }
            } else {
                let names: Vec<&str> = hosts::all().map(|h| h.name()).collect();
                if json_mode {
                    line(json!({"ok": true, "hosts": names}));
                } else {
                    for name in names {
                        line(name);
                    }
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

fn write_output(out: Output, receipt: Option<Receipt>) -> i32 {
    let written = {
        let mut stdout = std::io::stdout().lock();
        stdout
            .write_all(out.stdout.as_bytes())
            .and_then(|()| stdout.flush())
    };
    let _ = std::io::stderr().write_all(out.stderr.as_bytes());
    if let Err(e) = written {
        eprintln!("aigit-agent: stdout: {e}");
        return 1;
    }
    if let Some(receipt) = receipt
        && let Err(e) = receipt.confirm()
    {
        eprintln!("aigit-agent: {e}");
    }
    out.code
}

/// Report diagnostics on stderr and return the host's normal no-op on errors.
/// Hook-name conflicts between CLI and payload fail with usage exit code 2.
fn hook(args: &[String]) -> i32 {
    let Some(host) = args.first().and_then(|name| hosts::by_name(name)) else {
        eprintln!("aigit-agent: unknown host");
        return 0;
    };
    let hook_name = args.get(1).map(String::as_str);
    let mut raw = Vec::new();
    let _ = std::io::stdin().lock().read_to_end(&mut raw);
    let side_channel = std::env::var_os("AIGIT_AGENT_LOG").is_some()
        || std::env::var_os("AIGIT_AGENT_REPLY").is_some();
    if !side_channel {
        match before_tool_peek::check(&*host, hook_name, &raw) {
            before_tool_peek::Peek::Skip(resolved) => {
                return write_output(
                    host.render_hook(None, Some(&resolved), &Reply::Nothing),
                    None,
                );
            }
            before_tool_peek::Peek::UsageError(e) => {
                eprintln!("aigit-agent: {}: {e}", host.name());
                return 2;
            }
            before_tool_peek::Peek::FullParse => {}
        }
    }
    let out = match serde_json::from_slice::<Value>(&raw) {
        Ok(payload) => {
            let noop_hook = hook_name
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .or_else(|| {
                    let obj = payload.as_object()?;
                    host.hook_field_keys()
                        .iter()
                        .find_map(|key| obj.get(*key)?.as_str())
                        .map(|s| s.trim().to_string())
                });
            match host.parse_owned(hook_name, payload) {
                Ok(Some(event)) => {
                    let (reply, receipt) = decide::decide(&*host, &event);
                    if let Some(body) = host.reply_body(&event, &reply) {
                        return write_output(Output::json(&body), receipt);
                    }
                    // A native no-op (including agy's nonempty JSON) carries no notes.
                    host.noop(Some(&event), Some(&event.hook_name))
                }
                Ok(None) => host.render_hook(None, noop_hook.as_deref(), &Reply::Nothing),
                Err(e) if e.starts_with(aigit_host_kit::fields::USAGE_ERR_PREFIX) => {
                    eprintln!("aigit-agent: {}: {e}", host.name());
                    return 2;
                }
                Err(e) => {
                    eprintln!("aigit-agent: {}: {e}", host.name());
                    host.render_hook(None, noop_hook.as_deref(), &Reply::Nothing)
                }
            }
        }
        Err(e) => {
            eprintln!("aigit-agent: cannot read JSON payload: {e}");
            host.render_hook(None, hook_name, &Reply::Nothing)
        }
    };
    write_output(out, None)
}
