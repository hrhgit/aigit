//! Read reported requests and project local request history onto the shared format.

use crate::sessions;
use aigit_max_kit::AgentTurn;
use aigit_plugin_kit::{Error, Global, Result, aigit, center::Stream, git::Git};
use serde::Serialize;
use serde_json::{Value, json};
use std::{collections::BTreeSet, ffi::OsStr, path::Path};

const DAYS: i64 = 7;
const LIMIT: usize = 500;

pub fn recent(start: &Path, now: i64) -> Option<Vec<AgentTurn>> {
    let since = (now - DAYS * 24 * 60 * 60).max(0).to_string();
    let (success, reply) = aigit::json(start, &["agent", "turns", "--since", &since, "--json"])?;
    if !success || reply["ok"] != true {
        return None;
    }
    let mut turns = serde_json::from_value::<Vec<AgentTurn>>(reply["turns"].clone()).ok()?;
    turns.sort_by_key(|turn| turn.start);
    if turns.len() > LIMIT {
        turns.drain(..turns.len() - LIMIT);
    }
    Some(turns)
}

#[derive(Serialize)]
struct Machine<'a> {
    machine: &'a str,
    local: bool,
    turns_at: Option<i64>,
    turns: Option<&'a [AgentTurn]>,
    sessions_at: Option<i64>,
    sessions: Option<Vec<Value>>,
}

pub fn command(global: &Global, git: &Git, start: &Path) -> Result<()> {
    let info = Stream::open_with(start, None, &[("AIGIT_NO_RUNNER", OsStr::new("1"))])?
        .ask(&json!({"op":"main","on_disk":true}))?;
    let local = info["machine"]
        .as_str()
        .filter(|id| !id.is_empty())
        .ok_or_else(|| Error::new("aigit", "中心未返回机器号"))?;
    let state = sessions::directory(git)?;
    let machines: BTreeSet<_> = state
        .sessions
        .keys()
        .chain(state.turns.keys())
        .chain(state.capabilities.keys())
        .map(String::as_str)
        .chain(std::iter::once(local))
        .collect();
    let machines: Vec<_> = machines
        .into_iter()
        .map(|machine| {
            let turns = state.turns.get(machine);
            let sessions = state.sessions.get(machine);
            Machine {
                machine,
                local: machine == local,
                turns_at: turns.map(|report| report.seen_at),
                turns: turns.map(|report| report.turns.as_slice()),
                sessions_at: sessions.map(|report| report.seen_at),
                sessions: sessions.map(|report| {
                    report
                        .sessions
                        .iter()
                        .map(|session| {
                            json!({
                                "agent": session.agent,
                                "session": session.session,
                                "dir": session.dir,
                                "title": session.title,
                                "idle_since": session.idle_since,
                            })
                        })
                        .collect()
                }),
            }
        })
        .collect();
    let text = machines
        .iter()
        .map(|machine| {
            let status = machine.turns.map_or_else(
                || "尚未上报请求".into(),
                |turns| format!("{} 条请求", turns.len()),
            );
            let local = if machine.local { "（本机）" } else { "" };
            format!("{}{local}  {status}", machine.machine)
        })
        .collect::<Vec<_>>()
        .join("\n");
    global.say(json!({"ok":true,"machines":machines}), text);
    Ok(())
}
