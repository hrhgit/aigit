//! The core of aigit-agent: the same for every host. It records versions
//! after tool calls, asks for landing at all six landing triggers, and
//! delivers notes to the agent when it touches the files they hang on.
//! It talks to aigit only through aigit's commands and their JSON; host
//! differences stay in `hosts/` and `contract/`.
//!
//! The design is in docs/plus/agent/README.md.

mod agents;
mod agents_seen;
pub mod alarms;
pub mod area;
mod caught_up;
mod caught_up_diff;
mod check_cmd;
pub(crate) mod config;
pub(crate) mod config_cache;
mod conflict;
mod context;
pub mod delivery;
mod direct;
mod events;
mod events_targets;
mod footprint;
mod hold;
mod hook;
mod hook_after;
mod hook_before;
mod json_log;
mod landing;
mod looklog;
mod models;
mod origin;
pub mod peer;
mod peer_texts;
pub mod place;
mod place_find;
mod prune;
mod quota;
mod recent;
mod record;
mod repair;
mod reverted;
mod run;
mod seen_store;
mod session;
mod sessions;
mod snapshot;
mod start;
pub mod state;
mod status;
mod store;
mod tell;
mod test_queue;
mod texts;
mod turn;
mod turn_start;
mod turn_wait;
mod turns;
mod wake;
mod where_dir;
mod who;
mod whoami;

use aigit_plugin_kit::aigit::format_point_keys;
use aigit_plugin_kit::log;
use aigit_plugin_kit::out::line;
use serde_json::Value;

pub const TURNS_USAGE: &str = turns::USAGE;
pub const WHO_USAGE: &str = who::USAGE;
pub const START_USAGE: &str = start::USAGE;
pub const MODELS_USAGE: &str = models::USAGE;
pub use quota::{QUOTA_USAGE, STOP_REASON_USAGE};
pub const RECENT_USAGE: &str = recent::USAGE;

pub use context::CONTEXT_USAGE;
pub use events::SUBSCRIBED_EVENTS;
pub use tell::{NAME, REGISTER_POINTS, TELL_USAGE};
pub use wake::{may_wake_with, read_existing_token, wake_dir_with, wake_with};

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
        "_tick" => Some(events::tick(&cwd)),
        "_review-checks" => Some(match landing::review_pending(&cwd) {
            Ok(()) => 0,
            Err(e) => {
                aigit_plugin_kit::warn!("aigit-agent: {e}");
                1
            }
        }),
        "queue" | "steer" => Some(direct::command(name, rest, leading_json)),
        "note" | "tell" => {
            let value = tell::tell(&cwd, rest).unwrap_or_else(|refused| refused);
            Some(print_json(&value))
        }
        "context" => {
            let value = context::command(&cwd, rest);
            Some(print_json(&value))
        }
        "install" => {
            let json = leading_json || rest.iter().any(|a| a == "--json");
            let value = tell::install(&cwd, rest, true);
            Some(finish(&value, json, |value| {
                let mut text = format!(
                    "aigit-agent：已登记到 {}",
                    format_point_keys(REGISTER_POINTS)
                );
                for path in value["preserved"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                {
                    text.push_str(&format!("\n旧状态已移到 {path}，下次使用该目录时重新记录"));
                }
                text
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
        "settings" => {
            let json = leading_json || rest.iter().any(|a| a == "--json");
            let all = config::settings();
            let value = aigit_plugin_kit::settings::answer(&all);
            Some(finish(&value, json, |_| {
                aigit_plugin_kit::settings::text(&all)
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
        "whoami" => {
            let json = leading_json || rest.iter().any(|a| a == "--json");
            let value = whoami::command(&cwd, rest);
            Some(finish(&value, json, whoami::text))
        }
        "sessions" => {
            let json = leading_json || rest.iter().any(|a| a == "--json");
            let value = sessions::command(&cwd, rest);
            Some(finish(&value, json, sessions::text))
        }
        "recent" => {
            let json = leading_json || rest.iter().any(|a| a == "--json");
            let value = recent::command(&cwd, rest);
            Some(finish(&value, json, recent::text))
        }
        "quota" | "stop-reason" => {
            let json = leading_json || rest.iter().any(|a| a == "--json");
            let value = quota::command(&cwd, name, rest);
            Some(finish(&value, json, quota::text))
        }
        "models" => {
            let json = leading_json || rest.iter().any(|a| a == "--json");
            let value = models::command(&cwd, rest);
            Some(finish(&value, json, models::text))
        }
        "start" => Some(start::command(&cwd, rest, leading_json)),
        "turns" => {
            let json = leading_json || rest.iter().any(|a| a == "--json");
            let value = turns::command(&cwd, rest);
            Some(finish(&value, json, turns::text))
        }
        "who" => {
            let json = leading_json || rest.iter().any(|a| a == "--json");
            let value = who::command(&cwd, rest);
            Some(finish(&value, json, who::text))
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
    log_refused(value);
    if value["ok"] == true {
        line(render(value));
        0
    } else {
        let msg = value["message"].as_str().unwrap_or("操作失败");
        eprintln!("aigit-agent：{msg}");
        1
    }
}

/// These commands answer with JSON instead of `Global::fail`, so record here.
pub fn log_refused(value: &Value) {
    if value["ok"] != true {
        let text = value["message"].as_str().unwrap_or("操作失败");
        log::write(log::Level::Error, value["error"].as_str(), text, None);
    }
}

fn print_json(value: &Value) -> i32 {
    log_refused(value);
    line(value);
    if value["ok"] == true { 0 } else { 1 }
}
