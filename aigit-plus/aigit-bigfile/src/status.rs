//! `aigit bigfile status`：热点文件、现在适不适合拆、没交出去的话。
//!
//! 先按撞上的次数排；过了提醒线但没撞过的排在后面，按行数排。

use crate::aigit;
use crate::config::Config;
use crate::files::{Over, is_regular, line_counts, skipped_path};
use crate::git::Repo;
use crate::hot;
use crate::state::State;
use crate::{Result, list, state, text};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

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
    let over = lines.map_or(Over::None, |n| Over::of(n, limits));
    let heat = hot::heat(state, path, since_day);
    let touching: Vec<&String> = active
        .iter()
        .filter(|(_, paths)| paths.contains(path))
        .map(|(id, _)| id)
        .collect();
    let advice = match (heat.kind, over) {
        (Some(kind), _) => hot::advice(kind),
        (None, Over::Max) => "过了必须拆的上限，按事情拆成几个文件",
        (None, _) if heat.conflicts > 0 => "撞上了但归不了类，看看是不是一个文件装了几件事",
        (None, _) => "还没撞过，行数只当早期信号",
    };
    let regions: Vec<Value> = (heat.regions.iter())
        .map(|(r, n)| json!({"region": r, "conflicts": n}))
        .collect();
    json!({
        "path": path, "lines": lines, "doc": cfg.is_doc(path),
        "over": over.name(), "warn": limits.warn, "max": limits.max,
        "busy": heat.busy, "conflicts": heat.conflicts,
        "with_main": heat.with_main, "inserts": heat.inserts,
        "kind": heat.kind, "advice": advice, "regions": regions,
        "ready": touching.is_empty(), "touching": touching,
    })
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
    let mut out = BTreeMap::new();
    for (e, n) in entries.into_iter().zip(line_counts(repo, &oids)?) {
        if let Some(n) = n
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
    Ok(line_counts(repo, &[e.oid])?.pop().flatten())
}

pub fn collect(repo: &Repo) -> Result<Value> {
    let cfg = Config::load(repo)?;
    let state = state::read(repo)?;
    let since_day = cfg.since_day();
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
    let active = active_changes(repo, &state);
    let mut rows = Vec::new();
    for path in paths {
        let lines = match (big.get(&path), &main) {
            (Some(n), _) => Some(*n),
            (None, Some(c)) => lines_on(repo, &cfg, c, &path)?,
            (None, None) => None,
        };
        rows.push(row(&cfg, &state, &active, &path, lines, since_day));
    }
    let number = |r: &Value, key: &str| r[key].as_u64().unwrap_or(0);
    rows.sort_by(|a, b| {
        let more = |key| number(b, key).cmp(&number(a, key));
        more("conflicts")
            .then(more("lines"))
            .then(a["path"].as_str().cmp(&b["path"].as_str()))
    });
    let mut held = Vec::new();
    for (id, c) in &state.changes {
        let splits = c.kept_splits().map(|(p, n)| (aigit::split_key(p), n));
        let unsent = c.notice.iter().filter(|n| !n.sent);
        let main_note = unsent.map(|n| (aigit::KEY.to_string(), n));
        for (key, n) in main_note.chain(splits) {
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
    let total: u64 = rows.iter().map(|r| number(r, "conflicts")).sum();
    let inserts: u64 = rows.iter().map(|r| number(r, "inserts")).sum();
    Ok(json!({
        "ok": true,
        "installed": repo.on_event(crate::NAME)?,
        "main": main,
        "days": cfg.days,
        "limits": {"warnLines": cfg.code.warn, "maxLines": cfg.code.max,
                   "docWarnLines": cfg.doc.warn, "docMaxLines": cfg.doc.max},
        "conflicts": total,
        "inserts": inserts,
        "files": rows,
        "alarms": [],
        "held": held,
        "recovered": state.recovered,
    }))
}

pub fn render(report: &Value) -> String {
    let installed = if report["installed"] == true {
        "已登记"
    } else {
        "没登记（aigit bigfile install）"
    };
    let mut out = vec![format!(
        "aigit-bigfile：{installed}，最近 {} 天",
        report["days"]
    )];
    let files = list(&report["files"]);
    if files.is_empty() {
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
        if touching.is_empty() {
            out.push("  现在适合拆：没有在途的改动碰它（aigit bigfile task 出任务）".into());
        } else {
            let ids: Vec<&str> = touching
                .iter()
                .map(text)
                .map(|t| &t[..8.min(t.len())])
                .collect();
            out.push(format!("  正在改它的改动：{}", ids.join("、")));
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
        out.push(format!(
            "没交出去的话（{dir}，{reason}）：
{said}"
        ));
    }
    if report["recovered"].is_i64() {
        out.push("状态文件读不出来，从头记过（旧的挪成了 state.json.bad）。".into());
    }
    out.join(
        "
",
    )
}

pub fn kind_words(kind: &str) -> &'static str {
    match kind {
        hot::TAIL => "撞在文件末尾，两边都只是往后加",
        hot::SAME => "反复撞在同一段",
        _ => "散在各处",
    }
}
