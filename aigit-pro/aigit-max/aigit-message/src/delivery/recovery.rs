//! A positive observation settles a lost receipt. Retrying also needs a
//! confirmed turn boundary and evidence that the original route is clear.
use super::marker;
use crate::sessions;
use aigit_max_kit::{AgentSession, Message};
use aigit_plugin_kit::aigit::{self, SessionRoute};
use serde_json::Value;
use std::path::Path;

pub(super) enum Recovery {
    Delivered,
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
    let idle = || sessions::retry_target(start, agent, session, dir, &key, since / 1000);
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
    let mark = marker(message);
    let after = since.to_string();
    let mut args = vec![
        "agent", "recent", agent, session, "--find", &mark, "--after", &after, "--json",
    ];
    if let Some(route) = route {
        args.extend(["--route", route]);
    }
    if route == Some(SessionRoute::Steer.as_str())
        && let Some(turn) = receipt["answer"]["turn"]
            .as_str()
            .filter(|id| !id.trim().is_empty())
    {
        args.extend(["--turn", turn]);
    }
    let Some((true, reply)) = aigit::json(start, &args) else {
        return Recovery::Wait;
    };
    if reply["ok"] != true || reply["agent"] != agent || reply["session"] != session {
        return Recovery::Wait;
    }
    match reply["marker_match"].as_str() {
        Some("found") => Recovery::Delivered,
        Some("missing")
            if let Some(target) = ready
                && idle().as_ref() == Some(&target) =>
        {
            Recovery::Retry(target)
        }
        _ => Recovery::Wait,
    }
}
