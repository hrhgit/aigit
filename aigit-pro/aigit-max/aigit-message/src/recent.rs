//! 定期采集有活动的会话。查询直接读本机已有的快照。
use crate::{store, target};
use aigit_max_kit::{AgentSession, SharedTurn};
use aigit_plugin_kit::{Global, Result, aigit, err, git::Git, now};
use serde_json::{Value, json};
use std::{collections::BTreeMap, path::Path};

#[derive(clap::Args)]
pub struct Args {
    agent: String,
    session: String,
    #[arg(long)]
    on: String,
    #[arg(long)]
    last: Option<std::num::NonZeroUsize>,
}

pub fn collect(
    start: &Path,
    git: &Git,
    machine: &str,
    live: &[AgentSession],
    turns: Option<&[SharedTurn]>,
    recent_batch: bool,
) -> Result<BTreeMap<String, Value>> {
    let mut updates = BTreeMap::new();
    if live.is_empty() {
        return Ok(updates);
    }
    let state = store::read(git)?;
    let previous = state.entries("activity", machine);
    let mut activity = BTreeMap::new();
    for record in turns.into_iter().flatten() {
        let turn = &record.turn;
        let address = format!("{}/{}", turn.agent, turn.session);
        activity.insert(address, record.last_seen.or(turn.end).unwrap_or(turn.start));
    }
    let mut queries = BTreeMap::<&str, BTreeMap<&str, Value>>::new();
    for session in live {
        let address = format!("{}/{}", session.agent, session.session);
        let old = previous.and_then(|entries| entries.get(&address));
        let tick = json!([activity.get(&address), session.idle_since]);
        if session.idle_since.is_some() && old.is_some_and(|v| v["tick"] == tick) {
            continue;
        }
        queries
            .entry(&session.agent)
            .or_default()
            .insert(&session.session, tick);
    }
    for (agent, sessions) in queries {
        let ids: Vec<_> = sessions.keys().copied().collect();
        for (session, recent) in read_recent(start, agent, &ids, recent_batch) {
            let address = format!("{agent}/{session}");
            let tick = &sessions[session];
            let old = previous.and_then(|entries| entries.get(&address));
            if old.is_some_and(|v| v["tick"] == *tick && v["recent"] == recent) {
                continue;
            }
            updates.insert(
                address,
                json!({"tick":tick,"seen_at":now(),"recent":recent}),
            );
        }
    }
    Ok(updates)
}

/// 同一宿主每次只查一批。逐条核对会话号，单条失败时保留上次读到的活动。
fn read_recent<'a>(
    start: &Path,
    agent: &str,
    ids: &[&'a str],
    batch: bool,
) -> Vec<(&'a str, Value)> {
    if !batch {
        return ids
            .iter()
            .filter_map(|&id| {
                let (true, mut reply) =
                    aigit::json(start, &["agent", "recent", agent, id, "--json"])?
                else {
                    return None;
                };
                if reply["agent"] != agent {
                    return None;
                }
                activity_row(id, &mut reply)
            })
            .collect();
    }
    let input = json!({"sessions": ids}).to_string();
    let Some(out) = aigit::run(
        start,
        &["agent", "recent", agent, "--batch", "--json"],
        Some(input.as_bytes()),
    ) else {
        return Vec::new();
    };
    let Ok(mut reply) = serde_json::from_slice::<Value>(&out.stdout) else {
        return Vec::new();
    };
    if !out.status.success() || reply["ok"] != true || reply["agent"] != agent {
        return Vec::new();
    }
    let Some(rows) = reply.get_mut("results").and_then(Value::as_array_mut) else {
        return Vec::new();
    };
    ids.iter()
        .zip(rows)
        .filter_map(|(&id, row)| activity_row(id, row))
        .collect()
}

fn activity_row<'a>(id: &'a str, row: &mut Value) -> Option<(&'a str, Value)> {
    (row["ok"] == true && row["session"] == id && row["recent"].is_array())
        .then(|| (id, row["recent"].take()))
}

pub fn command(global: &Global, git: &Git, start: &Path, args: &Args) -> Result<()> {
    let machine =
        target::find_machine(start, &args.on)?.ok_or_else(|| target::unknown_machine(&args.on))?;
    let address = format!("{}/{}", args.agent, args.session);
    let state = store::read(git)?;
    let snapshot = state
        .entries("activity", &machine)
        .and_then(|entries| entries.get(&address));
    let mut recent = Vec::new();
    let mut snapshot_at = None;
    if let Some(snapshot) = snapshot
        && let Some(entries) = snapshot["recent"].as_array()
    {
        recent = entries.clone();
        snapshot_at = snapshot["seen_at"].as_i64();
    }
    // 短任务可能在两次刷新之间完成。请求记录仍能提供原话与最后的回答。
    if let Some(history) = state.directory().turns.get(&machine) {
        for detail in &history.turns {
            let turn = &detail.turn;
            if turn.agent != args.agent || turn.session != args.session {
                continue;
            }
            for (who, at, text) in [
                ("user", Some(turn.start), &detail.text),
                ("agent", turn.end, &detail.reply),
            ] {
                if let (Some(at), Some(text)) = (at, text)
                    && snapshot_at.is_none_or(|at_snapshot| at as i64 > at_snapshot)
                {
                    recent.push(json!({"at":at,"who":who,"text":text}));
                }
            }
        }
        if !recent.is_empty() {
            snapshot_at = snapshot_at.max(Some(history.seen_at));
        }
    }
    if snapshot_at.is_none() {
        return err(
            "recent_unavailable",
            format!("{machine} 还没有上报 {address} 的最近活动"),
        );
    }
    if let Some(last) = args.last {
        let mut counts = [0, 0];
        recent.reverse();
        recent.retain(|item| {
            let n = &mut counts[usize::from(item["who"] == "tool")];
            *n += 1;
            *n <= last.get()
        });
        recent.reverse();
    }
    let text = recent
        .iter()
        .map(|item| {
            format!(
                "{}  {}",
                item["who"].as_str().unwrap_or_default(),
                item["text"].as_str().unwrap_or_default()
            )
        })
        .collect::<Vec<_>>()
        .join("\n");
    global.say(json!({"ok":true,"machine":machine,"agent":args.agent,"session":args.session,"snapshot_at":snapshot_at,"recent":recent}),text);
    Ok(())
}
