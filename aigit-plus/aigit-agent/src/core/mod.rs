//! The core of aigit-agent: the same for every host. It records versions
//! after tool calls, asks for landing at all six landing triggers, and
//! delivers notes to the agent when it touches the files they hang on.
//! It talks to aigit only through aigit's commands and their JSON; host
//! differences stay in `hosts/` and `contract.rs`.
//!
//! The design is in docs/plus/agent/README.md.

mod agents;
mod agents_seen;
pub mod alarms;
pub mod area;
mod caught_up;
mod caught_up_diff;
mod check_cmd;
mod compat;
mod config;
mod config_cache;
mod conflict;
mod deliver;
mod deliver_notes;
mod events;
mod events_targets;
mod footprint;
mod handover;
mod hold;
mod hold_events;
mod hook;
mod hook_after;
mod hook_before;
mod hook_land;
mod landing_request;
mod landing_state;
mod looklog;
pub mod note;
mod outcome;
pub mod peer;
mod peer_texts;
pub mod place;
mod place_find;
pub mod premise;
mod prune;
pub mod receipt;
mod record;
mod reverted;
mod run;
mod seen_store;
mod snapshot;
pub mod state;
mod status;
mod store;
mod tell;
mod texts;
pub mod timing;
mod turn;
mod turn_wait;
mod wake;
mod where_dir;

use aigit_plugin_kit::aigit::format_point_keys;
use aigit_plugin_kit::out::line;
use serde_json::Value;

pub use events::SUBSCRIBED_EVENTS;
pub use hook::{decide, decide_input};
pub use receipt::{Receipt, decide_external};
pub use tell::{NAME, REGISTER_POINTS, TELL_USAGE};
pub use wake::{may_wake_with, wake_dir_with, wake_with};

/// `aigit-agent <command> …` other than `hook`: the plugin's commands as
/// `aigit agent <command> …`, and `on-event` when aigit hands events over.
/// Accepts leading `--json` as passed by `aigit --json agent <command> …`.
/// `None` for a command that is not one of these.
pub fn command(args: &[String]) -> Option<i32> {
    let mut leading_json = false;
    let mut start = 0;
    while args.get(start).is_some_and(|a| a == "--json") {
        leading_json = true;
        start += 1;
    }
    command_with_json(&args[start..], leading_json)
}

pub fn command_with_json(args: &[String], leading_json: bool) -> Option<i32> {
    let name = args.first()?.as_str();
    let rest = &args[1..];
    let cwd = std::env::current_dir().unwrap_or_default();
    match name {
        "on-event" => Some(events::on_event()),
        "tell" => {
            let value = tell::tell(&cwd, rest).unwrap_or_else(|refused| refused);
            Some(print_json(&value))
        }
        "install" => {
            let json = leading_json || rest.iter().any(|a| a == "--json");
            let value = tell::install(&cwd, rest, true);
            Some(finish(&value, json, |_| {
                format!(
                    "aigit-agent：已登记到 {}",
                    format_point_keys(REGISTER_POINTS)
                )
            }))
        }
        "uninstall" => {
            let json = leading_json || rest.iter().any(|a| a == "--json");
            let value = tell::install(&cwd, rest, false);
            Some(finish(&value, json, |_| {
                format!(
                    "aigit-agent：已从 {} 撤掉登记",
                    format_point_keys(REGISTER_POINTS)
                )
            }))
        }
        "status" => {
            let json = leading_json || has_status_json(rest);
            let value = status::status(&cwd, rest);
            Some(finish(&value, json, status::text))
        }
        "wake-token" => {
            let json = leading_json || rest.iter().any(|a| a == "--json");
            let value = wake::token_cmd(&cwd, rest);
            Some(finish(&value, json, |v| {
                v["token"].as_str().unwrap_or("").to_string()
            }))
        }
        _ => None,
    }
}

fn has_status_json(args: &[String]) -> bool {
    let mut it = args.iter();
    while let Some(arg) = it.next() {
        if arg == "--path" {
            it.next();
        } else if arg == "--json" {
            return true;
        }
    }
    false
}

fn finish(value: &Value, json: bool, render: impl FnOnce(&Value) -> String) -> i32 {
    if json {
        return print_json(value);
    }
    if value["ok"] == true {
        line(render(value));
        0
    } else {
        let msg = value["message"].as_str().unwrap_or("操作失败");
        eprintln!("aigit-agent：{msg}");
        1
    }
}

fn print_json(value: &Value) -> i32 {
    line(value);
    if value["ok"] == true { 0 } else { 1 }
}
