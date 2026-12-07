//! 提醒 agent：看一版相对基线改过的文件，撑过上限的请它拆，本来就超又变长的请它别再加。

use crate::aigit;
use crate::config::Config;
use crate::files::{count_lines, is_regular, skipped_path};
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

const ZERO: &str = "0000000000000000000000000000000000000000";

fn absent(oid: &str) -> bool {
    oid.chars().all(|c| c == '0') || oid == ZERO
}

/// 比较 `base` 和 `version`。只读改过、又可能过线的文件。
pub fn look(repo: &Repo, cfg: &Config, base: &str, version: &str) -> Result<Look> {
    let mut out = Look::default();
    let changes = repo.diff(base, version)?;
    let mut candidates = Vec::new();
    for c in changes {
        out.paths.insert(c.path.clone());
        let max = cfg.limits(&c.path).max;
        if max == 0 || absent(&c.new_oid) || !is_regular(&c.new_mode) || skipped_path(cfg, &c.path)
        {
            continue;
        }
        candidates.push((c, max));
    }
    let new_oids: Vec<String> = candidates.iter().map(|(c, _)| c.new_oid.clone()).collect();
    let new_blobs = repo.blobs(&new_oids)?;
    let mut over = Vec::new();
    for ((c, max), blob) in candidates.into_iter().zip(new_blobs) {
        if let Some(lines) = blob.as_deref().and_then(count_lines)
            && lines > max
        {
            over.push((c, max, lines));
        }
    }
    let old_oids: Vec<String> = over
        .iter()
        .filter(|(c, _, _)| !absent(&c.old_oid) && is_regular(&c.old_mode))
        .map(|(c, _, _)| c.old_oid.clone())
        .collect();
    let old_blobs = repo.blobs(&old_oids)?;
    let old: BTreeMap<&String, Option<u64>> = old_oids
        .iter()
        .zip(old_blobs)
        .map(|(o, b)| (o, b.as_deref().and_then(count_lines)))
        .collect();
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

/// 为撑过上限的一个文件插的话。
pub fn split_text(path: &str, lines: u64, max: u64) -> String {
    format!(
        "aigit-bigfile：`{path}` 现在 {lines} 行，过了上限 {max} 行，是这次的修改撑过去的。请在收尾前按事情把它拆成几个文件（{SPLIT_HOW}）。"
    )
}

fn notice(repo: &Repo, dir: Option<&str>, key: &str, interrupt: bool, text: String) -> Notice {
    let (sent, reason) = match dir {
        None => (false, Some("no_dir".to_string())),
        Some(dir) => match aigit::tell(repo, dir, key, interrupt, &text) {
            Ok(()) => (true, None),
            Err(_) => (false, Some("no_agent".to_string())),
        },
    };
    Notice {
        text,
        interrupt,
        sent,
        reason,
        since: now(),
    }
}

/// 按最新的一版更新夹带的那一条：换了话就交，没话了就撤。
/// 为撑过上限插过话的文件，这一版里降到上限以内（或者没了），插的话也撤掉。
pub fn update(repo: &Repo, cfg: &Config, change: &str, rec: &mut ChangeRec, look: &Look) {
    let text = notice_text(look);
    let gone_splits: Vec<String> = rec
        .splits
        .iter()
        .filter(|(p, n)| n.sent && !look.crossed.contains_key(*p) && !look.grown.contains_key(*p))
        .filter(|(p, _)| !still_over(repo, cfg, &rec.version, p))
        .map(|(p, _)| p.clone())
        .collect();
    let same = rec.notice.as_ref().map(|n| n.text.as_str()) == Some(text.as_str())
        || (rec.notice.is_none() && text.is_empty());
    if same && gone_splits.is_empty() {
        return;
    }
    if rec.dir.is_none() || !text.is_empty() {
        rec.dir = aigit::dir_of(repo, change).or(rec.dir.take());
    }
    if !same {
        if text.is_empty() {
            if let (Some(dir), Some(n)) = (rec.dir.as_deref(), &rec.notice)
                && n.sent
            {
                aigit::clear(repo, dir, aigit::KEY);
            }
            rec.notice = None;
        } else {
            rec.notice = Some(notice(repo, rec.dir.as_deref(), aigit::KEY, false, text));
        }
    }
    for path in gone_splits {
        if let Some(dir) = rec.dir.as_deref() {
            aigit::clear(repo, dir, &aigit::split_key(&path));
        }
        if let Some(n) = rec.splits.get_mut(&path) {
            n.sent = false;
            n.reason = Some("cleared".to_string());
        }
    }
}

/// 别的改动（包括已经关掉的）为撑过上限插的话：这一版把那个文件降到上限以内了，就撤掉。
pub fn split_done_elsewhere(
    repo: &Repo,
    cfg: &Config,
    recs: &mut BTreeMap<String, ChangeRec>,
    change: &str,
    version: &str,
    paths: &BTreeSet<String>,
) {
    for (_, rec) in recs.iter_mut().filter(|(id, _)| id.as_str() != change) {
        let done: Vec<String> = rec
            .live_splits()
            .filter(|(p, _)| paths.contains(*p))
            .filter(|(p, _)| !still_over(repo, cfg, version, p))
            .map(|(p, _)| p.clone())
            .collect();
        for path in done {
            if let (Some(dir), true) = (rec.dir.as_deref(), rec.splits[&path].sent) {
                aigit::clear(repo, dir, &aigit::split_key(&path));
            }
            let n = rec.splits.get_mut(&path).expect("有");
            n.sent = false;
            n.reason = Some("cleared".to_string());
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

/// 请求落地（回合结束、提交、验证通过这些收尾的时机）时，这一版里撑过上限的文件还超：
/// 每个文件插一次话，请它收尾前拆开。
pub fn split_on_land(
    repo: &Repo,
    change: &str,
    rec: &mut ChangeRec,
    crossed: &BTreeMap<String, (u64, u64)>,
) {
    let fresh: Vec<_> = crossed
        .iter()
        .filter(|(p, _)| !rec.splits.contains_key(*p))
        .collect();
    if fresh.is_empty() {
        return;
    }
    rec.dir = aigit::dir_of(repo, change).or(rec.dir.take());
    for (path, (lines, max)) in fresh {
        let text = split_text(path, *lines, *max);
        let n = notice(
            repo,
            rec.dir.as_deref(),
            &aigit::split_key(path),
            true,
            text,
        );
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
