//! 提醒 agent：看一版相对基线改过的文件，撑过上限的请它拆，本来就超又变长的请它别再加。

use crate::aigit;
use crate::config::Config;
use crate::files::{is_regular, line_counts, skipped_path};
use crate::git::Repo;
use crate::state::{ChangeRec, Notice};
use crate::{Result, now};
use std::collections::{BTreeMap, BTreeSet};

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
        if max > 0 && !absent(&c.new_oid) && is_regular(&c.new_mode) && !skipped_path(cfg, &c.path)
        {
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

/// 夹带的那一条；没有要说的是空的。
pub fn notice_text(look: &Look) -> String {
    let mut parts = Vec::new();
    if !look.crossed.is_empty() {
        let mut s = format!(
            "aigit-bigfile：这次的修改把下面的文件撑过了必须拆的上限，请在收尾前按事情拆成几个文件（{SPLIT_HOW}）："
        );
        for (path, (lines, max)) in &look.crossed {
            s.push_str(&format!("\n- `{path}`：现在 {lines} 行，上限 {max} 行"));
        }
        parts.push(s);
    }
    if !look.grown.is_empty() {
        let mut s = String::from(
            "aigit-bigfile：下面的文件本来就超过上限，这次又变长了。先不用拆（别人可能也在改它），请别再往里加，新东西放进别的文件或新文件：",
        );
        for (path, (lines, before, max)) in &look.grown {
            s.push_str(&format!(
                "\n- `{path}`：现在 {lines} 行，原来 {before} 行，上限 {max} 行"
            ));
        }
        parts.push(s);
    }
    parts.join("\n\n")
}

/// 附注那一条说到的文件（排序去重）。
pub fn notice_paths(look: &Look) -> Vec<String> {
    look.crossed
        .keys()
        .chain(look.grown.keys())
        .cloned()
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect()
}

/// 为撑过上限的一个文件要它办的话。
pub fn split_text(path: &str, lines: u64, max: u64) -> String {
    format!(
        "aigit-bigfile：`{path}` 现在 {lines} 行，过了上限 {max} 行，是这次的修改撑过去的。请在收尾前按事情把它拆成几个文件（{SPLIT_HOW}）。"
    )
}

fn notice(
    repo: &Repo,
    dir: Option<&str>,
    key: &str,
    todo: bool,
    paths: Vec<String>,
    text: String,
) -> Notice {
    let (sent, reason) = match dir {
        None => (false, Some("no_dir".to_string())),
        Some(dir) if aigit::tell(repo, dir, key, todo, &paths, &text) => (true, None),
        Some(_) => (false, Some("no_agent".to_string())),
    };
    Notice {
        text,
        todo,
        paths,
        sent,
        reason,
        since: now(),
    }
}

/// 按最新的一版更新附注那一条：换了话或换了文件就交，没话了就撤。
/// 为撑过上限交过拆分任务的文件，这一版里降到上限以内（或者没了），那条也撤掉。
pub fn update(repo: &Repo, cfg: &Config, change: &str, rec: &mut ChangeRec, look: &Look) {
    let text = notice_text(look);
    let paths = notice_paths(look);
    let gone_splits: Vec<String> = rec
        .live_splits()
        .filter(|(p, _)| !look.crossed.contains_key(*p) && !look.grown.contains_key(*p))
        .filter(|(p, _)| !still_over(repo, cfg, &rec.version, p))
        .map(|(p, _)| p.clone())
        .collect();
    let same = rec
        .notice
        .as_ref()
        .is_some_and(|n| n.sent && n.text == text && n.paths == paths)
        || (rec.notice.is_none() && text.is_empty());
    if same && gone_splits.is_empty() {
        return;
    }
    if rec.dir.is_none() || !text.is_empty() {
        rec.dir = aigit::dir_of(repo, change).or(rec.dir.take());
    }
    if !same && text.is_empty() {
        closed(repo, rec);
        rec.notice = None;
    } else if !same {
        let prev = rec.notice.as_ref();
        let dir = rec.dir.as_deref();
        let mut next = notice(repo, dir, aigit::KEY, false, paths, text);
        if !next.sent
            && let Some(old) = prev
            && !old.sent
            && old.text == next.text
            && old.paths == next.paths
            && old.reason == next.reason
        {
            next.since = old.since;
        }
        rec.notice = Some(next);
    }
    for path in gone_splits {
        clear_split(repo, rec, &path);
    }
}

/// 撤掉为撑过上限插的话：交出去过的撤回来，记下撤了。
fn clear_split(repo: &Repo, rec: &mut ChangeRec, path: &str) {
    if let Some(n) = rec.splits.get_mut(path) {
        if let (Some(dir), true) = (rec.dir.as_deref(), n.sent) {
            aigit::clear(repo, dir, &aigit::split_key(path));
        }
        n.sent = false;
        n.reason = Some("cleared".to_string());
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
            clear_split(repo, rec, &path);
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
            clear_split(repo, rec, &path);
        }
    }
}

/// 这一版里这个文件还过着必须拆的上限吗。读不出来当成还过着，不乱撤。
fn still_over(repo: &Repo, cfg: &Config, version: &str, path: &str) -> bool {
    match crate::status::lines_on(repo, cfg, version, path) {
        Ok(Some(n)) => cfg.limits(path).max > 0 && n > cfg.limits(path).max,
        Ok(None) => false,
        Err(_) => true,
    }
}

/// 这一版里这个文件明确过了必须拆的上限吗。没有或读不出来当成没过，不乱撤。
fn was_over(repo: &Repo, cfg: &Config, commit: &str, path: &str) -> bool {
    match crate::status::lines_on(repo, cfg, commit, path) {
        Ok(Some(n)) => cfg.limits(path).max > 0 && n > cfg.limits(path).max,
        Ok(None) | Err(_) => false,
    }
}

/// 请求落地（回合结束、提交、验证通过这些收尾的时机）时，这一版里撑过上限的文件还超：
/// 每个文件插一次话，请它收尾前拆开。
pub fn split_on_land(
    repo: &Repo,
    change: &str,
    rec: &mut ChangeRec,
    crossed: &BTreeMap<String, (u64, u64)>,
) {
    let fresh = crossed.iter().filter(|(p, _)| !rec.splits.contains_key(*p));
    let fresh: Vec<_> = fresh.collect();
    if fresh.is_empty() {
        return;
    }
    rec.dir = aigit::dir_of(repo, change).or(rec.dir.take());
    for (path, (lines, max)) in fresh {
        let text = split_text(path, *lines, *max);
        let (dir, key) = (rec.dir.as_deref(), aigit::split_key(path));
        let n = notice(repo, dir, &key, true, vec![path.clone()], text);
        rec.splits.insert(path.clone(), n);
    }
}

/// 改动结束：撤掉夹带的那一条，它说的是这个改动改了什么。
/// 为撑过上限插的话留着：文件进了主干还超，正该由刚写它的这个 agent 收尾前拆开。
pub fn closed(repo: &Repo, rec: &ChangeRec) {
    if let (Some(dir), Some(n)) = (rec.dir.as_deref(), &rec.notice)
        && n.sent
    {
        aigit::clear(repo, dir, aigit::KEY);
    }
}
