//! `on-event`：aigit 交来一批事件，一行一个。
//!
//! 按序号认重复（处理过的跳过）。同一个改动在这一批里发了几版，只按最后一版提醒；
//! 每一版改过哪些文件都拿来数热度。不认识的种类跳过。

use crate::aigit;
use crate::config::Config;
use crate::git::Repo;
use crate::remind::{self, Look};
use crate::state::{self, ChangeRec};
use crate::{Result, hot};
use serde_json::Value;
use std::collections::BTreeMap;

const DAY: i64 = 86_400;
/// 热度至少留这么多天，`aigit-bigfile.days` 更长时按它。
const KEEP_DAYS: i64 = 90;

pub fn handle(repo: &Repo, input: &str) -> Result<()> {
    let cfg = Config::load(repo)?;
    let mut locked = state::lock(repo)?;
    let st = &mut locked.state;
    let mut latest: BTreeMap<String, Look> = BTreeMap::new();
    let mut today = 0;
    for line in input.lines() {
        let Ok(ev) = serde_json::from_str::<Value>(line.trim()) else {
            continue;
        };
        let seq = ev["seq"].as_i64().unwrap_or(0);
        if seq <= st.seq {
            continue;
        }
        st.seq = seq;
        let day = ev["time"].as_i64().unwrap_or_else(crate::now) / DAY;
        today = today.max(day);
        let change = ev["change"].as_str().unwrap_or("").to_string();
        let data = &ev["data"];
        match ev["kind"].as_str().unwrap_or("") {
            "version" => {
                let (Some(version), Some(base)) = (data["version"].as_str(), data["base"].as_str())
                else {
                    continue;
                };
                // 读不出来的版本（对象没了）不挡后面的事件，只是这一版不提醒。
                let look = remind::look(repo, &cfg, base, version).unwrap_or_default();
                let rec = st.changes.entry(change.clone()).or_default();
                rec.closed = None;
                rec.version = version.to_string();
                rec.base = base.to_string();
                rec.paths = look.paths.clone();
                rec.crossed = look.crossed.clone();
                let paths = look.paths.clone();
                remind::split_done_elsewhere(
                    repo,
                    &cfg,
                    &mut st.changes,
                    &change,
                    base,
                    version,
                    &paths,
                );
                latest.insert(change, look);
                hot::count_busy(st, &paths, day);
            }
            "conflict_found" => {
                let paths = data["paths"].as_array().into_iter().flatten();
                let paths: Vec<String> = paths.filter_map(|p| Some(p.as_str()?.into())).collect();
                hot::conflict_found(repo, &cfg, st, &change, data["with"].as_str(), &paths, day);
            }
            "conflict_cleared" => {
                st.pairs
                    .remove(&state::pair_key(&change, data["with"].as_str()));
            }
            "enqueued" => {
                if data["retry"] == true {
                    continue;
                }
                let Some(version) = data["version"].as_str() else {
                    continue;
                };
                handle_enqueued(repo, &cfg, st, &change, version, &mut latest);
            }
            "landed" => {
                if let Some(main) = data["main"].as_str() {
                    remind::split_done_on_main(
                        repo,
                        &cfg,
                        &mut st.changes,
                        Some(change.as_str()),
                        None,
                        main,
                    );
                }
            }
            "main_advanced" => {
                if let Some(main) = data["to"].as_str() {
                    remind::split_done_on_main(
                        repo,
                        &cfg,
                        &mut st.changes,
                        None,
                        data["from"].as_str(),
                        main,
                    );
                }
            }
            "closed" => {
                flush(repo, &cfg, &mut st.changes, &change, &mut latest);
                if let Some(rec) = st.changes.get_mut(&change) {
                    remind::closed(repo, rec);
                    rec.notice = None;
                    rec.paths.clear();
                    rec.closed = Some(ev["time"].as_i64().unwrap_or_else(crate::now));
                    if rec.live_splits().next().is_none() {
                        st.changes.remove(&change);
                    }
                }
                forget_closed(st);
                st.pairs
                    .retain(|k, _| !k.split('|').any(|side| side == change));
            }
            _ => {}
        }
    }
    let changes: Vec<String> = latest.keys().cloned().collect();
    for change in changes {
        flush(repo, &cfg, &mut st.changes, &change, &mut latest);
    }
    if today > 0 {
        st.prune(today, KEEP_DAYS.max(cfg.days as i64));
    }
    locked.save()
}

/// 按这个改动在这一批里最新的一版更新夹带的那一条。
fn flush(
    repo: &Repo,
    cfg: &Config,
    changes: &mut BTreeMap<String, ChangeRec>,
    change: &str,
    latest: &mut BTreeMap<String, Look>,
) {
    if let (Some(rec), Some(look)) = (changes.get_mut(change), latest.remove(change)) {
        remind::update(repo, cfg, change, rec, &look);
    }
}

/// 处理 `enqueued`：即使这个改动在安装插件或状态重建之前就已存在，也从中心/父提交补齐并提醒拆分。
fn handle_enqueued(
    repo: &Repo,
    cfg: &Config,
    st: &mut crate::state::State,
    change: &str,
    version: &str,
    latest: &mut BTreeMap<String, Look>,
) {
    // 先按这一批里更早的版本把夹带那一条更新好，再插话。
    flush(repo, cfg, &mut st.changes, change, latest);
    let crossed = if let Some(rec) = st.changes.get(change).filter(|r| r.version == version) {
        rec.crossed.clone()
    } else {
        let current = aigit::change_version(repo, change);
        let is_latest = current.as_ref().is_some_and(|(v, _)| v == version);
        let base = current
            .filter(|(v, _)| v == version)
            .map(|(_, b)| b)
            .or_else(|| repo.commit(&format!("{version}^1")).ok().flatten());
        match base {
            Some(base) => {
                let look = remind::look(repo, cfg, &base, version).unwrap_or_default();
                let crossed = look.crossed.clone();
                let should_update = if st.changes.contains_key(change) {
                    is_latest
                } else {
                    !crossed.is_empty()
                };
                if should_update {
                    let rec = st.changes.entry(change.to_string()).or_default();
                    rec.closed = None;
                    rec.version = version.to_string();
                    rec.base = base;
                    rec.paths = look.paths;
                    rec.crossed = look.crossed;
                }
                crossed
            }
            None => BTreeMap::new(),
        }
    };
    if let Some(rec) = st.changes.get_mut(change) {
        remind::split_on_land(repo, change, rec, &crossed);
    }
}

/// 关掉的改动最多留这么多个，最早关掉的先丢。
fn forget_closed(st: &mut crate::state::State) {
    let mut closed: Vec<(i64, String)> = st
        .changes
        .iter()
        .filter_map(|(id, c)| c.closed.map(|t| (t, id.clone())))
        .collect();
    closed.sort();
    let extra = closed.len().saturating_sub(state::KEEP_CLOSED);
    for (_, id) in closed.into_iter().take(extra) {
        st.changes.remove(&id);
    }
}
