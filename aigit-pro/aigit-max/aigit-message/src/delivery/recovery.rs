//! A positive observation settles a lost receipt. Retrying also needs a
//! confirmed turn boundary and evidence that the original route is clear.
use crate::sessions;
use aigit_max_kit::{AgentSession, Message};
use aigit_plugin_kit::aigit::{self, SessionRoute};
use serde_json::Value;
use std::path::Path;

pub(super) enum Recovery {
    Delivered { interrupted: bool },
    Refused,
    Retry(AgentSession),
    Wait,
}

pub(super) fn check(start: &Path, message: &Message, receipt: &Value) -> Recovery {
    let (Some(agent), Some(session), Some(dir), Some(since)) = (
        receipt["agent"].as_str(),
        receipt["session"].as_str(),
        receipt["dir"].as_str(),
        receipt["started_ms"].as_i64(),
    ) else {
        // Receipts written before the message number was included in the text
        // cannot be checked by absence.
        return Recovery::Wait;
    };
    let key = format!("aigit-message:{}", message.id);
    let idle = || sessions::retry_target(start, agent, session, dir, &key, since);
    // A native command could outlive a killed receiver. A tell can be repeated
    // in the original directory because its key identifies the same note.
    let route = receipt["route"].as_str();
    let ready = if receipt["outcome"]["status"] == "uncertain"
        && (route == Some(SessionRoute::Tell.as_str()) || receipt["returned"] == true)
    {
        idle()
    } else {
        None
    };
    let address = format!("{agent}/{session}");
    let Some((true, reply)) = aigit::json(
        start,
        &["agent", "messages", "--to", &address, "--all", "--json"],
    ) else {
        return Recovery::Wait;
    };
    let Some(items) = reply["messages"].as_array() else {
        return Recovery::Wait;
    };
    let Some(item) = items.iter().rev().find(|m| {
        m["to"] == address
            && m["key"] == key
            && m["from"] == "message"
            && m["at"].as_i64().is_some_and(|at| at >= since)
    }) else {
        return Recovery::Wait;
    };
    match item["state"].as_str() {
        Some("delivered") => Recovery::Delivered {
            interrupted: item["via"] == "interrupt",
        },
        Some("dropped") if item["reason"] == "no_interrupt" => Recovery::Refused,
        Some("dropped")
            if let Some(target) = ready
                && idle().as_ref() == Some(&target) =>
        {
            Recovery::Retry(target)
        }
        _ => Recovery::Wait,
    }
}
