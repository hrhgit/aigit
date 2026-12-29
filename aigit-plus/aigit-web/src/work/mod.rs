//! 工作记录（首页）：每个会话的每次请求、它改了什么、落了什么，按机器分开，`GET /api/work`。
//!
//! 请求来自 `aigit agent turns`（本机）和 `aigit message turns`（别的机器报来的，没有原话），改动和
//! 落地来自中心的事件，标题和文件读 git。事件只读新的，提交读过就留着。整理在 `build`。

mod log;

use crate::cmd::{Fetched, aigit_json};
use crate::fetch::{PluginState, Raw, Source};
use aigit_plugin_kit::aigit::PluginLocator;
use aigit_web_kit::work::{Commits, Input, build, measure, unshared};
use log::Log;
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
    log: Log,
    commits: Commits,
    titles: Option<(Instant, Value)>,
    cards: Vec<Value>,
    card_revision: Option<String>,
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
    let locator = PluginLocator::load(&source.git);
    let has_message = locator.find("message").is_some();
    let has_card = locator.find("card").is_some();
    let old_titles = cache.titles.take();
    let since_arg = since.to_string();
    let ask = |args: &[&str]| aigit_json(&source.cwd, args, source.timeout);
    let (turns, reported, cards, titles, read) = std::thread::scope(|s| {
        let turns = s.spawn(|| has_agent.then(|| ask(&["agent", "turns", "--since", &since_arg])));
        let reported = s.spawn(|| has_message.then(|| ask(&["message", "turns"])));
        let cards = s.spawn(|| {
            has_card.then(|| match cache.card_revision.as_deref() {
                Some(revision) => ask(&["card", "ls", "--all", "--if-revision", revision]),
                None => ask(&["card", "ls", "--all"]),
            })
        });
        let titles = s.spawn(|| match old_titles {
            Some((at, v)) if at.elapsed() < TITLES_TTL => Some((at, v)),
            old if has_agent => match ask(&["agent", "sessions"]) {
                Ok(v) => Some((Instant::now(), v["sessions"].clone())),
                Err(_) => old,
            },
            _ => None,
        });
        let read = cache.log.read_new(source);
        (
            turns.join().ok().flatten(),
            reported.join().ok().flatten(),
            cards.join().ok().flatten(),
            titles.join().ok().flatten(),
            read,
        )
    });
    let turns = take("agent turns", turns);
    let reported = take("message turns", reported);
    match take("card ls", cards) {
        Some(mut reply) if reply["unchanged"] != true => {
            cache.card_revision = reply["revision"].as_str().map(str::to_owned);
            cache.cards = match reply["cards"].take() {
                Value::Array(cards) => cards,
                _ => Vec::new(),
            };
        }
        Some(_) => {}
        None => {
            cache.card_revision = None;
            if !has_card {
                cache.cards.clear();
            }
        }
    }
    if let Err(e) = read {
        errors.push(json!({"what": "events", "message": e}));
    }
    cache.titles = titles;
    cache.log.changes.forget_before(since);
    let card_commits = cache.cards.iter().flat_map(|c| {
        c["landed"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
    });
    cache.commits.load(
        &source.git,
        cache.log.changes.landed_commits().chain(card_commits),
    );
    let sync = raw.plugins.get("multi").and_then(|p| match p {
        PluginState::Ok(v) => Some(v),
        _ => None,
    });
    let shared = sync.and_then(|m| m["trunk"]["shared"].as_str());
    let machines = sync
        .and_then(|m| m["machines"].as_array())
        .map_or(&[][..], Vec::as_slice);
    let unshared = shared.and_then(|shared| unshared(&source.git, shared));
    measure(&source.git, machines, shared, &mut cache.distance);
    let machine_names = state["machines"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|m| (m["machine"].as_str().unwrap_or_default(), &m["name"]))
        .collect();
    errors.extend(state["errors"].as_array().into_iter().flatten().cloned());
    let input = Input {
        now,
        cards: cache.cards.clone(),
        since,
        repo: &state["repo"],
        decisions: &state["decisions"],
        local_machine: Some(raw.machine.as_deref().unwrap_or_default()),
        machines,
        machine_names,
        shared,
        turns: turns.map(|v| v["turns"].clone()),
        reported: reported.map(|v| v["machines"].clone()),
        titles: cache.titles.as_ref().map_or(Value::Null, |t| t.1.clone()),
        changes: &cache.log.changes,
        commits: &cache.commits,
        unshared,
        distance: &cache.distance,
        errors,
    };
    Work {
        view: build(&input),
        turns: input.turns.unwrap_or(Value::Null),
    }
}
