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
use std::sync::Arc;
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
    cards: Rows,
    turns: Rows,
    reported: Rows,
    since: i64,
    /// （机器的主干，共有主干）→ 落后几次、领先几次。
    distance: HashMap<(String, String), Value>,
}

/// 用上次的版本号查列表。不带版本号的回答只用这一轮。
#[derive(Default)]
struct Rows {
    revision: Option<String>,
    value: Option<Arc<Value>>,
}

impl Rows {
    fn query(&self, source: &Source, args: &[&str]) -> Fetched {
        let mut args = args.to_vec();
        if let Some(revision) = self.revision.as_deref() {
            args.extend(["--if-revision", revision]);
        }
        aigit_json(&source.cwd, &args, source.timeout)
    }

    fn update(&mut self, key: &str, reply: Option<Value>) {
        let Some(mut reply) = reply else {
            *self = Self::default();
            return;
        };
        if reply["unchanged"] != true {
            self.revision = reply["revision"].as_str().map(str::to_owned);
            self.value = Some(Arc::new(reply[key].take()));
        }
    }
}

/// 一次整理的结果。
pub struct Work {
    /// 页面要的总表，原话和回复只带开头。
    pub view: Value,
    /// 本机请求的全文，`GET /api/turn` 从这里找。
    pub turns: Arc<Value>,
}

/// 同时核对本机请求、各机报告与任务卡。
fn refresh(
    source: &Source,
    cache: &mut Cache,
    raw: &Raw,
    since: i64,
    from: i64,
    events: &[Value],
) -> Vec<Value> {
    if cache.since != since {
        cache.turns.revision = None;
        cache.since = since;
    }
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
        let turns = s.spawn(|| {
            has_agent.then(|| {
                cache
                    .turns
                    .query(source, &["agent", "turns", "--since", &since_arg])
            })
        });
        let reported = s.spawn(|| {
            has_message.then(|| {
                cache
                    .reported
                    .query(source, &["message", "turns", "--skip-local-turns"])
            })
        });
        let cards = s.spawn(|| {
            has_card.then(|| {
                cache
                    .cards
                    .query(source, &["card", "ls", "--all", "--summary"])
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
        let read = cache.log.read_new(source, from, events);
        (
            turns.join().ok().flatten(),
            reported.join().ok().flatten(),
            cards.join().ok().flatten(),
            titles.join().ok().flatten(),
            read,
        )
    });
    cache.turns.update("turns", take("agent turns", turns));
    cache
        .reported
        .update("machines", take("message turns", reported));
    let reply = take("card ls", cards);
    if reply.is_none() && has_card {
        // 卡片临时查不到时保留上轮结果，下次重新取全量。
        cache.cards.revision = None;
    } else {
        cache.cards.update("cards", reply);
    }
    if let Err(e) = read {
        errors.push(json!({"what": "events", "message": e}));
    }
    cache.titles = titles;
    errors
}

pub fn snapshot(
    source: &Source,
    cache: &mut Cache,
    raw: &Raw,
    state: &Value,
    now: i64,
    from: i64,
    events: &[Value],
) -> Work {
    // 按整天取，不然每一秒都算变了。
    let since = (now / 86400 - DAYS) * 86400;
    let mut errors = refresh(source, cache, raw, since, from, events);
    cache.log.changes.forget_before(since);
    let cards = cache
        .cards
        .value
        .as_deref()
        .and_then(Value::as_array)
        .map_or(&[][..], Vec::as_slice);
    let card_commits = cards.iter().flat_map(|c| {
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
        cards,
        since,
        repo: &state["repo"],
        decisions: &state["decisions"],
        local_machine: Some(raw.machine.as_deref().unwrap_or_default()),
        machines,
        machine_names,
        shared,
        turns: cache.turns.value.as_deref(),
        reported: cache.reported.value.as_deref(),
        titles: cache.titles.as_ref().map_or(Value::Null, |t| t.1.clone()),
        changes: &cache.log.changes,
        commits: &cache.commits,
        unshared,
        distance: &cache.distance,
        errors,
    };
    Work {
        view: build(&input),
        turns: cache.turns.value.clone().unwrap_or_default(),
    }
}
