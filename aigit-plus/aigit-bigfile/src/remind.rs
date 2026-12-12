//! 提醒 agent：看一版相对基线改过的文件，撑过上限的请它拆，本来就超又变长的请它别再加。
//!
//! 附注按文件拆键（`aigit-bigfile:notice:<路径>`）并按 `(路径, 类别)` 判重，避免行数小幅波动刷屏；
//! 远端工作目录（`dir_remote`）只计热度、不污染本机 `held`。

use crate::aigit;
use crate::config::Config;
use crate::files::{is_regular, line_counts, lines_on, skipped_path};
use crate::git::Repo;
use crate::live;
use crate::state::{ChangeRec, Notice};
use crate::{Result, now};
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

fn send_notice(
    repo: &Repo,
    dir: std::result::Result<&str, &'static str>,
    key: &str,
    todo: bool,
    paths: Vec<String>,
    text: String,
    kind: Option<&str>,
) -> Notice {
    let (sent, reason) = match dir {
        Err(why) => (false, Some(why.to_string())),
        Ok(dir) => match aigit::tell(repo, dir, key, todo, &paths, &text) {
            Ok(()) => (true, None),
            Err(why) => (false, Some(why.to_string())),
        },
    };
    Notice {
        text,
        todo,
        paths,
        sent,
        reason,
        since: now(),
        kind: kind.map(str::to_string),
    }
}

/// 撤掉一条按文件的附注（如已交过则发 `--clear`）。
pub fn clear_notice(repo: &Repo, rec: &mut ChangeRec, path: &str) {
    if let Some(old) = rec.notices.remove(path)
        && old.sent
        && let Some(dir) = rec.dir.as_deref()
    {
        aigit::clear(repo, dir, &aigit::notice_key(path));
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

    let gone_splits: Vec<String> = rec
        .live_splits()
        .filter(|(p, _)| !desired.contains_key(*p))
        .filter(|(p, _)| !live::still_over_now(repo, cfg, live_dir, Some(&rec.version), p))
        .map(|(p, _)| p.clone())
        .collect();

    // 不再需要提醒的文件逐个撤掉。
    let stale: Vec<String> = rec
        .notices
        .keys()
        .filter(|p| !desired.contains_key(*p))
        .cloned()
        .collect();
    for path in stale {
        clear_notice(repo, rec, &path);
    }

    let to_send = collect_notices_to_send(rec, desired);
    if !to_send.is_empty() {
        let dir_res = dir_res.unwrap_or_else(|| resolve_dir(repo, change, rec, dirs));
        send_file_notices(repo, rec, dir_res, to_send);
    }

    for path in gone_splits {
        clear_split(repo, rec, &path, None);
    }
}

fn collect_notices_to_send(
    rec: &ChangeRec,
    desired: BTreeMap<String, (&'static str, String)>,
) -> Vec<(String, &'static str, String)> {
    desired
        .into_iter()
        .filter(|(path, (kind, _))| {
            let Some(old) = rec.notices.get(path) else {
                return true;
            };
            if !old.sent {
                return true;
            }
            // 同文件同类别（或已经按更重的 crossed 提醒过）不再因行数波动重复刷屏。
            !matches!(
                (old.kind.as_deref(), *kind),
                (Some("crossed"), "crossed" | "grown") | (Some("grown"), "grown")
            )
        })
        .map(|(path, (kind, text))| (path, kind, text))
        .collect()
}

fn send_file_notices(
    repo: &Repo,
    rec: &mut ChangeRec,
    dir_res: std::result::Result<String, &'static str>,
    to_send: Vec<(String, &'static str, String)>,
) {
    if dir_res == Err("dir_remote") {
        return;
    }
    let dir_ref = dir_res.as_deref().map_err(|e| *e);
    for (path, kind, text) in to_send {
        let prev = rec.notices.get(&path);
        let mut next = send_notice(
            repo,
            dir_ref,
            &aigit::notice_key(&path),
            false,
            vec![path.clone()],
            text,
            Some(kind),
        );
        if !next.sent
            && let Some(old) = prev
            && !old.sent
            && old.kind == next.kind
            && old.reason == next.reason
        {
            next.since = old.since;
        }
        rec.notices.insert(path, next);
    }
}

/// 撤掉为撑过上限插的话：`replay_cleared` 为 `Some` 时处于历史静默重放模式，仅记下待清理键不立即外呼。
pub fn clear_split(
    repo: &Repo,
    rec: &mut ChangeRec,
    path: &str,
    replay_cleared: Option<&mut BTreeSet<(String, String)>>,
) {
    if let Some(n) = rec.splits.get_mut(path) {
        if let (Some(dir), true) = (rec.dir.as_deref(), n.sent) {
            let key = aigit::split_key(path);
            if let Some(bag) = replay_cleared {
                bag.insert((dir.to_string(), key));
            } else {
                aigit::clear(repo, dir, &key);
            }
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
    mut replay_cleared: Option<&mut BTreeSet<(String, String)>>,
) {
    for (_, rec) in recs.iter_mut().filter(|(id, _)| id.as_str() != change) {
        let done: Vec<String> = rec
            .live_splits()
            .filter(|(p, _)| paths.contains(*p))
            .filter(|(p, _)| was_over(repo, cfg, base, p) && !still_over(repo, cfg, version, p))
            .map(|(p, _)| p.clone())
            .collect();
        for path in done {
            clear_split(repo, rec, &path, replay_cleared.as_deref_mut());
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
    mut replay_cleared: Option<&mut BTreeSet<(String, String)>>,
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
            clear_split(repo, rec, &path, replay_cleared.as_deref_mut());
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
    let dir_ref = dir_res.as_deref().map_err(|e| *e);

    for (path, &(snap_lines, snap_max)) in crossed {
        let (lines, max) = if silent {
            (snap_lines, snap_max)
        } else if let Some(pair) =
            live::live_split_lines(repo, cfg, live_dir, check_commit, path, snap_lines)
        {
            pair
        } else {
            rec.crossed.remove(path);
            clear_notice(repo, rec, path);
            clear_split(repo, rec, path, None);
            continue;
        };
        let needs_send = match rec.splits.get(path) {
            None => true,
            Some(n) => !n.sent && n.reason.as_deref() != Some("cleared"),
        };
        if !needs_send {
            continue;
        }
        let text = split_text(path, lines, max);
        let prev = rec.splits.get(path);
        let mut n = if silent {
            let (sent, reason) = match dir_ref {
                Ok(_) => (true, None),
                Err(why) => (false, Some(why.to_string())),
            };
            Notice {
                text,
                todo: true,
                paths: vec![path.clone()],
                sent,
                reason,
                since: now(),
                kind: None,
            }
        } else {
            send_notice(
                repo,
                dir_ref,
                &aigit::split_key(path),
                true,
                vec![path.clone()],
                text,
                None,
            )
        };
        if !n.sent
            && let Some(old) = prev
            && !old.sent
            && old.reason == n.reason
        {
            n.since = old.since;
        }
        rec.splits.insert(path.clone(), n);
    }
}

/// 改动结束：撤掉所有按文件的附注。
/// 为撑过上限插的话留着：文件进了主干还超，正该由刚写它的这个 agent 收尾前拆开。
pub fn closed(repo: &Repo, rec: &ChangeRec) {
    let Some(dir) = rec.dir.as_deref() else {
        return;
    };
    for (path, n) in &rec.notices {
        if n.sent {
            aigit::clear(repo, dir, &aigit::notice_key(path));
        }
    }
}
