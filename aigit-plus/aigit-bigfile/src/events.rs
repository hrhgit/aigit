//! `on-event`：aigit 交来一批事件，一行一个。
//!
//! 按序号认重复（处理过的跳过）。同一个改动在这一批里发了几版，只按最后一版提醒；
//! 每一版改过哪些文件都拿来数热度。不认识的种类跳过。
//! 状态文件损坏时从 `aigit events --since 0` 静默重放重建拆分任务，不重发历史提醒。

use crate::aigit;
use crate::config::Config;
use crate::git::Repo;
use crate::remind::{self, DirCache, Look};
use crate::state::{self, ChangeRec, Locked, State};
use crate::{Result, hot, live};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet, HashMap};

const DAY: i64 = 86_400;
/// 热度至少留这么多天，`aigit-bigfile.days` 更长时按它。
const KEEP_DAYS: i64 = 90;
/// 每处理这么多条事件中途落一次盘，避免超大批次超时后前功尽弃。
const CHECKPOINT_EVERY: usize = 50;
const REPLAY_PAGE: usize = 1000;

/// 和 apply_event 一起维护，未订阅的事件由投递方跳过。
pub const KINDS: &[&str] = &[
    "version",
    "conflict_found",
    "conflict_cleared",
    "enqueued",
    "landed",
    "main_advanced",
    "closed",
];

struct Event {
    seq: i64,
    raw: Value,
    conflict_paths: BTreeSet<String>,
}

impl Event {
    fn relevant(&self) -> bool {
        self.raw["kind"]
            .as_str()
            .is_some_and(|kind| KINDS.contains(&kind))
    }

    fn new(mut raw: Value) -> Self {
        let mut conflict_paths = BTreeSet::new();
        if raw["kind"] == "conflict_found"
            && let Some(Value::Array(paths)) = raw.get_mut("data").and_then(|d| d.get_mut("paths"))
        {
            for item in std::mem::take(paths) {
                if let Value::String(path) = item {
                    conflict_paths.insert(path);
                }
            }
        }
        Self {
            seq: raw["seq"].as_i64().unwrap_or(0),
            raw,
            conflict_paths,
        }
    }
}

#[derive(Default)]
struct BatchCache {
    versions: HashMap<String, Option<(String, String)>>,
    dirs: DirCache,
    looks: HashMap<(String, String), Look>,
}

fn clone_look(look: &Look) -> Look {
    Look {
        paths: look.paths.clone(),
        crossed: look.crossed.clone(),
        grown: look.grown.clone(),
    }
}

impl BatchCache {
    /// 拿状态锁之前，为本批输入的 `version` 事件按 `(base, version)` 预计算只读 Git 差分，
    /// 批内同键只算一次，避免慢 `git diff-tree` 占用 `state.lock`。
    fn precompute_versions(&mut self, repo: &Repo, cfg: &Config, incoming: &[Event]) {
        for ev in incoming {
            if ev.seq <= 0 || ev.raw["kind"] != "version" {
                continue;
            }
            let data = &ev.raw["data"];
            let (Some(version), Some(base)) = (data["version"].as_str(), data["base"].as_str())
            else {
                continue;
            };
            let key = (base.to_string(), version.to_string());
            self.looks
                .entry(key)
                .or_insert_with(|| remind::look(repo, cfg, base, version).unwrap_or_default());
        }
    }

    fn look(&mut self, repo: &Repo, cfg: &Config, base: &str, version: &str) -> Look {
        let key = (base.to_string(), version.to_string());
        let cached = self
            .looks
            .entry(key)
            .or_insert_with(|| remind::look(repo, cfg, base, version).unwrap_or_default());
        clone_look(cached)
    }

    fn change_version(&mut self, repo: &Repo, change: &str) -> Option<(String, String)> {
        self.versions
            .entry(change.to_string())
            .or_insert_with(|| aigit::change_version(repo, change))
            .clone()
    }
}

pub fn handle(repo: &Repo, input: &str) -> Result<()> {
    let mut incoming: Vec<Event> = input
        .lines()
        .filter_map(|l| serde_json::from_str(l.trim()).ok())
        .map(Event::new)
        .filter(Event::relevant)
        .collect();
    // 未更新登记的仓库还会发送其他事件。直接调用的空批仍用来恢复损坏的状态。
    if incoming.is_empty() && !input.trim().is_empty() {
        return Ok(());
    }
    let cfg = Config::load(repo)?;
    let stop_before = incoming.iter().map(|ev| ev.seq).filter(|&s| s > 0).min();

    // 正常投递和损坏重放共用同一批输入；先在锁外预计算 version 的只读差分，
    // 拿锁后再按盘上的最新游标判重，过期事件完全跳过。
    let mut cache = BatchCache::default();
    cache.precompute_versions(repo, &cfg, &incoming);
    let mut locked = state::lock(repo)?;
    if locked.quarantined {
        replay_history(repo, &cfg, &mut locked, stop_before, &mut cache)?;
    }

    let mut latest: BTreeMap<String, Look> = BTreeMap::new();
    let mut today = 0;
    let mut processed = 0usize;
    for ev in &mut incoming {
        if apply_event(
            repo,
            &cfg,
            &mut locked.state,
            ev,
            &mut latest,
            &mut cache,
            &mut today,
            false,
            None,
        ) {
            processed += 1;
            if processed.is_multiple_of(CHECKPOINT_EVERY) && latest.is_empty() {
                locked.save()?;
            }
        }
    }
    flush_all(
        repo,
        &cfg,
        &mut locked.state.changes,
        &mut latest,
        &mut cache,
    );
    live::reconcile_live(repo, &cfg, &mut locked.state.changes, None);
    if today > 0 {
        locked.state.prune(today, KEEP_DAYS.max(cfg.days as i64));
    }
    locked.save()
}

/// 状态文件损坏后从中心历史事件静默重放：重建拆分待办与热度，不重发历史 `--text`，
/// 并对已缩回或消失的文件补发 `--clear` 避免孤儿 `--todo`。
fn replay_history(
    repo: &Repo,
    cfg: &Config,
    locked: &mut Locked,
    stop_before: Option<i64>,
    cache: &mut BatchCache,
) -> Result<()> {
    let mut since = locked.state.seq;
    let mut latest: BTreeMap<String, Look> = BTreeMap::new();
    let mut today = 0;
    let mut replay_cleared: BTreeSet<(String, String)> = BTreeSet::new();
    // 完整历史重放完成并做完幂等 `--clear` 之前不写 `state.json`，避免中途退出留下空/半成品。
    loop {
        let Some(page) = aigit::events_since(repo, since, REPLAY_PAGE) else {
            return crate::err("aigit", "无法从中心读取历史事件以重建状态");
        };
        if page.is_empty() {
            break;
        }
        let full = page.len() == REPLAY_PAGE;
        let mut hit_stop = false;
        for mut ev in page.into_iter().map(Event::new) {
            let seq = ev.seq;
            if stop_before.is_some_and(|limit| seq >= limit) {
                hit_stop = true;
                break;
            }
            if seq > since {
                since = seq;
            }
            if !ev.relevant() {
                continue;
            }
            apply_event(
                repo,
                cfg,
                &mut locked.state,
                &mut ev,
                &mut latest,
                cache,
                &mut today,
                true,
                Some(&mut replay_cleared),
            );
        }
        if hit_stop || !full {
            break;
        }
    }
    if let Ok(Some(main)) = repo.main_or_head() {
        remind::split_done_on_main(
            repo,
            cfg,
            &mut locked.state.changes,
            None,
            None,
            &main,
            Some(&mut replay_cleared),
        );
    }
    live::reconcile_live(
        repo,
        cfg,
        &mut locked.state.changes,
        Some(&mut replay_cleared),
    );
    // 仍挂着的拆分待办不撤，其余在历史重放里已经缩回的补发一次幂等 `--clear`。
    let still_live: BTreeSet<(String, String)> = locked
        .state
        .changes
        .values()
        .filter_map(|rec| {
            let dir = rec.dir.as_deref()?;
            Some(
                rec.live_splits()
                    .map(move |(p, _)| (dir.to_string(), aigit::split_key(p))),
            )
        })
        .flatten()
        .collect();
    for (dir, key) in replay_cleared {
        if !still_live.contains(&(dir.clone(), key.clone())) {
            aigit::clear(repo, &dir, &key);
        }
    }
    if today > 0 {
        locked.state.prune(today, KEEP_DAYS.max(cfg.days as i64));
    }
    locked.save()
}

#[allow(clippy::too_many_arguments)]
fn apply_event(
    repo: &Repo,
    cfg: &Config,
    st: &mut State,
    event: &mut Event,
    latest: &mut BTreeMap<String, Look>,
    cache: &mut BatchCache,
    today: &mut i64,
    silent: bool,
    replay_cleared: Option<&mut BTreeSet<(String, String)>>,
) -> bool {
    if event.seq <= st.seq {
        return false;
    }
    st.seq = event.seq;
    let ev = &event.raw;
    let day = ev["time"].as_i64().unwrap_or_else(crate::now) / DAY;
    *today = (*today).max(day);
    let change = ev["change"].as_str().unwrap_or("").to_string();
    let data = &ev["data"];
    match ev["kind"].as_str().unwrap_or("") {
        "version" => handle_version(
            repo,
            cfg,
            st,
            &change,
            data,
            day,
            latest,
            cache,
            silent,
            replay_cleared,
        ),
        "conflict_found" => hot::conflict_found(
            repo,
            cfg,
            st,
            &change,
            data["with"].as_str(),
            std::mem::take(&mut event.conflict_paths),
            day,
        ),
        "conflict_cleared" => {
            st.pairs
                .remove(&state::pair_key(&change, data["with"].as_str()));
        }
        "enqueued" => {
            if change.is_empty() || !data["reverts"].is_null() || !data["to"].is_null() {
                return true;
            }
            let Some(version) = data["version"].as_str().filter(|v| !v.is_empty()) else {
                return true;
            };
            handle_enqueued(repo, cfg, st, &change, version, latest, cache, silent);
        }
        "landed" => {
            if let Some(main) = data["main"].as_str() {
                remind::split_done_on_main(
                    repo,
                    cfg,
                    &mut st.changes,
                    Some(change.as_str()),
                    None,
                    main,
                    replay_cleared,
                );
            }
        }
        "main_advanced" => {
            if let Some(main) = data["to"].as_str() {
                remind::split_done_on_main(
                    repo,
                    cfg,
                    &mut st.changes,
                    None,
                    data["from"].as_str(),
                    main,
                    replay_cleared,
                );
            }
        }
        "closed" => handle_closed(repo, cfg, st, &change, ev, latest, silent),
        _ => {}
    }
    true
}

#[allow(clippy::too_many_arguments)]
fn handle_version(
    repo: &Repo,
    cfg: &Config,
    st: &mut State,
    change: &str,
    data: &Value,
    day: i64,
    latest: &mut BTreeMap<String, Look>,
    cache: &mut BatchCache,
    silent: bool,
    replay_cleared: Option<&mut BTreeSet<(String, String)>>,
) {
    let (Some(version), Some(base)) = (data["version"].as_str(), data["base"].as_str()) else {
        return;
    };
    // 读不出来的版本（对象没了）不挡后面的事件，只是这一版不提醒。
    let look = cache.look(repo, cfg, base, version);
    let rec = st.changes.entry(change.to_string()).or_default();
    rec.closed = None;
    rec.version = version.to_string();
    rec.base = base.to_string();
    rec.paths = look.paths.clone();
    rec.crossed = look.crossed.clone();
    let paths = look.paths.clone();
    remind::split_done_elsewhere(
        repo,
        cfg,
        &mut st.changes,
        change,
        base,
        version,
        &paths,
        replay_cleared,
    );
    if !silent {
        latest.insert(change.to_string(), look);
    }
    hot::count_busy(st, &paths, day);
}

fn handle_closed(
    repo: &Repo,
    cfg: &Config,
    st: &mut State,
    change: &str,
    ev: &Value,
    latest: &mut BTreeMap<String, Look>,
    silent: bool,
) {
    latest.remove(change);
    if let Some(rec) = st.changes.get_mut(change) {
        if !silent {
            remind::closed(repo, rec);
        }
        rec.notices.clear();
        rec.paths.clear();
        rec.crossed.clear();
        rec.closed = Some(ev["time"].as_i64().unwrap_or_else(crate::now));
        if !silent && rec.live_splits().next().is_some() {
            let main = repo.main_or_head().ok().flatten();
            let live_dir = rec
                .dir
                .as_deref()
                .map(std::path::Path::new)
                .filter(|d| d.is_dir())
                .map(std::path::Path::to_path_buf);
            let done: Vec<String> = rec
                .live_splits()
                .filter(|(p, _)| {
                    !live::split_still_valid(
                        repo,
                        cfg,
                        rec,
                        live_dir.as_deref(),
                        main.as_deref(),
                        p,
                    )
                })
                .map(|(p, _)| p.clone())
                .collect();
            for path in done {
                remind::clear_split(repo, rec, &path, None);
            }
        }
        if rec.live_splits().next().is_none() {
            st.changes.remove(change);
        }
    }
    forget_closed(st);
    st.pairs
        .retain(|k, _| !k.split('|').any(|side| side == change));
}

fn flush_all(
    repo: &Repo,
    cfg: &Config,
    changes: &mut BTreeMap<String, ChangeRec>,
    latest: &mut BTreeMap<String, Look>,
    cache: &mut BatchCache,
) {
    let ids: Vec<String> = latest.keys().cloned().collect();
    for change in ids {
        flush(repo, cfg, changes, &change, latest, cache);
    }
}

/// 按这个改动在这一批里最新的一版更新夹带附注。
fn flush(
    repo: &Repo,
    cfg: &Config,
    changes: &mut BTreeMap<String, ChangeRec>,
    change: &str,
    latest: &mut BTreeMap<String, Look>,
    cache: &mut BatchCache,
) {
    if let (Some(rec), Some(look)) = (changes.get_mut(change), latest.remove(change)) {
        remind::update(repo, cfg, change, rec, &look, &mut cache.dirs);
    }
}

/// 处理 `enqueued`：即使这个改动在安装插件或状态重建之前就已存在，也从中心/父提交补齐并提醒拆分。
#[allow(clippy::too_many_arguments)]
fn handle_enqueued(
    repo: &Repo,
    cfg: &Config,
    st: &mut State,
    change: &str,
    version: &str,
    latest: &mut BTreeMap<String, Look>,
    cache: &mut BatchCache,
    silent: bool,
) {
    if !silent {
        flush(repo, cfg, &mut st.changes, change, latest, cache);
    }
    let (crossed, check_commit) =
        if let Some(rec) = st.changes.get(change).filter(|r| r.version == version) {
            (rec.crossed.clone(), version.to_string())
        } else {
            let current = cache.change_version(repo, change);
            let is_latest = current.as_ref().is_some_and(|(v, _)| v == version);
            let fallback_ver = current
                .as_ref()
                .map(|(v, _)| v.clone())
                .or_else(|| {
                    st.changes
                        .get(change)
                        .filter(|r| !r.version.is_empty())
                        .map(|r| r.version.clone())
                })
                .unwrap_or_else(|| version.to_string());
            let base = current
                .filter(|(v, _)| v == version)
                .map(|(_, b)| b)
                .or_else(|| repo.commit(&format!("{version}^1")).ok().flatten());
            let crossed = match base {
                Some(base) => {
                    let look = cache.look(repo, cfg, &base, version);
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
            };
            (crossed, fallback_ver)
        };
    if let Some(rec) = st.changes.get_mut(change) {
        remind::split_on_land(
            repo,
            cfg,
            change,
            rec,
            &crossed,
            &check_commit,
            &mut cache.dirs,
            silent,
        );
    }
}

/// 关掉的改动最多留这么多个，最早关掉的先丢。
fn forget_closed(st: &mut State) {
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
