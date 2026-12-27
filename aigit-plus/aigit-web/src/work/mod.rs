//! 工作记录（首页）：每个会话的每次请求、它改了什么、落了什么，按机器分开，`GET /api/work`。
//!
//! 请求来自 `aigit agent turns`（本机）和 `aigit message turns`（别的机器报来的，没有原话），改动和
//! 落地来自中心的事件，标题和文件读 git。事件只读新的，提交读过就留着。整理在 `build`。

mod build;
mod log;

use crate::cmd::{Fetched, aigit_json};
use crate::fetch::{PluginState, Raw, Source};
use aigit_plugin_kit::aigit::PluginLocator;
use aigit_plugin_kit::git::Git;
use log::{Changes, Commits};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::time::{Duration, Instant};

/// 看多少天以内的。
const DAYS: i64 = 14;
/// 会话标题隔多久重问一次：要翻各宿主的历史，比别的命令慢。
const TITLES_TTL: Duration = Duration::from_secs(60);

/// 跨几次整理留着的。
#[derive(Default)]
pub struct Cache {
    changes: Changes,
    commits: Commits,
    titles: Option<(Instant, Value)>,
    /// （机器的主干，共有主干）→ 落后几次、领先几次。
    distance: HashMap<(String, String), Value>,
}

/// 一次整理的结果。
pub struct Work {
    /// 页面要的总表，原话和回复只带开头。
    pub view: Value,
    /// 本机请求的全文，`GET /api/turn` 从这里找。
    pub turns: Value,
}

/// 整理要用的原始数据。
struct Input<'a> {
    now: i64,
    since: i64,
    raw: &'a Raw,
    state: &'a Value,
    /// 本机请求；没装 `aigit-agent` 是 `None`。
    turns: Option<Value>,
    /// 各台机器报来的请求和会话名单；没装 `aigit-message` 是 `None`。
    reported: Option<Value>,
    titles: Value,
    changes: &'a Changes,
    commits: &'a Commits,
    /// 本机主干上还没共享的提交；没接多机是 `None`。
    unshared: Option<Vec<String>>,
    distance: &'a HashMap<(String, String), Value>,
    errors: Vec<Value>,
}

/// 拿一遍再整理。`state` 是同一轮的总览，报警和要人决定的事从它拿。
pub fn snapshot(source: &Source, cache: &mut Cache, raw: &Raw, state: &Value, now: i64) -> Work {
    // 按整天取，不然每一秒都算变了。
    let since = (now / 86400 - DAYS) * 86400;
    let mut errors = vec![];
    let mut take = |what: &str, got: Option<Fetched>| match got? {
        Ok(v) => Some(v),
        Err(e) => {
            errors.push(json!({"what": what, "message": e}));
            None
        }
    };
    let has_agent = matches!(raw.plugins.get("agent"), Some(PluginState::Ok(_)));
    let has_message = PluginLocator::load(&source.git).find("message").is_some();
    let old_titles = cache.titles.take();
    let since_arg = since.to_string();
    let ask = |args: &[&str]| aigit_json(&source.cwd, args, source.timeout);
    let (turns, reported, titles, read) = std::thread::scope(|s| {
        let turns = s.spawn(|| has_agent.then(|| ask(&["agent", "turns", "--since", &since_arg])));
        let reported = s.spawn(|| has_message.then(|| ask(&["message", "turns"])));
        let titles = s.spawn(|| match old_titles {
            Some((at, v)) if at.elapsed() < TITLES_TTL => Some((at, v)),
            old if has_agent => match ask(&["agent", "sessions"]) {
                Ok(v) => Some((Instant::now(), v["sessions"].clone())),
                Err(_) => old,
            },
            _ => None,
        });
        let read = cache.changes.read_new(source);
        (
            turns.join().ok().flatten(),
            reported.join().ok().flatten(),
            titles.join().ok().flatten(),
            read,
        )
    });
    let turns = take("agent turns", turns);
    let reported = take("message turns", reported);
    if let Err(e) = read {
        errors.push(json!({"what": "events", "message": e}));
    }
    cache.titles = titles;
    cache.changes.forget_before(since);
    cache
        .commits
        .load(&source.git, cache.changes.landed_commits());
    let sync = raw.plugins.get("multi").and_then(|p| match p {
        PluginState::Ok(v) => Some(v),
        _ => None,
    });
    let unshared = sync
        .and_then(|m| m["trunk"]["shared"].as_str())
        .and_then(|shared| unshared(&source.git, shared));
    measure(&source.git, sync, &mut cache.distance);
    let input = Input {
        now,
        since,
        raw,
        state,
        turns: turns.map(|v| v["turns"].clone()),
        reported: reported.map(|v| v["machines"].clone()),
        titles: cache.titles.as_ref().map_or(Value::Null, |t| t.1.clone()),
        changes: &cache.changes,
        commits: &cache.commits,
        unshared,
        distance: &cache.distance,
        errors,
    };
    Work {
        view: build::build(&input),
        turns: input.turns.unwrap_or(Value::Null),
    }
}

fn unshared(git: &Git, shared: &str) -> Option<Vec<String>> {
    let range = format!("{shared}..{}", aigit_plugin_kit::git::MAIN_REF);
    let out = git.run(&["rev-list", &range]).ok()?;
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    (out.code == 0).then(|| text.lines().map(str::to_owned).collect())
}

/// 每台机器的主干和共有主干差几次。提交不在本机的算不出来，记成 `null`。
fn measure(git: &Git, sync: Option<&Value>, known: &mut HashMap<(String, String), Value>) {
    let mut now = HashMap::new();
    let shared = sync.and_then(|m| m["trunk"]["shared"].as_str());
    let machines = sync.and_then(|m| m["machines"].as_array());
    for m in machines.into_iter().flatten() {
        let (Some(main), Some(shared)) = (m["main"].as_str(), shared) else {
            continue;
        };
        let key = (main.to_owned(), shared.to_owned());
        let value = known.remove(&key).filter(|v| !v.is_null());
        let value = value.unwrap_or_else(|| distance(git, main, shared).unwrap_or(Value::Null));
        now.insert(key, value);
    }
    *known = now;
}

fn distance(git: &Git, main: &str, shared: &str) -> Option<Value> {
    let range = format!("{main}...{shared}");
    let out = git
        .run(&["rev-list", "--left-right", "--count", &range])
        .ok()?;
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    let mut counts = text.split_whitespace().map(|n| n.parse::<u64>().ok());
    let (ahead, behind) = (counts.next()??, counts.next()??);
    Some(json!({"ahead": ahead, "behind": behind}))
}
