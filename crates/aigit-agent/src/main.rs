use aigit_agent::{decide, hosts};
use std::io::{Read, Write};

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("hook") => std::process::exit(hook(&args[1..])),
        Some("hosts") => {
            for host in hosts::all() {
                println!("{}", host.name());
            }
        }
        _ => {
            eprintln!("usage: aigit-agent hook <host> [<hook>] | aigit-agent hosts");
            std::process::exit(2);
        }
    }
}

/// A hook must never get in the agent's way: on any problem it says nothing,
/// exits 0, and leaves the reason on stderr.
fn hook(args: &[String]) -> i32 {
    let Some(host) = args.first().and_then(|name| hosts::by_name(name)) else {
        eprintln!("aigit-agent: unknown host");
        return 0;
    };
    let mut input = String::new();
    if let Err(e) = std::io::stdin().read_to_string(&mut input) {
        eprintln!("aigit-agent: cannot read the payload: {e}");
        return 0;
    }
    let payload: serde_json::Value = match serde_json::from_str(&input) {
        Ok(value) => value,
        Err(e) => {
            eprintln!("aigit-agent: the payload is not JSON: {e}");
            return 0;
        }
    };
    let event = match host.parse(args.get(1).map(String::as_str), &payload) {
        Ok(Some(event)) => event,
        Ok(None) => return 0,
        Err(e) => {
            eprintln!("aigit-agent: {}: {e}", host.name());
            return 0;
        }
    };
    let reply = decide::decide(&*host, &event);
    let out = host.render(&event, &reply);
    let _ = std::io::stdout().write_all(out.stdout.as_bytes());
    let _ = std::io::stderr().write_all(out.stderr.as_bytes());
    out.code
}
