//! A directed message is delivered during sync. Manual inbox reads reuse the
//! same local receipt, even when the session has since changed directories.
use crate::{sessions, store, target::NEW_SESSION};
use aigit_max_kit::{AgentSession, Message, MessageState, split_address};
use aigit_plugin_kit::aigit::{
    SessionDelivery, TellAction, TellOutcome, TellReq, TellTarget, send_tell,
};
use aigit_plugin_kit::tell::TellRecipient;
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
        Some("steered" | "hook_accepted" | "queued" | "delivered" | "uncertain" | "dispatched")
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
    let dispatch_enabled = aigit_plugin_kit::card::dispatch_enabled(git)?;
    let mut live = None;
    let mut history = None;
    let mut results = Vec::new();
    for message in messages {
        if message.to_session.as_deref() == Some(NEW_SESSION) {
            let attempt = new_session(git, start, message, &saved, dispatch_enabled)?;
            results.push(json!({"id": message.id, "attempts": [attempt]}));
            continue;
        }
        let mut attempts = Vec::new();
        let directed = message.target_session().is_some();
        if directed && let Some(previous) = saved.get(&message.id) {
            for (agent, receipt) in previous {
                if filter.is_none_or(|(host, _)| host == agent) {
                    attempts.push(receipt.clone());
                }
            }
        }
        if attempts.is_empty()
            && directed
            && dispatch_enabled
            && let Some((agent, session)) = message.to_agent.as_deref().map(split_address)
            && let Some(session) = session.or_else(|| message.target_session())
            && filter.is_none_or(|(host, id)| host == agent && id.is_none_or(|id| id == session))
        {
            let address = format!("{agent}/{session}");
            if let Some(card) = aigit_plugin_kit::card::follow_up(
                start,
                &address,
                &message.id,
                &format_message(message),
            )? {
                let attempt = json!({"agent":agent,"session":session,"outcome":{"status":"dispatched","card":card}});
                record(git, &message.id, agent, &attempt, false)?;
                attempts.push(attempt);
            }
        }
        if attempts.is_empty() || message.to_agent.is_none() {
            let mut targets = BTreeMap::new();
            for recipient in live.get_or_insert_with(|| sessions::live(start)).iter() {
                targets.insert(
                    (&recipient.agent, &recipient.session),
                    (recipient, None, recipient.idle_since.is_none()),
                );
            }
            if directed {
                for (recipient, delivery) in history
                    .get_or_insert_with(|| sessions::direct(start))
                    .iter()
                {
                    // History supplies capabilities. Only the live directory owns the hook.
                    let target = targets
                        .entry((&recipient.agent, &recipient.session))
                        .or_insert((recipient, None, false));
                    target.1 = Some(*delivery);
                }
            }
            for ((agent, session), (recipient, delivery, busy)) in targets {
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
                if directed
                    && dispatch_enabled
                    && message.to_agent.is_none()
                    && let Some(card) = aigit_plugin_kit::card::follow_up(
                        start,
                        &format!("{agent}/{session}"),
                        &message.id,
                        &format_message(message),
                    )?
                {
                    let attempt = json!({"agent":agent,"session":session,"outcome":{"status":"dispatched","card":card}});
                    record(git, &message.id, agent, &attempt, false)?;
                    attempts.push(attempt);
                    continue;
                }
                attempts.push(dispatch(git, start, message, recipient, delivery, busy)?);
            }
        }
        results.push(json!({"id": message.id, "attempts": attempts}));
    }
    Ok(results)
}

fn new_session(
    git: &Git,
    start: &Path,
    message: &Message,
    saved: &Receipts,
    dispatch_enabled: bool,
) -> Result<Value> {
    let Some(agent) = message
        .to_agent
        .as_deref()
        .filter(|id| !id.is_empty() && !id.contains('/'))
    else {
        return Ok(json!({"outcome":{"status":"failed","code":"invalid_target"}}));
    };
    if let Some(previous) = saved
        .get(&message.id)
        .and_then(|by_host| by_host.get(agent))
    {
        return Ok(previous.clone());
    }
    if !dispatch_enabled {
        return Ok(
            json!({"agent":agent,"outcome":{"status":"failed","code":"no_dispatcher",
            "message":"新会话需要在收件机运行 aigit dispatch install"}}),
        );
    }
    // 任务卡在写锁内按消息号去重，即使派工后回执丢失，重收也只会得到同一张卡。
    let result =
        aigit_plugin_kit::card::follow_up(start, agent, &message.id, &format_message(message));
    let outcome = match result {
        Ok(Some(card)) => json!({"status":"dispatched", "card":card}),
        Ok(None) => {
            json!({"status":"failed", "code":"unsupported", "message":"请更新收件机的任务卡和派工插件"})
        }
        Err(error) => json!({"status":"failed", "code":error.code, "message":error.message}),
    };
    let attempt = json!({"agent":agent,"outcome":outcome});
    if attempt["outcome"]["status"] == "dispatched" {
        record(git, &message.id, agent, &attempt, false)?;
    }
    Ok(attempt)
}

fn dispatch(
    git: &Git,
    start: &Path,
    message: &Message,
    recipient: &AgentSession,
    delivery: Option<SessionDelivery>,
    busy: bool,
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
    let key = format!("aigit-message:{}", message.id);
    let request = |to| TellReq {
        target: TellTarget::LocalDir(dir),
        key: &key,
        action: TellAction::Say {
            to,
            text: &text,
            todo: true,
            paths: &[],
            version: None,
            main: None,
        },
    };
    if let Some(delivery) = delivery {
        let hook = busy.then(|| {
            request(TellRecipient::NextTool {
                host: agent,
                session,
            })
        });
        let report = delivery.send_with_hook(start, agent, session, &text, hook.as_ref());
        attempt["outcome"] = json!(report.outcome);
        attempt["answer"] = report.answer;
        if let Some(code) = report.steer_error {
            attempt["steer_error"] = Value::String(code);
        }
    } else {
        let result = send_tell(start, &request(TellRecipient::Id(session)));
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
