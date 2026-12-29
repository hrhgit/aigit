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
    for session in live {
        let address = format!("{}/{}", session.agent, session.session);
        let old = previous.and_then(|entries| entries.get(&address));
        let tick = json!([activity.get(&address), session.idle_since]);
        if session.idle_since.is_some() && old.is_some_and(|v| v["tick"] == tick) {
            continue;
        }
        let Some((true, reply)) = aigit::json(
            start,
            &[
                "agent",
                "recent",
                &session.agent,
                &session.session,
                "--json",
            ],
        ) else {
            continue;
        };
        if reply["ok"] != true
            || reply["agent"] != session.agent
            || reply["session"] != session.session
            || !reply["recent"].is_array()
        {
            continue;
        }
        if old.is_some_and(|v| v["tick"] == tick && v["recent"] == reply["recent"]) {
            continue;
        }
        updates.insert(
            address,
            json!({"tick":tick,"seen_at":now(),"recent":reply["recent"]}),
        );
    }
    Ok(updates)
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
