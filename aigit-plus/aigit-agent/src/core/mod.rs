//! The core of aigit-agent: the same for every host. It records versions
//! after tool calls, asks for landing at the five landing moments, tells
//! the agent about conflicts and landings, and hands over what other
//! plugins ask it to say. It talks to aigit only through aigit's commands
//! and their JSON; host differences stay in `hosts/` and `contract.rs`.
//!
//! The design is in docs/plus/agent/README.md.

mod config;
mod conflict;
mod deliver;
mod events;
mod hook;
mod look;
pub mod place;
mod record;
mod run;
pub mod state;
mod status;
mod tell;
pub mod timing;
mod words;

use serde_json::Value;

pub use hook::decide;

/// `aigit-agent <command> …` other than `hook`: the plugin's commands as
/// `aigit agent <command> …`, and `on-event` when aigit hands events over.
/// `None` for a command that is not one of these.
pub fn command(args: &[String]) -> Option<i32> {
    let name = args.first()?.as_str();
    let rest = &args[1..];
    let cwd = std::env::current_dir().unwrap_or_default();
    let json = rest.iter().any(|a| a == "--json");
    let value = match name {
        "on-event" => return Some(events::on_event()),
        "tell" => tell::tell(rest),
        "install" => tell::install(&cwd, true),
        "uninstall" => tell::install(&cwd, false),
        "status" => {
            let value = status::status(&cwd);
            if !json && value["ok"] == true {
                println!("{}", status::text(&value));
                return Some(0);
            }
            value
        }
        _ => return None,
    };
    Some(print(&value))
}

fn print(value: &Value) -> i32 {
    println!("{value}");
    if value["ok"] == true { 0 } else { 1 }
}
