use aigit_agent::{core, decide, hosts, usage};
use aigit_plugin_kit::out::line;
use std::io::Write;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    // Asked for help: say how to use it and do nothing else.
    if usage::asked(&args) {
        let command = args.first().map(String::as_str);
        line(usage::text(command));
        return;
    }
    match args.first().map(String::as_str) {
        Some("hook") => std::process::exit(hook(&args[1..])),
        Some("hosts") => {
            for host in hosts::all() {
                line(host.name());
            }
        }
        _ => match core::command(&args) {
            Some(code) => std::process::exit(code),
            None => {
                eprintln!("{}", usage::text(None));
                std::process::exit(2);
            }
        },
    }
}

/// Report diagnostics on stderr and return the host's normal no-op on errors.
fn hook(args: &[String]) -> i32 {
    let Some(host) = args.first().and_then(|name| hosts::by_name(name)) else {
        eprintln!("aigit-agent: unknown host");
        return 0;
    };
    let hook_name = args.get(1).map(String::as_str);
    let out = match serde_json::from_reader(std::io::stdin().lock()) {
        Ok(payload) => match host.parse(hook_name, &payload) {
            Ok(Some(event)) => host.render(&event, &decide::decide(&*host, &event)),
            Ok(None) => host.noop(hook_name, Some(&payload)),
            Err(e) => {
                eprintln!("aigit-agent: {}: {e}", host.name());
                host.noop(hook_name, Some(&payload))
            }
        },
        Err(e) => {
            eprintln!("aigit-agent: cannot read JSON payload: {e}");
            host.noop(hook_name, None)
        }
    };
    let _ = std::io::stdout().write_all(out.stdout.as_bytes());
    let _ = std::io::stderr().write_all(out.stderr.as_bytes());
    out.code
}
