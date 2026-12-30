use aigit_agent::{core, extension, hosts, usage};
use aigit_plugin_kit::out::line;
use serde_json::json;

fn main() {
    aigit_plugin_kit::git::enable_git_lib();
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
        Some("hook") => {
            eprintln!("{}", usage::text(Some("hook")));
            std::process::exit(2);
        }
        Some("host") if args.get(1).is_some_and(|op| op == "hook") => {
            std::process::exit(extension::serve(&args[2..]));
        }
        Some("host") if args.get(1).is_some_and(|op| op == "setup") => {
            let response = extension::setup(std::io::stdin().lock(), &args[2..]);
            let success = response["ok"] == true;
            core::log_refused(&response);
            line(response);
            std::process::exit(i32::from(!success));
        }
        Some("host") if matches!(args.get(1).map(String::as_str), Some("queue" | "steer")) => {
            let input = std::io::stdin().lock();
            let response = if args[1] == "steer" {
                extension::steer(input)
            } else {
                extension::queue(input)
            };
            let success = response["ok"] == true;
            core::log_refused(&response);
            line(response);
            std::process::exit(i32::from(!success));
        }
        Some("hosts") => {
            let json_mode = leading_json || args[1..].iter().any(|a| a == "--json");
            if args[1..].iter().any(|a| a == "--emit-matchers") {
                let result = if json_mode {
                    hosts::emit_matchers_json().map(line)
                } else {
                    hosts::emit_matchers_text().map(line)
                };
                if let Err(error) = result {
                    aigit_plugin_kit::warn!("aigit-agent: {error}");
                    std::process::exit(1);
                }
            } else {
                let names = hosts::names();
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
