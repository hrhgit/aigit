use super::{Row, json_log, root, store};
use crate::contract::TurnOutcome;
use aigit_plugin_kit::aigit::identity::host_agent;
use aigit_plugin_kit::{hash::sha256_hex, platform};
use serde::Serialize;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

pub(crate) const USAGE: &str = "用法：aigit agent turns [--since <Unix 秒>] [--agent <宿主/会话>] [--dir <目录>] [--last <条数>] [--if-revision <版本>] [--delta] [--json]";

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

#[derive(Default, Serialize)]
struct Query<'a> {
    since: u64,
    agent: Option<&'a str>,
    dir: Option<&'a str>,
    last: Option<usize>,
    #[serde(skip)]
    revision: Option<&'a str>,
    #[serde(skip)]
    delta: bool,
}

impl<'a> Query<'a> {
    fn parse(args: &'a [String]) -> Option<Self> {
        let mut query = Self::default();
        let mut since = None;
        let mut args = args.iter().map(String::as_str);
        while let Some(arg) = args.next() {
            match arg {
                "--json" => {}
                "--since" if since.is_none() => since = Some(args.next()?.parse().ok()?),
                "--agent" if query.agent.is_none() => {
                    let agent = args.next()?;
                    let (host, session) = agent.split_once('/')?;
                    if host_agent(host, session)?.as_str() != agent {
                        return None;
                    }
                    query.agent = Some(agent);
                }
                "--dir" if query.dir.is_none() => query.dir = Some(args.next()?),
                "--last" if query.last.is_none() => {
                    query.last = Some(args.next()?.parse::<std::num::NonZeroUsize>().ok()?.get());
                }
                "--if-revision" if query.revision.is_none() => query.revision = Some(args.next()?),
                "--delta" if !query.delta => query.delta = true,
                _ => return None,
            }
        }
        query.since = since.unwrap_or(0);
        if query.delta && (query.last.is_some() || query.revision.is_some()) {
            return None;
        }
        Some(query)
    }

    fn matches(&self, host: &str, session: &str, dir: &str) -> bool {
        self.agent
            .is_none_or(|id| id.split_once('/') == Some((host, session)))
            && self.dir.is_none_or(|expected| dir == expected)
    }
}

pub(crate) fn command(cwd: &Path, args: &[String]) -> Value {
    let Some(query) = Query::parse(args) else {
        return json!({"ok":false,"error":"usage","message":USAGE});
    };
    let Some(place) = super::Place::locate_repo(cwd) else {
        return json!({"ok":false,"error":"not_in_aigit","message":"当前目录不在已接入 aigit 的仓库中"});
    };
    read(&place.data(), &query).unwrap_or_else(
        |error| json!({"ok":false,"error":"io","message":format!("读取请求记录失败：{error}")}),
    )
}

fn logs(data: &Path, agent: Option<&str>) -> io::Result<Vec<PathBuf>> {
    let root = root(data);
    if let Some(agent) = agent {
        let path = root.join(store::key(agent));
        return Ok(if path.try_exists()? {
            vec![path]
        } else {
            Vec::new()
        });
    }
    let files = match fs::read_dir(root) {
        Ok(files) => files,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e),
    };
    let mut paths = Vec::new();
    for entry in files {
        let entry = entry?;
        if entry.metadata()?.is_file() {
            paths.push(entry.path());
        }
    }
    paths.sort();
    Ok(paths)
}

// Use the log name to invalidate just that file, but the full identity when
// assigning activity to a turn. Directory-scoped reads only need its state.
type Hooks = BTreeMap<String, BTreeMap<String, u64>>;
fn last_hooks(data: &Path, dir: Option<&str>) -> Hooks {
    let mut hooks = Hooks::new();
    let mut visit = |state| {
        if let Ok(store::ReadResult::Ok(state)) = state {
            for root in state.session.roots() {
                if let (Some(host), Some(id)) = (&root.host, &root.id) {
                    let identity = format!("{host}/{id}");
                    let last = hooks
                        .entry(store::key(&identity))
                        .or_default()
                        .entry(identity)
                        .or_default();
                    *last = (*last).max(root.last_hook);
                }
            }
        }
    };
    if let Some(dir) = dir {
        visit(store::read(data, dir));
    } else {
        for entry in store::scan_all(data) {
            visit(entry.result);
        }
    }
    hooks
}

// The cursor includes the selection and the latest activity per session. An
// unchanged log can still get a newer last_seen without an appended row.
fn read(data: &Path, query: &Query<'_>) -> io::Result<Value> {
    let known: BTreeMap<String, String> = if query.delta {
        serde_json::from_reader(io::stdin().lock())?
    } else {
        BTreeMap::new()
    };
    let logs = logs(data, query.agent)?;
    let hooks = if logs.is_empty() {
        BTreeMap::new()
    } else {
        last_hooks(data, query.dir)
    };
    let mut sources = BTreeMap::new();
    let mut pending = Vec::new();
    for path in logs {
        let meta = fs::metadata(&path)?;
        let modified = meta
            .modified()?
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default();
        if modified.as_secs() < query.since {
            continue;
        }
        let key = path.file_name().unwrap().to_string_lossy().into_owned();
        let last = hooks.get(&key);
        let stamp = (
            query,
            platform::file_inode(&meta),
            meta.len(),
            modified.as_nanos(),
            last,
        );
        let revision = sha256_hex(&serde_json::to_vec(&stamp)?);
        if known.get(&key) != Some(&revision) {
            pending.push((key.clone(), path));
        }
        sources.insert(key, revision);
    }
    let revision = sha256_hex(&serde_json::to_vec(&(query, &sources))?);
    if query.revision == Some(&revision) {
        return Ok(json!({"ok":true, "revision":revision, "unchanged":true}));
    }
    let mut turns = Vec::new();
    let mut updates = BTreeMap::new();
    for (key, path) in pending {
        let first = turns.len();
        read_session(&path, query, &mut turns)?;
        for turn in &mut turns[first..] {
            let id = format!("{}/{}", turn.agent, turn.session);
            if let Some(&last) = hooks.get(&store::key(&id)).and_then(|h| h.get(&id)) {
                turn.last_seen = turn.last_seen.max(last);
            }
        }
        if query.delta {
            updates.insert(key, turns.split_off(first));
        }
    }
    if query.delta {
        return Ok(json!({"ok":true,"revision":revision,"sources":sources,"updates":updates}));
    }
    turns.sort_by(|a, b| (&a.start, &a.agent, &a.session).cmp(&(&b.start, &b.agent, &b.session)));
    if let Some(last) = query.last {
        turns.drain(..turns.len().saturating_sub(last));
    }
    Ok(json!({"ok":true,"revision":revision,"unchanged":false,"turns":turns}))
}

fn read_session(path: &Path, query: &Query<'_>, turns: &mut Vec<Turn>) -> io::Result<()> {
    let mut current = None::<Turn>;
    let mut settle = |mut turn: Turn, boundary: Option<u64>, superseded: bool| {
        if turn.end.or(boundary).is_some_and(|end| end < query.since)
            || !query.matches(&turn.agent, &turn.session, &turn.dir)
        {
            return;
        }
        if turn.end.is_none() && boundary.is_some() {
            turn.state = State::Lost;
        } else if superseded && matches!(turn.state, State::Waiting) {
            turn.state = State::Done;
        }
        turns.push(turn);
    };
    let mut consume = |row| match row {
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
    };
    if let Some(mut left) = query
        .last
        .filter(|_| query.since == 0 && query.agent.is_some())
    {
        let mut rows = Vec::new();
        json_log::backwards(path, |row| {
            if let Row::Start {
                agent,
                session,
                dir,
                ..
            } = &row
                && query.matches(agent, session, dir)
            {
                left -= 1;
            }
            rows.push(row);
            left > 0
        })?;
        rows.into_iter().rev().for_each(consume);
    } else {
        json_log::read(path, &mut consume)?;
    }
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

pub(super) fn running_agents(data: &Path, dir: &str) -> io::Result<BTreeSet<String>> {
    let mut running = BTreeSet::new();
    for path in logs(data, None)? {
        if let Some(Row::Start {
            agent,
            session,
            dir: here,
            ..
        }) = json_log::last(&path)?
            && here == dir
            && let Some(id) = host_agent(&agent, &session)
        {
            running.insert(id);
        }
    }
    Ok(running)
}
