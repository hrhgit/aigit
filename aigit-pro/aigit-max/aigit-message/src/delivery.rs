//! A directed message is delivered during sync. Manual inbox reads reuse the
//! same local receipt, even when the session has since changed directories.
use crate::{sessions, store};
use aigit_max_kit::{AgentSession, Message, MessageState, split_address};
use aigit_plugin_kit::aigit::{self, TellAction, TellOutcome, TellReq, TellTarget, send_tell};
use aigit_plugin_kit::{Error, Result, fsutil, git::Git};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::Path;

pub fn automatic(
    git: &Git,
    start: &Path,
    state: &MessageState,
    machine: &str,
) -> Result<Vec<Value>> {
    let mut messages = state.inbox(machine, None);
    messages.retain(|message| message.target_session().is_some());
    messages.sort_by_key(|message| message.clock);
    deliver(git, start, &messages, None)
}

// One local receipt per message and recipient. These never enter shared facts.
type Receipts = BTreeMap<String, BTreeMap<String, Value>>;

fn receipts(git: &Git) -> Result<Receipts> {
    let path = git.data_dir.join("message/deliveries.json");
    match std::fs::read(path) {
        Ok(bytes) => Ok(serde_json::from_slice(&bytes)?),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Receipts::new()),
        Err(e) => Err(Error::new("io", e.to_string())),
    }
}

fn record(git: &Git, id: &str, agent: &str, attempt: &Value, claim: bool) -> Result<Option<Value>> {
    let _lock = store::lock(git)?;
    let mut all = receipts(git)?;
    let recipients = all.entry(id.into()).or_default();
    if claim && let Some(previous) = recipients.get(agent) {
        return Ok(Some(previous.clone()));
    }
    if matches!(
        attempt["outcome"]["status"].as_str(),
        Some("steered" | "delivered" | "uncertain")
    ) {
        recipients.insert(agent.to_owned(), attempt.clone());
    } else {
        recipients.remove(agent);
    }
    let path = git.data_dir.join("message/deliveries.json");
    fsutil::write_atomic(&path, &serde_json::to_vec(&all)?, true, true)
        .map_err(|e| Error::new("io", e.to_string()))?;
    Ok(None)
}

pub fn deliver(
    git: &Git,
    start: &Path,
    messages: &[&Message],
    agent_filter: Option<&str>,
) -> Result<Vec<Value>> {
    if messages.is_empty() {
        return Ok(Vec::new());
    }
    let saved = receipts(git)?;
    let filter = agent_filter.map(split_address);
    let mut live = None;
    let mut history = None;
    let mut results = Vec::new();
    for message in messages {
        let mut attempts = Vec::new();
        let directed = message.target_session().is_some();
        if directed && let Some(previous) = saved.get(&message.id) {
            for (agent, receipt) in previous {
                if filter.is_none_or(|(host, _)| host == agent) {
                    attempts.push(receipt.clone());
                }
            }
        }
        if attempts.is_empty() || message.to_agent.is_none() {
            let mut targets = BTreeMap::new();
            for recipient in live.get_or_insert_with(|| sessions::live(start)).iter() {
                targets.insert((&recipient.agent, &recipient.session), (recipient, false));
            }
            if directed {
                for recipient in history
                    .get_or_insert_with(|| sessions::steerable(start))
                    .iter()
                {
                    targets.insert((&recipient.agent, &recipient.session), (recipient, true));
                }
            }
            for ((agent, session), (recipient, steer)) in targets {
                if !message.matches(agent, Some(session))
                    || filter.is_some_and(|(host, id)| {
                        host != agent || id.is_some_and(|id| id != session)
                    })
                    || attempts
                        .iter()
                        .any(|a| a["agent"] == *agent && a["session"] == *session)
                {
                    continue;
                }
                attempts.push(dispatch(git, start, message, recipient, steer)?);
            }
        }
        results.push(json!({"id": message.id, "attempts": attempts}));
    }
    Ok(results)
}

fn dispatch(
    git: &Git,
    start: &Path,
    message: &Message,
    recipient: &AgentSession,
    steer: bool,
) -> Result<Value> {
    let AgentSession {
        agent,
        session,
        dir,
        ..
    } = recipient;
    let directed = message.target_session().is_some();
    let mut attempt =
        json!({"dir":dir, "agent":agent, "session":session, "outcome":{"status":"uncertain"}});
    // Reserve before calling the host. A concurrent inbox read or a lost reply
    // must not send the same message twice. Release the lock during host I/O.
    if directed && let Some(existing) = record(git, &message.id, agent, &attempt, true)? {
        return Ok(existing);
    }
    let text = format_message(message);
    if steer {
        let input = json!({"version":1,"id":agent,"session":session,"text":text});
        let response = aigit::run(
            start,
            &["agent", "host", "steer", "--json"],
            Some(&serde_json::to_vec(&input)?),
        );
        let answer: Value = response
            .and_then(|out| serde_json::from_slice(&out.stdout).ok())
            .unwrap_or(Value::Null);
        let status = if answer["ok"] == true && answer["steered"] == true {
            "steered"
        } else if answer["ok"] == false && answer["error"] != "uncertain" {
            "failed"
        } else {
            "uncertain"
        };
        attempt["outcome"] = json!({"status":status});
        attempt["answer"] = answer;
    } else {
        let request = TellReq {
            target: if directed {
                TellTarget::LocalSession { dir, session }
            } else {
                TellTarget::LocalDir(dir)
            },
            key: &format!("aigit-message:{}", message.id),
            action: TellAction::Say {
                text: &text,
                todo: true,
                paths: &[],
                version: None,
                main: None,
            },
        };
        let result = send_tell(start, &request);
        attempt["outcome"] = tell_outcome(&result.outcome);
        attempt["answer"] = result.answer;
    }
    if directed {
        record(git, &message.id, agent, &attempt, false)?;
    }
    Ok(attempt)
}

fn format_message(message: &aigit_max_kit::Message) -> String {
    let sender = message.from_agent.as_deref().map_or_else(
        || message.from_machine.clone(),
        |agent| format!("{} / {agent}", message.from_machine),
    );
    format!("来自 {sender} 的跨机器消息：{}", message.body)
}

fn tell_outcome(outcome: &TellOutcome) -> Value {
    match outcome {
        TellOutcome::Delivered { confirmed } => json!({"status":"delivered","confirmed":confirmed}),
        TellOutcome::NoAgent => json!({"status":"no_agent"}),
        TellOutcome::NoPaths => json!({"status":"no_paths"}),
        TellOutcome::DirGone => json!({"status":"dir_gone"}),
        TellOutcome::DirRemote => json!({"status":"dir_remote"}),
        TellOutcome::DirUnknown => json!({"status":"dir_unknown"}),
        TellOutcome::Failed { code, message } => {
            json!({"status":"failed","code":code,"message":message})
        }
    }
}
