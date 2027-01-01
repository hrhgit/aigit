//! 提醒 agent：看一版相对基线改过的文件，撑过上限的请它拆，本来就超又变长的请它别再加。
//!
//! 附注按文件拆键（`aigit-bigfile:notice:<路径>`）并按 `(路径, 类别)` 判重，避免行数小幅波动刷屏；
//! 远端工作目录（`dir_remote`）只计热度、不污染本机 `held`。

use crate::Result;
use crate::aigit;
use crate::config::Config;
use crate::files::{is_regular, line_counts, lines_on, should_count};
use crate::git::Repo;
use crate::live;
use crate::state::{ChangeRec, Notice};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::Path;

/// 一批事件里缓存的 `change -> 工作目录查询结果`，避免反复起 `aigit show`。
pub type DirCache = HashMap<String, std::result::Result<String, &'static str>>;

/// 一版相对基线看到的。
#[derive(Debug, Default)]
pub struct Look {
    /// 改过的全部文件（算热度用）。
    pub paths: BTreeSet<String>,
    /// 这次撑过上限的：路径 → （现在的行数，上限）。
    pub crossed: BTreeMap<String, (u64, u64)>,
    /// 本来就超、这次又变长的：路径 → （现在，原来，上限）。
    pub grown: BTreeMap<String, (u64, u64, u64)>,
}

/// 全是 0 的对象号：这一边没有这个文件。
fn absent(oid: &str) -> bool {
    oid.chars().all(|c| c == '0')
}

/// 比较 `base` 和 `version`。只读改过、又可能过线的文件。
pub fn look(repo: &Repo, cfg: &Config, base: &str, version: &str) -> Result<Look> {
    let mut out = Look::default();
    let mut candidates = Vec::new();
    for c in repo.diff(base, version)? {
        out.paths.insert(c.path.clone());
        let max = cfg.limits(&c.path).max;
        if max > 0 && !absent(&c.new_oid) && should_count(cfg, &c.new_mode, &c.path) {
            candidates.push((c, max));
        }
    }
    let oids: Vec<String> = candidates.iter().map(|(c, _)| c.new_oid.clone()).collect();
    let over: Vec<_> = candidates
        .into_iter()
        .zip(line_counts(repo, &oids)?)
        .filter_map(|((c, max), n)| n.filter(|&n| n > max).map(|n| (c, max, n)))
        .collect();
    let old_oids: Vec<String> = over
        .iter()
        .filter(|(c, _, _)| !absent(&c.old_oid) && is_regular(&c.old_mode))
        .map(|(c, _, _)| c.old_oid.clone())
        .collect();
    let old: BTreeMap<&String, Option<u64>> =
        old_oids.iter().zip(line_counts(repo, &old_oids)?).collect();
    for (c, max, lines) in over {
        let before = old.get(&c.old_oid).copied().flatten().unwrap_or(0);
        if before <= max {
            out.crossed.insert(c.path, (lines, max));
        } else if lines > before {
            out.grown.insert(c.path, (lines, before, max));
        }
    }
    Ok(out)
}

const SPLIT_HOW: &str =
    "只挪代码不改行为，对外的路径不变，每个文件都不超过上限，测试放到单独的文件里";

/// 单个文件这次撑过上限时的附注文字。
pub fn crossed_text(path: &str, lines: u64, max: u64) -> String {
    format!(
        "aigit-bigfile：这次的修改把 `{path}` 撑过了必须拆的上限（现在 {lines} 行，上限 {max} 行），请在收尾前按事情拆成几个文件（{SPLIT_HOW}）。"
    )
}

/// 单个文件本来就超限又变长时的附注文字。
pub fn grown_text(path: &str, lines: u64, before: u64, max: u64) -> String {
    format!(
        "aigit-bigfile：`{path}` 本来就超过上限，这次又变长了（现在 {lines} 行，原来 {before} 行，上限 {max} 行）。先不用拆（别人可能也在改它），请别再往里加，新东西放进别的文件或新文件。"
    )
}

/// 为撑过上限的一个文件要它办的话。
pub fn split_text(path: &str, lines: u64, max: u64) -> String {
    format!(
        "aigit-bigfile：`{path}` 现在 {lines} 行，过了上限 {max} 行，是这次的修改撑过去的。请在收尾前按事情把它拆成几个文件（{SPLIT_HOW}）。"
    )
}

fn resolve_dir(
    repo: &Repo,
    change: &str,
    rec: &mut ChangeRec,
    dirs: &mut DirCache,
) -> std::result::Result<String, &'static str> {
    let res = dirs
        .entry(change.to_string())
        .or_insert_with(|| aigit::dir_of(repo, change))
        .clone();
    match res {
        Ok(dir) => {
            rec.dir = Some(dir.clone());
            Ok(dir)
        }
        Err("dir_remote") => {
            rec.dir = None;
            Err("dir_remote")
        }
        Err("dir_gone") => {
            rec.dir = None;
            Err("dir_gone")
        }
        Err("dir_unknown") => {
            if let Some(d) = rec.dir.clone().filter(|d| Path::new(d).exists()) {
                Ok(d)
            } else {
                Err("dir_unknown")
            }
        }
        Err(other) => Err(other),
    }
}

/// 按最新的一版并核对文件此刻的内容更新每个文件的附注：
/// 核对后已不超限/不再变长的不发话并撤掉已挂着的附注和拆分待办；同文件同类别已送达时不因行数波动重发。
pub fn update(
    repo: &Repo,
    cfg: &Config,
    change: &str,
    rec: &mut ChangeRec,
    look: &Look,
    dirs: &mut DirCache,
) {
    let need_dir = !look.crossed.is_empty()
        || !look.grown.is_empty()
        || !rec.notices.is_empty()
        || rec.live_splits().next().is_some();
    let dir_res = need_dir.then(|| resolve_dir(repo, change, rec, dirs));
    if dir_res == Some(Err("dir_remote")) {
        return;
    }
    let live_dir = dir_res
        .as_ref()
        .and_then(|r| r.as_deref().ok())
        .map(Path::new)
        .filter(|d| d.is_dir());

    let (live_crossed, desired) = live::live_desired(repo, cfg, live_dir, &rec.version, look);
    rec.crossed = live_crossed;

    rec.notices = desired
        .into_iter()
        .map(|(path, (kind, text))| {
            (
                path,
                Notice {
                    text,
                    todo: false,
                    kind: Some(kind.into()),
                    reason: None,
                },
            )
        })
        .collect();
}

pub fn issues(changes: &BTreeMap<String, ChangeRec>) -> Vec<serde_json::Value> {
    let mut issues = vec![];
    for (id, rec) in changes {
        for (path, n) in rec.notices.iter().chain(rec.live_splits()) {
            issues.push(serde_json::json!({
                "key":if n.todo {aigit::split_key(path)} else {aigit::notice_key(path)},
                "about":{"change":id},"paths":[path],"text":n.text,
                "need":if n.todo {"act"} else {"know"},
                "level":if n.kind.as_deref()==Some("crossed") {2} else {1},
            }));
        }
    }
    issues
}

pub fn resolved(rec: &mut ChangeRec, path: &str) {
    if let Some(split) = rec.splits.get_mut(path) {
        split.reason = Some("cleared".into());
    }
}

/// 别的改动（包括已经关掉的）为撑过上限插的话：这一版相对它自己的基线把那个文件
/// 从超限降到上限以内了，就撤掉。
#[allow(clippy::too_many_arguments)]
pub fn split_done_elsewhere(
    repo: &Repo,
    cfg: &Config,
    recs: &mut BTreeMap<String, ChangeRec>,
    change: &str,
    base: &str,
    version: &str,
    paths: &BTreeSet<String>,
) {
    for (_, rec) in recs.iter_mut().filter(|(id, _)| id.as_str() != change) {
        let done: Vec<String> = rec
            .live_splits()
            .filter(|(p, _)| paths.contains(*p))
            .filter(|(p, _)| was_over(repo, cfg, base, p) && !still_over(repo, cfg, version, p))
            .map(|(p, _)| p.clone())
            .collect();
        for path in done {
            resolved(rec, &path);
        }
    }
}

/// 主干推进到 `main`（`landed` 或 `main_advanced`）：主干上不再超限的文件，撤掉拆分任务。
/// 还没关掉的改动（可能还在排队、尚未落地）只在主干从超限降到上限以内时撤掉。
pub fn split_done_on_main(
    repo: &Repo,
    cfg: &Config,
    recs: &mut BTreeMap<String, ChangeRec>,
    landed_change: Option<&str>,
    prev: Option<&str>,
    main: &str,
) {
    if !recs.values().any(|r| r.live_splits().next().is_some()) {
        return;
    }
    let parent;
    let prev = match prev {
        Some(p) => Some(p),
        None => {
            parent = repo.commit(&format!("{main}^1")).ok().flatten();
            parent.as_deref()
        }
    };
    for (id, rec) in recs.iter_mut() {
        let can_clear_direct = rec.closed.is_some() || landed_change == Some(id.as_str());
        let done: Vec<String> = rec
            .live_splits()
            .filter(|(p, _)| !still_over(repo, cfg, main, p))
            .filter(|(p, _)| {
                can_clear_direct || prev.is_some_and(|from| was_over(repo, cfg, from, p))
            })
            .map(|(p, _)| p.clone())
            .collect();
        for path in done {
            resolved(rec, &path);
        }
    }
}

/// 这一版里这个文件还过着必须拆的上限吗。读不出来当成还过着，不乱撤。
pub(crate) fn still_over(repo: &Repo, cfg: &Config, version: &str, path: &str) -> bool {
    match lines_on(repo, cfg, version, path) {
        Ok(Some(n)) => cfg.limits(path).max > 0 && n > cfg.limits(path).max,
        Ok(None) => false,
        Err(_) => true,
    }
}

/// 这一版里这个文件明确过了必须拆的上限吗。没有或读不出来当成没过，不乱撤。
fn was_over(repo: &Repo, cfg: &Config, commit: &str, path: &str) -> bool {
    match lines_on(repo, cfg, commit, path) {
        Ok(Some(n)) => cfg.limits(path).max > 0 && n > cfg.limits(path).max,
        Ok(None) | Err(_) => false,
    }
}

/// 请求落地（回合结束、提交、验证通过这些收尾的时机）时，这一版里撑过上限的文件还超：
/// 发话前按文件此刻内容（工作目录或最新提交）再判一次，已不超就不发并撤掉旧警报；
/// `silent` 仅用于损坏后重放历史状态，不外呼 `tell`。
#[allow(clippy::too_many_arguments)]
pub fn split_on_land(
    repo: &Repo,
    cfg: &Config,
    change: &str,
    rec: &mut ChangeRec,
    crossed: &BTreeMap<String, (u64, u64)>,
    check_commit: &str,
    dirs: &mut DirCache,
    silent: bool,
) {
    if crossed.is_empty() {
        return;
    }
    let dir_res = resolve_dir(repo, change, rec, dirs);
    if dir_res == Err("dir_remote") {
        return;
    }
    let live_dir = dir_res
        .as_deref()
        .ok()
        .map(Path::new)
        .filter(|d| d.is_dir());

    for (path, &(snap_lines, snap_max)) in crossed {
        let (lines, max) = if silent {
            (snap_lines, snap_max)
        } else if let Some(pair) =
            live::live_split_lines(repo, cfg, live_dir, check_commit, path, snap_lines)
        {
            pair
        } else {
            rec.crossed.remove(path);
            rec.notices.remove(path);
            resolved(rec, path);
            continue;
        };
        rec.splits.entry(path.clone()).or_insert_with(|| Notice {
            text: split_text(path, lines, max),
            todo: true,
            kind: None,
            reason: None,
        });
    }
}
