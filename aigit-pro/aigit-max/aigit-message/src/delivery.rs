//! A directed message is delivered during sync. Manual inbox reads reuse the
//! same local receipt, even when the session has since changed directories.
mod receipts;
mod recovery;
mod report;
pub use report::{cached, describe};

use crate::{sessions, target::NEW_SESSION};
use aigit_max_kit::{AgentSession, Message, MessageState, split_address};
use aigit_plugin_kit::aigit::{
    SessionDelivery, SessionRoute, TellAction, TellOutcome, TellReq, TellTarget, send_tell,
};
use aigit_plugin_kit::tell::TellRecipient;
use aigit_plugin_kit::{Result, git::Git};
use receipts::Receipts;
use recovery::Recovery;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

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

pub fn deliver(
    git: &Git,
    start: &Path,
    messages: &[&Message],
    agent_filter: Option<&str>,
) -> Result<Vec<Value>> {
    if messages.is_empty() {
        return Ok(Vec::new());
    }
    let guard = receipts::try_lock(git)?;
    let mut saved = Receipts::read(git)?;
    let filter = agent_filter.map(split_address);
    let Some(_guard) = guard else {
        return Ok(messages
            .iter()
            .map(|message| json!({"id":message.id,"attempts":saved.attempts(&message.id, filter)}))
            .collect());
    };
    let dispatch_enabled = aigit_plugin_kit::card::dispatch_enabled(git)?;
    let mut live = None;
    let mut history = None;
    let mut results = Vec::new();
    for message in messages {
        if message.to_session.as_deref() == Some(NEW_SESSION) {
            let attempt = new_session(start, message, &mut saved, dispatch_enabled)?;
            results.push(json!({"id": message.id, "attempts": [attempt]}));
            continue;
        }
        let directed = message.target_session().is_some();
        let note = message.note().is_some();
        let mut attempts = saved.attempts(&message.id, filter);
        recover(start, message, &mut saved, &mut attempts)?;
        if attempts.is_empty()
            && directed
            && !note
            && dispatch_enabled
            && let Some((agent, session)) = message.to_agent.as_deref().map(split_address)
            && let Some(session) = session.or_else(|| message.target_session())
            && filter.is_none_or(|(host, id)| host == agent && id.is_none_or(|id| id == session))
        {
            if let Some(attempt) = steer_card(start, message, agent, session, &mut saved)? {
                attempts.push(attempt);
            }
        }
        if attempts.is_empty() || message.to_agent.is_none() {
            let mut targets = BTreeMap::new();
            for recipient in live.get_or_insert_with(|| sessions::live(start)).iter() {
                targets.insert(
                    (&recipient.agent, &recipient.session),
                    (recipient, None, Some(recipient.idle_since.is_none())),
                );
            }
            if directed && !note {
                for (recipient, delivery) in history
                    .get_or_insert_with(|| sessions::direct(start))
                    .iter()
                {
                    // Live status takes precedence over saved session history.
                    let target = targets
                        .entry((&recipient.agent, &recipient.session))
                        .or_insert((recipient, None, None));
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
                    && !note
                    && dispatch_enabled
                    && message.to_agent.is_none()
                    && let Some(attempt) = steer_card(start, message, agent, session, &mut saved)?
                {
                    attempts.push(attempt);
                    continue;
                }
                let delivery = if directed
                    && !note
                    && let Some(busy) = busy
                {
                    SessionDelivery::for_live(delivery, busy)
                } else {
                    delivery
                };
                attempts.push(dispatch(start, message, recipient, delivery, &mut saved)?);
            }
        }
        results.push(json!({"id": message.id, "attempts": attempts}));
    }
    if let Some(first) = messages.first() {
        report::publish(git, &first.to_machine, &results)?;
    }
    Ok(results)
}

fn recover(
    start: &Path,
    message: &Message,
    saved: &mut Receipts,
    attempts: &mut [Value],
) -> Result<()> {
    for receipt in attempts {
        let uncertain = receipt["outcome"]["status"] == "uncertain";
        if receipt["outcome"]["evidence"] == "session_record"
            || matches!(
                receipt["outcome"]["status"].as_str(),
                Some("dispatched" | "failed")
            )
        {
            continue;
        }
        match recovery::check(start, message, receipt) {
            Recovery::Delivered => {
                let agent = receipt["agent"].as_str().unwrap().to_owned();
                if uncertain {
                    receipt["outcome"]["status"] = json!("delivered");
                }
                receipt["outcome"]["confirmed"] = json!(true);
                receipt["outcome"]["evidence"] = json!("session_record");
                saved.record(&message.id, &agent, receipt)?;
            }
            Recovery::Retry(recipient) if uncertain => {
                // The addressed note waits for the next valid handoff, even
                // if a new turn starts as the retry is submitted.
                *receipt = dispatch(start, message, &recipient, None, saved)?;
            }
            Recovery::Wait | Recovery::Retry(_) => {}
        }
    }
    Ok(())
}

fn steer_card(
    start: &Path,
    message: &Message,
    agent: &str,
    session: &str,
    saved: &mut Receipts,
) -> Result<Option<Value>> {
    let address = format!("{agent}/{session}");
    let outcome = match aigit_plugin_kit::card::steer(
        start,
        &address,
        Some(&message.id),
        &format_message(message),
    ) {
        Ok(None) => return Ok(None),
        Ok(Some(reply)) => json!({"status":"dispatched","card":reply["card"]}),
        Err(error) => json!({"status":"failed","code":error.code,"message":error.message}),
    };
    let attempt =
        json!({"agent":agent,"session":session,"route":SessionRoute::Steer,"outcome":outcome});
    saved.record(&message.id, agent, &attempt)?;
    Ok(Some(attempt))
}

fn new_session(
    start: &Path,
    message: &Message,
    saved: &mut Receipts,
    dispatch_enabled: bool,
) -> Result<Value> {
    let Some(agent) = message
        .to_agent
        .as_deref()
        .filter(|id| !id.is_empty() && !id.contains('/'))
    else {
        return Ok(json!({"outcome":{"status":"failed","code":"invalid_target"}}));
    };
    if let Some(previous) = saved.get(&message.id, agent) {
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
        saved.record(&message.id, agent, &attempt)?;
    }
    Ok(attempt)
}

fn dispatch(
    start: &Path,
    message: &Message,
    recipient: &AgentSession,
    delivery: Option<SessionDelivery>,
    saved: &mut Receipts,
) -> Result<Value> {
    let AgentSession {
        agent,
        session,
        dir,
        ..
    } = recipient;
    let directed = message.target_session().is_some();
    let route = delivery.is_none().then_some(SessionRoute::Tell);
    let started_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_millis() as i64);
    let mut attempt = json!({
        "dir":dir, "agent":agent, "session":session, "outcome":{"status":"uncertain"},
        "started_ms":started_ms, "route":route,
    });
    if directed {
        saved.record(&message.id, agent, &attempt)?;
    }
    let text = format_message(message);
    if let Some(delivery) = delivery {
        let report = delivery.send(start, agent, session, &text);
        attempt["route"] = json!(report.route);
        attempt["outcome"] = json!(report.outcome);
        if report.outcome == aigit_plugin_kit::aigit::SessionOutcome::Failed {
            attempt["outcome"]["code"] = report.answer["error"].clone();
            attempt["outcome"]["message"] = report.answer["message"].clone();
        }
        attempt["answer"] = report.answer;
        if let Some(code) = report.steer_error {
            attempt["steer_error"] = Value::String(code);
        }
    } else {
        let key = format!("aigit-message:{}", message.id);
        let note = message.note();
        let paths = note
            .and_then(|value| value.get("paths"))
            .map(|value| serde_json::from_value::<Vec<String>>(value.clone()))
            .transpose()?
            .unwrap_or_default();
        let todo = note.is_none_or(|value| value["todo"] == true);
        let request = TellReq {
            target: TellTarget::LocalDir(dir),
            key: &key,
            action: TellAction::Say {
                to: TellRecipient::Id(session),
                text: &text,
                todo,
                paths: &paths,
                version: None,
                main: None,
            },
        };
        let result = send_tell(start, &request);
        attempt["outcome"] = tell_outcome(&result.outcome, &result.answer);
        attempt["answer"] = result.answer;
    }
    if directed {
        attempt["returned"] = json!(true);
        saved.record(&message.id, agent, &attempt)?;
    }
    Ok(attempt)
}

fn marker(message: &Message) -> String {
    format!("[aigit-message:{}]", message.id)
}

fn format_message(message: &Message) -> String {
    let sender = message.from_agent.as_deref().map_or_else(
        || message.from_machine.clone(),
        |agent| format!("{} / {agent}", message.from_machine),
    );
    let mut text = format!(
        "来自 {sender} 的跨机器消息：\n{}\n{}",
        marker(message),
        message.body
    );
    if crate::reply::address(message).is_some() {
        text.push_str(&format!(
            "\n\n要回复时运行 aigit message reply {} \"<内容>\"，会送回发件会话，不用另填地址。",
            message.id
        ));
    }
    text
}

fn tell_outcome(outcome: &TellOutcome, answer: &Value) -> Value {
    match outcome {
        TellOutcome::Delivered { confirmed } => json!({"status":"delivered","confirmed":confirmed}),
        TellOutcome::NoAgent => json!({"status":"no_agent"}),
        TellOutcome::NoPaths => json!({"status":"no_paths"}),
        TellOutcome::DirGone => json!({"status":"dir_gone"}),
        TellOutcome::DirRemote => json!({"status":"dir_remote"}),
        TellOutcome::DirUnknown => json!({"status":"dir_unknown"}),
        TellOutcome::Failed { .. }
            if answer["ok"] != false
                || matches!(answer["error"].as_str(), Some("uncertain" | "state")) =>
        {
            json!({"status":"uncertain"})
        }
        TellOutcome::Failed { code, message } => {
            json!({"status":"failed","code":code,"message":message})
        }
    }
}
