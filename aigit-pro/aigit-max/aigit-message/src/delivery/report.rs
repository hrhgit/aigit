//! 只由收件机写回投递结果。投递锁内合并，未确认的记录不会覆盖后续确认。
use super::Receipts;
use crate::store;
use aigit_max_kit::{Message, MessageState, split_address};
use aigit_plugin_kit::{Result, git::Git, now};
use serde_json::{Value, json};

pub(super) fn publish(git: &Git, machine: &str, results: &[Value]) -> Result<()> {
    let state = store::read(git)?;
    let previous = state.entries("deliveries", machine);
    let mut changes = Vec::new();
    for result in results {
        let Some(id) = result["id"].as_str() else {
            continue;
        };
        let Some(message) = state.messages.get(id) else {
            continue;
        };
        if message.to_machine != machine || message.target_session().is_none() {
            continue;
        }
        let mut attempts = previous
            .and_then(|entries| entries.get(id))
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        for attempt in result["attempts"].as_array().into_iter().flatten() {
            attempts.retain(|other| {
                other["agent"] != attempt["agent"] || other["session"] != attempt["session"]
            });
            attempts.push(attempt.clone());
        }
        if attempts.is_empty() {
            continue;
        }
        let attempts = Value::Array(attempts);
        if previous.and_then(|entries| entries.get(id)) != Some(&attempts) {
            changes.push((id.to_owned(), attempts));
        }
    }
    if changes.is_empty() {
        return Ok(());
    }
    store::update(git, &mut |state| {
        state.update_entries("deliveries", machine, now(), |records| {
            records.extend(changes.iter().cloned())
        });
        Ok(())
    })
}

pub fn cached(
    git: &Git,
    state: &MessageState,
    messages: &[&Message],
    agent: Option<&str>,
) -> Result<Vec<Value>> {
    let saved = Receipts::read(git)?;
    let filter = agent.map(split_address);
    Ok(messages
        .iter()
        .map(|message| {
            let mut attempts = saved.attempts(&message.id, filter);
            if attempts.is_empty()
                && let Some(records) = state
                    .entries("deliveries", &message.to_machine)
                    .and_then(|reported| reported.get(&message.id))
                    .and_then(Value::as_array)
            {
                attempts.extend(
                    records
                        .iter()
                        .filter(|attempt| {
                            filter.is_none_or(|(host, session)| {
                                attempt["agent"] == host
                                    && session.is_none_or(|id| attempt["session"] == id)
                            })
                        })
                        .cloned(),
                );
            }
            json!({"id":message.id,"attempts":attempts})
        })
        .collect())
}

pub fn describe(outcome: &Value) -> String {
    if outcome["evidence"] == "session_record" {
        return "目标会话记录里已找到消息".to_owned();
    }
    match outcome["status"].as_str() {
        Some("steered") => "已停下原回合，消息已送入原会话的新回合".to_owned(),
        Some("queued") => "已排进会话队列".to_owned(),
        Some("hook_accepted") => "等待目标会话下次工具调用时转交".to_owned(),
        Some("dispatched") => format!(
            "派工已接下任务卡 {}",
            outcome["card"].as_str().unwrap_or_default()
        ),
        Some("delivered") => "已交给目标目录，等待会话记录确认".to_owned(),
        Some("uncertain") => "等待确认会话是否收到".to_owned(),
        Some(status) => format!(
            "投递未完成 {}",
            outcome["message"]
                .as_str()
                .or(outcome["code"].as_str())
                .unwrap_or(status)
        ),
        None => "尚无投递记录".to_owned(),
    }
}
