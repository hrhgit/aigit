//! `aigit bigfile status`：热点文件、现在适不适合拆、没交出去的话。
//!
//! 先按撞上的次数排；过了提醒线但没撞过的排在后面，按行数排。

use crate::config::Config;
use crate::files::{Over, count_lines, is_regular, skipped_path};
use crate::git::Repo;
use crate::hot::{self, Heat};
use crate::state::State;
use crate::{Result, now, state};
use serde::Serialize;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Serialize)]
pub struct FileRow {
    pub path: String,
    /// 主干上的行数；主干上没有这个文件时是 `null`。
    pub lines: Option<u64>,
    pub doc: bool,
    /// 过了哪条线：`warn`、`max` 或 `null`。
    pub over: Option<&'static str>,
    pub warn: u64,
    pub max: u64,
    /// 最近几天同时在改它的改动最多几个。
    pub busy: u32,
    /// 最近几天撞上几次，其中和主干撞的、两边都只插了几行的各几次。
    pub conflicts: u32,
    pub with_main: u32,
    pub inserts: u32,
    /// 多半撞在哪一类：`tail`、`same`、`scattered`，没撞过或归不了类是 `null`。
    pub kind: Option<&'static str>,
    pub advice: String,
    /// 撞得多的段落。
    pub regions: Vec<Value>,
    /// 此刻没有在途的改动碰它。
    pub ready: bool,
    /// 正在改它的改动。
    pub touching: Vec<String>,
}

/// 一个文件的一行：主干上的行数（`None` 是主干上没有）加上热度。
pub fn row(cfg: &Config, state: &State, path: &str, lines: Option<u64>, since_day: i64) -> FileRow {
    let limits = cfg.limits(path);
    let over = lines.map_or(Over::None, |n| Over::of(n, limits));
    let heat: Heat = hot::heat(state, path, since_day);
    let touching: Vec<String> = state
        .changes
        .iter()
        .filter(|(_, c)| c.paths.contains(path))
        .map(|(id, _)| id.clone())
        .collect();
    let advice = match (heat.kind, over) {
        (Some(kind), _) => hot::advice(kind).to_string(),
        (None, Over::Max) => "过了必须拆的上限，按事情拆成几个文件".to_string(),
        (None, _) if heat.conflicts > 0 => {
            "撞上了但归不了类，看看是不是一个文件装了几件事".to_string()
        }
        (None, _) => "还没撞过，行数只当早期信号".to_string(),
    };
    FileRow {
        path: path.to_string(),
        lines,
        doc: cfg.is_doc(path),
        over: over.name(),
        warn: limits.warn,
        max: limits.max,
        busy: heat.busy,
        conflicts: heat.conflicts,
        with_main: heat.with_main,
        inserts: heat.inserts,
        kind: heat.kind,
        advice,
        regions: heat
            .regions
            .iter()
            .map(|(r, n)| json!({"region": r, "conflicts": n}))
            .collect(),
        ready: touching.is_empty(),
        touching,
    }
}

/// 主干上过了提醒线的文件和行数。只读大小够得上最低一条线的文件（一行至少一个字节）。
pub fn big_files(repo: &Repo, cfg: &Config, commit: &str) -> Result<BTreeMap<String, u64>> {
    let Some(lowest) = cfg.lowest() else {
        return Ok(BTreeMap::new());
    };
    let entries: Vec<_> = repo
        .ls_tree(commit)?
        .into_iter()
        .filter(|e| is_regular(&e.mode) && e.size > lowest && !skipped_path(cfg, &e.path))
        .collect();
    let oids: Vec<String> = entries.iter().map(|e| e.oid.clone()).collect();
    let blobs = repo.blobs(&oids)?;
    let mut out = BTreeMap::new();
    for (e, blob) in entries.into_iter().zip(blobs) {
        if let Some(n) = blob.as_deref().and_then(count_lines)
            && Over::of(n, cfg.limits(&e.path)) != Over::None
        {
            out.insert(e.path, n);
        }
    }
    Ok(out)
}

/// 主干上一个文件的行数；没有、跳过、二进制都是 `None`。
pub fn lines_on(repo: &Repo, cfg: &Config, commit: &str, path: &str) -> Result<Option<u64>> {
    let Some(e) = repo.entry(commit, path)? else {
        return Ok(None);
    };
    if !is_regular(&e.mode) || skipped_path(cfg, path) {
        return Ok(None);
    }
    Ok(repo
        .blobs(&[e.oid])?
        .pop()
        .flatten()
        .as_deref()
        .and_then(count_lines))
}

pub fn installed(repo: &Repo) -> Result<bool> {
    Ok(repo
        .config_all("aigit.onEvent")?
        .iter()
        .any(|v| v.trim() == "bigfile"))
}

pub fn collect(repo: &Repo) -> Result<Value> {
    let cfg = Config::load(repo)?;
    let state = state::read(repo)?;
    let since_day = now() / 86_400 - cfg.days as i64 + 1;
    let main = repo.main_or_head()?;
    let big = match &main {
        Some(c) => big_files(repo, &cfg, c)?,
        None => BTreeMap::new(),
    };
    let mut paths: BTreeSet<String> = big.keys().cloned().collect();
    for (path, rec) in &state.files {
        if !skipped_path(&cfg, path) && rec.hits.iter().any(|h| h.day >= since_day) {
            paths.insert(path.clone());
        }
    }
    let mut rows = Vec::new();
    for path in paths {
        let lines = match big.get(&path) {
            Some(n) => Some(*n),
            None => match &main {
                Some(c) => lines_on(repo, &cfg, c, &path)?,
                None => None,
            },
        };
        rows.push(row(&cfg, &state, &path, lines, since_day));
    }
    rows.sort_by(|a, b| {
        b.conflicts
            .cmp(&a.conflicts)
            .then(b.lines.unwrap_or(0).cmp(&a.lines.unwrap_or(0)))
            .then(a.path.cmp(&b.path))
    });
    let mut notices = Vec::new();
    for (id, c) in &state.changes {
        let splits = c
            .splits
            .iter()
            .filter(|(p, n)| c.crossed.contains_key(*p) && !n.sent)
            .map(|(p, n)| (crate::aigit::split_key(p), n));
        let main_note = c
            .notice
            .iter()
            .filter(|n| !n.sent)
            .map(|n| (crate::aigit::KEY.to_string(), n));
        for (key, n) in main_note.chain(splits) {
            notices.push(
                json!({"change": id, "dir": c.dir, "key": key, "interrupt": n.interrupt,
                "text": n.text, "reason": n.reason, "since": n.since}),
            );
        }
    }
    let total: u32 = rows.iter().map(|r| r.conflicts).sum();
    let inserts: u32 = rows.iter().map(|r| r.inserts).sum();
    Ok(json!({
        "ok": true,
        "installed": installed(repo)?,
        "main": main,
        "days": cfg.days,
        "limits": {"warnLines": cfg.code.warn, "maxLines": cfg.code.max,
                   "docWarnLines": cfg.doc.warn, "docMaxLines": cfg.doc.max},
        "conflicts": total,
        "inserts": inserts,
        "files": rows,
        "notices": notices,
        "recovered": state.recovered,
    }))
}

pub fn render(report: &Value) -> String {
    let mut out = vec![format!(
        "aigit-bigfile：{}，最近 {} 天",
        if report["installed"] == true {
            "已登记"
        } else {
            "没登记（aigit bigfile install）"
        },
        report["days"]
    )];
    let files = report["files"].as_array().cloned().unwrap_or_default();
    if files.is_empty() {
        out.push("没有热点文件，也没有过了提醒线的文件。".into());
    }
    for f in &files {
        let lines = f["lines"]
            .as_u64()
            .map_or("主干上没有".to_string(), |n| format!("{n} 行"));
        let mut head = format!("- {}：{lines}", f["path"].as_str().unwrap_or(""));
        if let Some(o) = f["over"].as_str() {
            head.push_str(if o == "max" {
                "，过了必须拆的上限"
            } else {
                "，过了提醒线"
            });
        }
        head.push_str(&format!(
            "；同时在改最多 {} 个，撞上 {} 次",
            f["busy"], f["conflicts"]
        ));
        if let Some(k) = f["kind"].as_str() {
            head.push_str(&format!("，多半{}", kind_words(k)));
        }
        out.push(head);
        out.push(format!("  改法：{}", f["advice"].as_str().unwrap_or("")));
        let touching = f["touching"].as_array().cloned().unwrap_or_default();
        if touching.is_empty() {
            out.push("  现在适合拆：没有在途的改动碰它（aigit bigfile task 出任务）".into());
        } else {
            let ids: Vec<String> = touching
                .iter()
                .filter_map(|t| t.as_str())
                .map(|t| t[..8.min(t.len())].to_string())
                .collect();
            out.push(format!("  正在改它的改动：{}", ids.join("、")));
        }
    }
    let total = report["conflicts"].as_u64().unwrap_or(0);
    if total > 0 {
        out.push(format!(
            "撞上共 {total} 次，其中两边都只在同一处插了几行的 {} 次。",
            report["inserts"]
        ));
    }
    for n in report["notices"].as_array().cloned().unwrap_or_default() {
        out.push(format!(
            "没交出去的话（{}，{}）：\n{}",
            n["dir"].as_str().unwrap_or("找不到工作目录"),
            n["reason"].as_str().unwrap_or(""),
            n["text"].as_str().unwrap_or("")
        ));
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
