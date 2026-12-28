use super::{Row, json_log, root, store};
use crate::contract::TurnOutcome;
use aigit_plugin_kit::aigit::identity::host_agent;
use serde::Serialize;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::Path;
use std::time::UNIX_EPOCH;

pub(crate) const USAGE: &str =
    "用法：aigit agent turns [--since <Unix 秒>] [--json]：查看本机请求记录";

#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
enum State {
    Running,
    Waiting,
    Done,
    Failed,
    Lost,
}

#[derive(Serialize)]
struct Turn {
    agent: String,
    session: String,
    dir: String,
    start: u64,
    end: Option<u64>,
    state: State,
    text: Option<String>,
    text_cut: bool,
    reply: Option<String>,
    reply_cut: bool,
    last_seen: u64,
}

pub(crate) fn command(cwd: &Path, args: &[String]) -> Value {
    let Ok(since) = cutoff(args) else {
        return json!({"ok":false,"error":"usage","message":USAGE});
    };
    let Some(place) = super::Place::locate_repo(cwd) else {
        return json!({"ok":false,"error":"not_in_aigit","message":"当前目录不在已接入 aigit 的仓库中"});
    };
    match collect(&place.data(), since) {
        Ok(turns) => json!({"ok":true,"turns":turns}),
        Err(error) => {
            json!({"ok":false,"error":"io","message":format!("读取请求记录失败：{error}")})
        }
    }
}

fn cutoff(args: &[String]) -> Result<u64, ()> {
    let mut since = None;
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--json" => {}
            "--since" if since.is_none() => {
                since = Some(args.next().ok_or(())?.parse().map_err(|_| ())?);
            }
            _ => return Err(()),
        }
    }
    Ok(since.unwrap_or(0))
}

fn collect(data: &Path, since: u64) -> io::Result<Vec<Turn>> {
    let mut turns = Vec::new();
    let files = match fs::read_dir(root(data)) {
        Ok(files) => files,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(turns),
        Err(error) => return Err(error),
    };
    for entry in files {
        let entry = entry?;
        let metadata = entry.metadata()?;
        if !metadata.is_file() {
            continue;
        }
        if since != 0
            && metadata
                .modified()?
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs()
                < since
        {
            continue;
        }
        read_session(&entry.path(), since, &mut turns)?;
    }
    if !turns.is_empty() {
        let mut last_hooks = BTreeMap::new();
        for entry in store::scan_all(data) {
            if let Ok(store::ReadResult::Ok(state)) = entry.result
                && let (Some(host), Some(id)) = (state.session.host, state.session.id)
            {
                let last = last_hooks.entry((host, id)).or_insert(0);
                *last = (*last).max(state.session.last_hook);
            }
        }
        for turn in &mut turns {
            if let Some(&last) = last_hooks.get(&(turn.agent.clone(), turn.session.clone())) {
                turn.last_seen = turn.last_seen.max(last);
            }
        }
    }
    turns.sort_by(|a, b| (&a.start, &a.agent, &a.session).cmp(&(&b.start, &b.agent, &b.session)));
    Ok(turns)
}

fn read_session(path: &Path, since: u64, turns: &mut Vec<Turn>) -> io::Result<()> {
    let mut current = None::<Turn>;
    let mut settle = |mut turn: Turn, boundary: Option<u64>, superseded: bool| {
        if turn.end.or(boundary).is_some_and(|end| end < since) {
            return;
        }
        if turn.end.is_none() && boundary.is_some() {
            turn.state = State::Lost;
        } else if superseded && matches!(turn.state, State::Waiting) {
            turn.state = State::Done;
        }
        turns.push(turn);
    };
    json_log::read(path, |row| match row {
        Row::Start {
            at,
            agent,
            session,
            dir,
            text,
            text_cut,
        } => {
            if let Some(previous) = current.take() {
                settle(previous, Some(at), true);
            }
            current = Some(Turn {
                agent,
                session,
                dir,
                start: at,
                end: None,
                state: State::Running,
                text,
                text_cut,
                reply: None,
                reply_cut: false,
                last_seen: at,
            });
        }
        Row::End {
            at,
            outcome,
            background,
            reply,
            reply_cut,
        } => {
            if let Some(turn) = &mut current {
                turn.end = Some(at);
                turn.reply = reply;
                turn.reply_cut = reply_cut;
                turn.last_seen = turn.start.max(at);
                turn.state = match (outcome, background) {
                    (TurnOutcome::Failed, _) => State::Failed,
                    (_, Some(true)) => State::Waiting,
                    _ => State::Done,
                };
            }
        }
        Row::Closed { at } => {
            if let Some(turn) = current.take() {
                settle(turn, Some(at), false);
            }
        }
    })?;
    if let Some(turn) = current {
        settle(turn, None, false);
    }
    Ok(())
}

pub(crate) fn text(value: &Value) -> String {
    let mut lines = value["turns"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|row| {
            let field = |key| row[key].as_str().unwrap_or("");
            let prompt = field("text").lines().next().unwrap_or("");
            format!(
                "{} {}/{} {} {}",
                row["start"],
                field("agent"),
                field("session"),
                field("state"),
                prompt
            )
        })
        .collect::<Vec<_>>();
    if lines.is_empty() {
        lines.push("暂无请求记录".into());
    }
    lines.join("\n")
}

pub(super) fn unique_running_agent(
    data: &Path,
    dir: &str,
    host: &str,
) -> io::Result<Option<String>> {
    let matches = collect(data, 0)?
        .into_iter()
        .filter(|turn| {
            turn.dir == dir && turn.agent == host && matches!(turn.state, State::Running)
        })
        .filter_map(|turn| host_agent(host, &turn.session))
        .collect::<std::collections::BTreeSet<_>>();
    Ok((matches.len() == 1).then(|| matches.into_iter().next().unwrap()))
}
