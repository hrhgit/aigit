//! Read reported requests and project local request history onto the shared format.

use crate::{sessions, store};
use aigit_max_kit::SharedTurn;
use aigit_plugin_kit::{Global, Result, aigit, git::Git, hash::sha256_hex, platform};
use serde::Serialize;
use serde_json::{Value, json};
use std::{collections::BTreeSet, path::Path};

const DAYS: i64 = 7;
const LIMIT: usize = 500;

#[derive(clap::Args)]
pub struct Args {
    /// 只省略本机的请求，保留各机会话名单。
    #[arg(long)]
    skip_local_turns: bool,
    /// 与上次回答的版本相同时只返回确认。
    #[arg(long)]
    if_revision: Option<String>,
}

pub fn recent(start: &Path, now: i64) -> Option<Vec<SharedTurn>> {
    let since = (now - DAYS * 24 * 60 * 60).max(0).to_string();
    let (success, mut reply) =
        aigit::json(start, &["agent", "turns", "--since", &since, "--json"])?;
    if !success || reply["ok"] != true {
        return None;
    }
    for row in reply["turns"].as_array_mut()? {
        let address = row["session"].as_str()?.to_owned();
        let (agent, id) = address.split_once('/')?;
        row["agent"] = json!(agent);
        row["session"] = json!(id);
        row["state"] = json!(match row["outcome"].as_str()? {
            "normal" => "done",
            "unknown" => "lost",
            other => other,
        });
    }
    let mut turns = serde_json::from_value::<Vec<SharedTurn>>(reply["turns"].take()).ok()?;
    turns.sort_by_key(|turn| turn.turn.start);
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
    turns: Option<&'a [SharedTurn]>,
    sessions_at: Option<i64>,
    sessions: Option<Vec<Value>>,
}

pub fn command(global: &Global, git: &Git, start: &Path, args: &Args) -> Result<()> {
    let local_id = crate::machine_id(start)?;
    let local = local_id.as_str();
    // state.json 通过改名整体替换。用文件身份区分同一时刻的等长新旧内容。
    let path = store::state_path(git);
    let stamp = platform::file_stamp(&path);
    let revision = sha256_hex(&serde_json::to_vec(&(
        1,
        local,
        args.skip_local_turns,
        stamp,
    ))?);
    let known = stamp.is_some() || !path.try_exists()?;
    if known && args.if_revision.as_deref() == Some(&revision) {
        global.say(
            json!({"ok":true, "revision":revision, "unchanged":true}),
            "请求记录没有变化",
        );
        return Ok(());
    }
    let state = sessions::directory(git)?;
    let revision = (known && stamp == platform::file_stamp(&path)).then_some(revision);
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
                turns: turns
                    .filter(|_| !args.skip_local_turns || machine != local)
                    .map(|report| report.turns.as_slice()),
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
            let status = if machine.local && args.skip_local_turns {
                "省略本机请求".into()
            } else {
                machine.turns.map_or_else(
                    || "尚未上报请求".into(),
                    |turns| format!("{} 条请求", turns.len()),
                )
            };
            let local = if machine.local { "（本机）" } else { "" };
            format!("{}{local}  {status}", machine.machine)
        })
        .collect::<Vec<_>>()
        .join("\n");
    global.say(
        json!({"ok":true,"machines":machines, "revision":revision, "unchanged":false}),
        text,
    );
    Ok(())
}
