//! The core of aigit-agent: the same for every host. It records versions
//! after tool calls, asks for landing at the five landing moments, and
//! says to the agent, when it changes the files they hang on, what it has
//! to know about conflicts, main and landings, and what other plugins ask
//! it to say. It talks to aigit only through aigit's commands
//! and their JSON; host differences stay in `hosts/` and `contract.rs`.
//!
//! The design is in docs/plus/agent/README.md.

mod brought;
mod caught_up;
mod config;
mod conflict;
mod deliver;
mod events;
mod footprint;
mod hold;
mod hook;
mod look;
pub mod place;
mod premise;
mod readlog;
mod record;
mod run;
pub mod state;
mod status;
mod tell;
pub mod timing;
mod turn;
mod wake;
pub mod word;
mod words;

use aigit_plugin_kit::out::line;
use serde_json::Value;

pub use hook::decide;
pub use tell::TELL_USAGE;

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
        "hold" => return Some(hold::hold(rest)),
        "tell" => tell::tell(&cwd, rest).unwrap_or_else(|refused| refused),
        "install" => tell::install(&cwd, true),
        "uninstall" => tell::install(&cwd, false),
        "status" => {
            let value = status::status(&cwd, rest);
            if !json && value["ok"] == true {
                line(status::text(&value));
                return Some(0);
            }
            value
        }
        "wake-token" => {
            let value = wake::token_cmd(&cwd, rest);
            if !json && value["ok"] == true {
                line(value["token"].as_str().unwrap_or(""));
                return Some(0);
            }
            value
        }
        _ => return None,
    };
    Some(print(&value))
}

fn print(value: &Value) -> i32 {
    line(value);
    if value["ok"] == true { 0 } else { 1 }
}
