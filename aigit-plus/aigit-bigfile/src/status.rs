//! `aigit bigfile status`：热点文件、现在适不适合拆、没交出去的话。
//!
//! 先按撞上的次数排；过了提醒线但没撞过的排在后面，按行数排。
//! 主干大文件与热点文件行数按 `(main_commit, 配置指纹)` 缓存在 `bigfile/scan-cache.json`，
//! 首次扫描按文件类型各自最低字节阈值过滤并单次批量读对象，避免大仓撞 2 秒超时。

use crate::aigit;
use crate::config::Config;
use crate::files::{Over, line_counts, should_count, skipped_path};
use crate::git::{Change, Repo};
use crate::state::State;
use crate::{Result, hot, list, live, state, text};
use aigit_plugin_kit::short_id;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::Write;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

pub use crate::files::lines_on;

const SCAN_CACHE_FORMAT: u32 = 2;
const SCAN_CACHE_FILE: &str = "scan-cache.json";
static NEXT_CACHE_TMP: AtomicU64 = AtomicU64::new(0);

type ScanResult = (BTreeMap<String, u64>, BTreeMap<String, Option<u64>>);

#[derive(Debug, Default, Serialize, Deserialize)]
struct ScanCache {
    format: u32,
    commit: String,
    config_key: String,
    big: BTreeMap<String, u64>,
    checked: BTreeMap<String, Option<u64>>,
}

/// 从中心核对此刻真正还开着且未落地的改动各自碰了哪些文件。
/// 中心查不到时退回状态缓存里未关掉的改动。
pub fn active_changes(repo: &Repo, state: &State) -> BTreeMap<String, BTreeSet<String>> {
    if let Some(open) = aigit::open_changes(repo) {
        let mut active = BTreeMap::new();
        for c in open {
            let paths = if let Some(rec) = state
                .changes
                .get(&c.id)
                .filter(|r| r.closed.is_none() && r.version == c.version && r.base == c.base)
            {
                rec.paths.clone()
            } else {
                repo.diff(&c.base, &c.version)
                    .unwrap_or_default()
                    .into_iter()
                    .map(|d| d.path)
                    .collect()
            };
            active.insert(c.id, paths);
        }
        return active;
    }
    state
        .changes
        .iter()
        .filter(|(_, c)| c.closed.is_none())
        .map(|(id, c)| (id.clone(), c.paths.clone()))
        .collect()
}

/// 一个文件的一行：主干上的行数（`None` 是主干上没有，给 `null`）、过了哪条线，
/// 加上最近几天的热度：同时在改它的最多几个改动（`busy`），撞上几次、其中和主干撞的、
/// 两边都只插了几行的各几次，多半撞在哪一类（`kind`），撞得多的段落，正在改它的改动。
pub fn row(
    cfg: &Config,
    state: &State,
    active: &BTreeMap<String, BTreeSet<String>>,
    path: &str,
    lines: Option<u64>,
    since_day: i64,
) -> Value {
    let limits = cfg.limits(path);
    let is_doc = cfg.is_doc(path);
    let over = lines.map_or(Over::None, |n| Over::of(n, limits));
    let heat = hot::heat(state, path, since_day);
    let touching: Vec<&String> = active
        .iter()
        .filter(|(_, paths)| paths.contains(path))
        .map(|(id, _)| id)
        .collect();
    let small = hot::is_small(lines, limits, is_doc, over);
    let (advice, suggest_split) = hot::decide_advice(heat.kind, over, lines, small, heat.conflicts);
    let regions: Vec<Value> = (heat.regions.iter())
        .map(|(r, n)| json!({"region": r, "conflicts": n}))
        .collect();
    json!({
        "path": path, "lines": lines, "doc": is_doc,
        "over": over.name(), "warn": limits.warn, "max": limits.max,
        "busy": heat.busy, "conflicts": heat.conflicts,
        "with_main": heat.with_main, "inserts": heat.inserts,
        "kind": heat.kind, "advice": advice, "suggest_split": suggest_split,
        "regions": regions, "ready": touching.is_empty(), "touching": touching,
    })
}

/// 主干上过了提醒线的文件和行数：按文件类型各自的最低线过滤字节大小（源码 600B、文档 200B）。
pub fn big_files(repo: &Repo, cfg: &Config, commit: &str) -> Result<BTreeMap<String, u64>> {
    if cfg.lowest().is_none() {
        return Ok(BTreeMap::new());
    }
    let (big, _) = scan_main(repo, cfg, commit, &BTreeSet::new())?;
    Ok(big)
}

fn read_scan_cache(
    repo: &Repo,
    commit: &str,
    config_key: &str,
) -> Option<(ScanCache, Vec<Change>)> {
    let bytes = fs::read(repo.state_dir.join(SCAN_CACHE_FILE)).ok()?;
    let cache: ScanCache = serde_json::from_slice(&bytes).ok()?;
    if cache.format != SCAN_CACHE_FORMAT || cache.config_key != config_key {
        return None;
    }
    if cache.commit == commit {
        return Some((cache, Vec::new()));
    }
    // 缓存只记录完整对象号。旧提交已不可读时从本次提交重新扫描。
    if !matches!(cache.commit.len(), 40 | 64)
        || !cache.commit.bytes().all(|b| b.is_ascii_hexdigit())
    {
        return None;
    }
    let changes = repo.diff(&cache.commit, commit).ok()?;
    Some((cache, changes))
}

/// 尽力写缓存；`bigfile/` 目录尚未建立或只读场景下不写盘，绝不在只读 `status` 里建目录。
fn write_scan_cache(repo: &Repo, cache: &ScanCache) {
    if !repo.state_dir.is_dir() {
        return;
    }
    let tmp = repo.state_dir.join(format!(
        "{SCAN_CACHE_FILE}.{}.{}.tmp",
        std::process::id(),
        NEXT_CACHE_TMP.fetch_add(1, Ordering::Relaxed)
    ));
    let ok = (|| -> std::io::Result<()> {
        let mut f = File::create(&tmp)?;
        let bytes = serde_json::to_vec(cache).map_err(std::io::Error::other)?;
        f.write_all(&bytes)?;
        Ok(())
    })()
    .is_ok();
    if !ok || fs::rename(&tmp, repo.state_dir.join(SCAN_CACHE_FILE)).is_err() {
        let _ = fs::remove_file(&tmp);
    }
}

/// 同一份设置下，主干前进只重数两棵树之间变化的文件。
/// 有新的热点时还要补查它在主干上的行数，即使这个文件本身没有变。
fn scan_main(
    repo: &Repo,
    cfg: &Config,
    commit: &str,
    hot_paths: &BTreeSet<String>,
) -> Result<ScanResult> {
    let config_key = cfg.scan_fingerprint();
    let (mut cache, changes) = read_scan_cache(repo, commit, &config_key).unwrap_or_default();
    let mut pending = BTreeMap::new();
    for change in changes {
        let path = change.path;
        cache.big.remove(&path);
        cache.checked.remove(&path);
        let hot = hot_paths.contains(&path);
        if hot {
            // 已删除、改成链接或二进制的热点，行数是 null。
            cache.checked.insert(path.clone(), None);
        }
        if should_count(cfg, &change.new_mode, &path)
            && (hot || Config::min_limit(cfg.limits(&path)).is_some())
        {
            pending.insert(path, change.new_oid);
        }
    }
    let missing: Vec<_> = hot_paths
        .iter()
        .filter(|path| !cache.big.contains_key(*path) && !cache.checked.contains_key(*path))
        .cloned()
        .collect();
    if cache.commit == commit && missing.is_empty() {
        return Ok((cache.big, cache.checked));
    }
    // 缓存随主干向前复用，窗口之外的热点不再需要保留。
    cache.checked.retain(|path, _| hot_paths.contains(path));
    let entries = if cache.commit.is_empty() && cfg.lowest().is_some() {
        repo.ls_tree(commit)?
    } else {
        repo.entries_for(commit, &missing)?
    };
    for path in missing {
        cache.checked.insert(path, None);
    }
    for entry in entries {
        if should_count(cfg, &entry.mode, &entry.path)
            && (hot_paths.contains(&entry.path)
                || Config::min_limit(cfg.limits(&entry.path)).is_some_and(|min| entry.size > min))
        {
            pending.insert(entry.path, entry.oid);
        }
    }
    let (paths, oids): (Vec<_>, Vec<_>) = pending.into_iter().unzip();
    for (path, lines) in paths.into_iter().zip(line_counts(repo, &oids)?) {
        if let Some(n) = lines
            && Over::of(n, cfg.limits(&path)) != Over::None
        {
            cache.checked.remove(&path);
            cache.big.insert(path, n);
        } else if hot_paths.contains(&path) {
            cache.checked.insert(path, lines);
        }
    }
    cache.format = SCAN_CACHE_FORMAT;
    cache.commit = commit.to_string();
    cache.config_key = config_key;
    write_scan_cache(repo, &cache);
    Ok((cache.big, cache.checked))
}

fn ranking(repo: &Repo, cfg: &Config, state: &State, main: Option<&str>) -> Result<Vec<Value>> {
    let since_day = cfg.since_day();
    let mut hot_paths: BTreeSet<String> = BTreeSet::new();
    for (path, rec) in &state.files {
        if !skipped_path(cfg, path) && rec.hits.iter().any(|h| h.day >= since_day) {
            hot_paths.insert(path.clone());
        }
    }
    let (big, checked) = match main {
        Some(c) => scan_main(repo, cfg, c, &hot_paths)?,
        None => (BTreeMap::new(), BTreeMap::new()),
    };
    let mut paths: BTreeSet<String> = big.keys().cloned().collect();
    paths.extend(hot_paths);
    if paths.is_empty() {
        return Ok(Vec::new());
    }
    let active = active_changes(repo, state);
    let mut rows = Vec::new();
    for path in paths {
        let lines = big
            .get(&path)
            .copied()
            .or_else(|| checked.get(&path).copied().flatten());
        rows.push(row(cfg, state, &active, &path, lines, since_day));
    }
    rows.sort_by(|a, b| {
        let more = |key| number(b, key).cmp(&number(a, key));
        more("conflicts")
            .then(more("lines"))
            .then(a["path"].as_str().cmp(&b["path"].as_str()))
    });
    Ok(rows)
}

fn number(row: &Value, key: &str) -> u64 {
    row[key].as_u64().unwrap_or(0)
}

pub fn collect(repo: &Repo) -> Result<Value> {
    answer(repo, false)
}

/// 总状态和网页只取登记与提醒。没交出去的话始终按文件现状核对。
pub fn answer(repo: &Repo, summary: bool) -> Result<Value> {
    let (cfg, reg) = Config::load_with_registration(repo)?;
    let state = state::read(repo)?;
    let needs_main = !summary
        || state
            .changes
            .values()
            .any(|c| c.closed.is_some() && c.kept_splits().next().is_some());
    let main = if needs_main {
        repo.main_or_head()?
    } else {
        None
    };
    let mut held = Vec::new();
    for (id, c) in &state.changes {
        let live_dir = c.dir.as_deref().map(Path::new).filter(|d| d.is_dir());
        let per_file = c
            .notices
            .iter()
            .filter(|(p, n)| !n.sent && live::notice_still_valid(repo, &cfg, c, live_dir, p, n))
            .map(|(p, n)| (aigit::notice_key(p), n));
        let splits = c
            .kept_splits()
            .filter(|(p, _)| live::split_still_valid(repo, &cfg, c, live_dir, main.as_deref(), p))
            .map(|(p, n)| (aigit::split_key(p), n));
        for (key, n) in per_file.chain(splits) {
            held.push(json!({
                "change": id,
                "dir": c.dir,
                "key": key,
                "todo": n.todo,
                "paths": n.paths,
                "text": n.text,
                "reason": n.reason,
                "since": n.since,
            }));
        }
    }
    let mut report = json!({
        "ok": true,
        "installed": reg.complete,
        "registration": reg.to_json(),
        "days": cfg.days,
        "alarms": [],
        "held": held,
        "recovered": state.recovered,
    });
    if !summary {
        let rows = ranking(repo, &cfg, &state, main.as_deref())?;
        report["main"] = json!(main);
        report["limits"] = json!({"warnLines": cfg.code.warn, "maxLines": cfg.code.max,
                                 "docWarnLines": cfg.doc.warn, "docMaxLines": cfg.doc.max});
        report["conflicts"] = json!(rows.iter().map(|r| number(r, "conflicts")).sum::<u64>());
        report["inserts"] = json!(rows.iter().map(|r| number(r, "inserts")).sum::<u64>());
        report["files"] = Value::Array(rows);
    }
    Ok(report)
}

pub fn render(report: &Value) -> String {
    let installed = aigit_plugin_kit::aigit::format_registration_from_json(&report["registration"])
        .unwrap_or_else(|| {
            if report["installed"] == true {
                "已登记".to_string()
            } else {
                "没登记（aigit bigfile install）".to_string()
            }
        });
    let mut out = vec![format!(
        "aigit-bigfile：{installed}，最近 {} 天",
        report["days"]
    )];
    let files = list(&report["files"]);
    if report["files"].is_array() && files.is_empty() {
        out.push("没有热点文件，也没有过了提醒线的文件。".into());
    }
    for f in files {
        let lines = f["lines"]
            .as_u64()
            .map_or("主干上没有".to_string(), |n| format!("{n} 行"));
        let mut head = format!("- {}：{lines}", text(&f["path"]));
        match f["over"].as_str() {
            Some("max") => head.push_str("，过了必须拆的上限"),
            Some(_) => head.push_str("，过了提醒线"),
            None => {}
        }
        let (busy, conflicts) = (&f["busy"], &f["conflicts"]);
        head.push_str(&format!("；同时在改最多 {busy} 个，撞上 {conflicts} 次"));
        if let Some(k) = f["kind"].as_str() {
            head.push_str(&format!("，多半{}", kind_words(k)));
        }
        out.push(head);
        out.push(format!("  改法：{}", text(&f["advice"])));
        let touching = list(&f["touching"]);
        if !touching.is_empty() {
            let ids: Vec<&str> = touching.iter().map(text).map(short_id).collect();
            out.push(format!("  正在改它的改动：{}", ids.join("、")));
        } else if f["suggest_split"] == true {
            out.push("  现在适合拆：没有在途的改动碰它（aigit bigfile task 出任务）".into());
        }
    }
    let total = report["conflicts"].as_u64().unwrap_or(0);
    if total > 0 {
        let inserts = &report["inserts"];
        out.push(format!(
            "撞上共 {total} 次，其中两边都只在同一处插了几行的 {inserts} 次。"
        ));
    }
    for n in list(&report["held"]) {
        let dir = n["dir"].as_str().unwrap_or("找不到工作目录");
        let (reason, said) = (text(&n["reason"]), text(&n["text"]));
        out.push(format!("没交出去的话（{dir}，{reason}）：\n{said}"));
    }
    if report["recovered"].is_i64() {
        out.push("状态文件读不出来，从头记过（旧的挪成了 state.json.bad）。".into());
    }
    out.join("\n")
}

pub fn kind_words(kind: &str) -> &'static str {
    match kind {
        hot::TAIL => "撞在文件末尾，两边都只是往后加",
        hot::SAME => "反复撞在同一段",
        _ => "散在各处",
    }
}
