//! 发话前与 `status` 列 `held` 前的实时复核：
//! 优先读本机工作目录里此刻的文件，目录不可用时退回对应提交或主干；
//! 已不再超限（如 `git checkout` 回原样或删掉）就不发话，并撤掉已挂着的附注和拆分待办。

use crate::Result;
use crate::aigit;
use crate::config::Config;
use crate::files::{lines_in_workdir, lines_on};
use crate::git::Repo;
use crate::remind::{self, Look, clear_notice, clear_split, still_over};
use crate::state::{ChangeRec, Notice};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

pub type DesiredMap = BTreeMap<String, (&'static str, String)>;

/// 读取文件此刻的行数：优先读本机工作目录里的当前文件，目录不可用时退回指定提交。
/// 不存在、非普通文件、跳过或二进制返回 `Ok(None)`；读取出错返回 `Err`（调用方保守保留）。
pub fn current_lines(
    repo: &Repo,
    cfg: &Config,
    live_dir: Option<&Path>,
    fallback_commit: Option<&str>,
    path: &str,
) -> Result<Option<u64>> {
    if let Some(dir) = live_dir.filter(|d| d.is_dir()) {
        return lines_in_workdir(cfg, dir, path);
    }
    match fallback_commit.filter(|c| !c.is_empty()) {
        Some(commit) => lines_on(repo, cfg, commit, path),
        None => Ok(None),
    }
}

/// 按此刻文件内容判断该文件是否仍超过必须拆的上限；读出错时保守当成仍超。
pub fn still_over_now(
    repo: &Repo,
    cfg: &Config,
    live_dir: Option<&Path>,
    fallback_commit: Option<&str>,
    path: &str,
) -> bool {
    let max = cfg.limits(path).max;
    if max == 0 {
        return false;
    }
    match current_lines(repo, cfg, live_dir, fallback_commit, path) {
        Ok(Some(n)) => n > max,
        Ok(None) => false,
        Err(_) => true,
    }
}

/// 发话前按文件此刻的内容复判 `look` 里的候选文件，返回仍成立的 `crossed` 与附注清单。
pub fn live_desired(
    repo: &Repo,
    cfg: &Config,
    live_dir: Option<&Path>,
    version: &str,
    look: &Look,
) -> (BTreeMap<String, (u64, u64)>, DesiredMap) {
    let mut live_crossed = BTreeMap::new();
    let mut desired = BTreeMap::new();
    for (path, &(snap_lines, max)) in &look.crossed {
        if max == 0 {
            continue;
        }
        let lines = match current_lines(repo, cfg, live_dir, Some(version), path) {
            Ok(Some(n)) if n > max => n,
            Ok(_) => continue,
            Err(_) => snap_lines,
        };
        live_crossed.insert(path.clone(), (lines, max));
        desired.insert(
            path.clone(),
            ("crossed", remind::crossed_text(path, lines, max)),
        );
    }
    for (path, &(snap_lines, before, max)) in &look.grown {
        if max == 0 || desired.contains_key(path) {
            continue;
        }
        let lines = match current_lines(repo, cfg, live_dir, Some(version), path) {
            Ok(Some(n)) if n > max && n > before => n,
            Ok(_) => continue,
            Err(_) => snap_lines,
        };
        desired.insert(
            path.clone(),
            ("grown", remind::grown_text(path, lines, before, max)),
        );
    }
    (live_crossed, desired)
}

/// 请求落地（`split_on_land`）发话前复核单个撑过上限的文件此刻是否仍超限。
pub fn live_split_lines(
    repo: &Repo,
    cfg: &Config,
    live_dir: Option<&Path>,
    check_commit: &str,
    path: &str,
    snap_lines: u64,
) -> Option<(u64, u64)> {
    let max = cfg.limits(path).max;
    if max == 0 {
        return None;
    }
    match current_lines(repo, cfg, live_dir, Some(check_commit), path) {
        Ok(Some(n)) if n > max => Some((n, max)),
        Ok(_) => None,
        Err(_) => Some((snap_lines, max)),
    }
}

/// 按此刻文件内容判断一条附注（`crossed` / `grown`）是否仍然成立；读出错时保守保留。
pub fn notice_still_valid(
    repo: &Repo,
    cfg: &Config,
    rec: &ChangeRec,
    live_dir: Option<&Path>,
    path: &str,
    notice: &Notice,
) -> bool {
    let max = cfg.limits(path).max;
    if max == 0 {
        return false;
    }
    let lines = match current_lines(repo, cfg, live_dir, Some(&rec.version), path) {
        Ok(Some(n)) => n,
        Ok(None) => return false,
        Err(_) => return true,
    };
    if lines <= max {
        return false;
    }
    if notice.kind.as_deref() == Some("grown") && !rec.base.is_empty() {
        match lines_on(repo, cfg, &rec.base, path) {
            Ok(Some(before)) => lines > before,
            Ok(None) | Err(_) => true,
        }
    } else {
        true
    }
}

/// 按此刻文件内容判断一条拆分待办是否仍然成立；读出错时保守保留。
pub fn split_still_valid(
    repo: &Repo,
    cfg: &Config,
    rec: &ChangeRec,
    live_dir: Option<&Path>,
    main: Option<&str>,
    path: &str,
) -> bool {
    if cfg.limits(path).max == 0 {
        return false;
    }
    if let Some(dir) = live_dir.filter(|d| d.is_dir())
        && !still_over_now(repo, cfg, Some(dir), None, path)
    {
        return false;
    }
    if rec.closed.is_some() {
        if let Some(m) = main
            && !still_over(repo, cfg, m, path)
        {
            return false;
        }
        return true;
    }
    if live_dir.filter(|d| d.is_dir()).is_none() && !rec.version.is_empty() {
        return still_over(repo, cfg, &rec.version, path);
    }
    true
}

/// 核对当前仍挂着的附注和拆分待办：文件此刻已不再超限（如 `git checkout` 回原样或未落地即关闭）就撤掉。
pub fn reconcile_live(
    repo: &Repo,
    cfg: &Config,
    recs: &mut BTreeMap<String, ChangeRec>,
    mut replay_cleared: Option<&mut BTreeSet<(String, String)>>,
) {
    let has_any = recs
        .values()
        .any(|r| !r.notices.is_empty() || r.live_splits().next().is_some());
    if !has_any {
        return;
    }
    let main = repo.main_or_head().ok().flatten();
    for rec in recs.values_mut() {
        let live_dir = rec
            .dir
            .as_deref()
            .map(Path::new)
            .filter(|d| d.is_dir())
            .map(Path::to_path_buf);
        let stale_notices: Vec<String> = rec
            .notices
            .iter()
            .filter(|(p, n)| !notice_still_valid(repo, cfg, rec, live_dir.as_deref(), p, n))
            .map(|(p, _)| p.clone())
            .collect();
        for path in stale_notices {
            rec.crossed.remove(&path);
            if let Some(bag) = replay_cleared.as_deref_mut() {
                if let Some(old) = rec.notices.remove(&path)
                    && old.sent
                    && let Some(dir) = rec.dir.as_deref()
                {
                    bag.insert((dir.to_string(), aigit::notice_key(&path)));
                }
            } else {
                clear_notice(repo, rec, &path);
            }
        }
        let stale_splits: Vec<String> = rec
            .live_splits()
            .filter(|(p, _)| {
                !split_still_valid(repo, cfg, rec, live_dir.as_deref(), main.as_deref(), p)
            })
            .map(|(p, _)| p.clone())
            .collect();
        for path in stale_splits {
            clear_split(repo, rec, &path, replay_cleared.as_deref_mut());
        }
    }
    recs.retain(|_, r| r.closed.is_none() || r.live_splits().next().is_some());
}
