//! 只读查询本机近期发生过的抢输让路退回（供 `aigit multi status` 给出简短提示，过时自动消失）。
//!
//! 直接从本地主干历史与只读中心请求现算，不写任何文件、不碰远端；没有近期让路时仅一次轻量 `git log`。

use crate::trunk_segment::is_rollback_commit;
use crate::yield_msg::{YIELD_TRAILER_KEY, is_own_yield_message};
use crate::{CenterConn, Repo, Result, err};
use aigit_plugin_kit::git::trailers;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

/// 近期让路提示的默认时间窗口（24 小时）；超过窗口不再常驻。
pub const RECENT_YIELD_WINDOW_SECS: i64 = 86_400;
const MAX_YIELD_COMMITS: usize = 50;
const MAX_RECENT_ITEMS: usize = 10;

/// 一条近期被抢输让路撤下的本机落地记录。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecentYield {
    pub landing: String,
    pub yield_commit: String,
    pub change: Option<String>,
    pub title: String,
    pub dir: Option<String>,
    pub at: i64,
}

impl RecentYield {
    pub fn to_json(&self) -> Value {
        json!({
            "landing": self.landing,
            "yield_commit": self.yield_commit,
            "change": self.change,
            "title": self.title,
            "dir": self.dir,
            "at": self.at,
        })
    }
}

/// 收集本机在默认 24 小时窗口内发生过的抢输让路（最新在前，最多 `MAX_RECENT_ITEMS` 条）。
pub fn collect(
    repo: &Repo,
    center: &mut CenterConn,
    self_machine: &str,
    local_main: &str,
    now_secs: i64,
    on_disk: bool,
) -> Result<Vec<RecentYield>> {
    collect_within(
        repo,
        center,
        self_machine,
        local_main,
        now_secs,
        RECENT_YIELD_WINDOW_SECS,
        on_disk,
    )
}

/// 在指定时间窗口 `window_secs` 内收集本机抢输让路记录（便于单元测试控制窗口）。
pub fn collect_within(
    repo: &Repo,
    center: &mut CenterConn,
    self_machine: &str,
    local_main: &str,
    now_secs: i64,
    window_secs: i64,
    on_disk: bool,
) -> Result<Vec<RecentYield>> {
    if local_main.is_empty() || window_secs <= 0 {
        return Ok(Vec::new());
    }
    let pairs = scan_recent_yield_landings(repo, self_machine, local_main, now_secs, window_secs)?;
    if pairs.is_empty() {
        return Ok(Vec::new());
    }
    let landing_shas: Vec<String> = pairs.iter().map(|(l, _, _)| l.clone()).collect();
    let landing_meta = read_landing_metadata(repo, &landing_shas)?;

    let change_ids: Vec<String> = landing_meta
        .values()
        .filter_map(|(_, cid)| cid.clone())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let dir_by_change = load_change_dirs(center, &change_ids, on_disk)?;

    let mut out = Vec::with_capacity(pairs.len());
    for (landing, yield_commit, at) in pairs {
        let (title, change) = landing_meta
            .get(&landing)
            .cloned()
            .unwrap_or_else(|| (String::new(), None));
        let dir = change
            .as_deref()
            .and_then(|c| dir_by_change.get(c))
            .cloned();
        out.push(RecentYield {
            landing,
            yield_commit,
            change,
            title,
            dir,
            at,
        });
    }
    Ok(out)
}

fn scan_recent_yield_landings(
    repo: &Repo,
    self_machine: &str,
    local_main: &str,
    now_secs: i64,
    window_secs: i64,
) -> Result<Vec<(String, String, i64)>> {
    let cutoff = now_secs.saturating_sub(window_secs).max(0);
    let since_arg = format!("--since={cutoff}");
    let grep_arg = format!("--grep={YIELD_TRAILER_KEY}: {self_machine}");
    let limit_arg = MAX_YIELD_COMMITS.to_string();
    let out = repo.run(&[
        "log",
        &since_arg,
        &grep_arg,
        "--fixed-strings",
        "-n",
        &limit_arg,
        "--format=%H%x1f%ct%x1f%B%x1e",
        local_main,
    ])?;
    if out.code != 0 {
        return err(
            "git",
            format!("扫描近期让路提交失败：{}", out.stderr.trim()),
        );
    }

    let text = String::from_utf8_lossy(&out.stdout);
    let mut seen_landings = BTreeSet::new();
    let mut items = Vec::new();
    for rec in text.split('\x1e') {
        let rec = rec.trim_start_matches(['\n', '\r']);
        if rec.is_empty() {
            continue;
        }
        let mut parts = rec.splitn(3, '\x1f');
        let (Some(sha), Some(ct_s), Some(msg)) = (parts.next(), parts.next(), parts.next()) else {
            continue;
        };
        let sha = sha.trim();
        let Ok(at) = ct_s.trim().parse::<i64>() else {
            continue;
        };
        if sha.is_empty() || now_secs.saturating_sub(at) > window_secs {
            continue;
        }
        if !is_rollback_commit(msg) || !is_own_yield_message(msg, self_machine) {
            continue;
        }
        for landing in trailers(msg, "Aigit-Revert") {
            let landing = landing.trim();
            if landing.is_empty() || !seen_landings.insert(landing.to_string()) {
                continue;
            }
            items.push((landing.to_string(), sha.to_string(), at));
            if items.len() >= MAX_RECENT_ITEMS {
                return Ok(items);
            }
        }
    }
    Ok(items)
}

fn read_landing_metadata(
    repo: &Repo,
    landings: &[String],
) -> Result<BTreeMap<String, (String, Option<String>)>> {
    let missing: BTreeSet<String> = repo.missing_commits(landings)?.into_iter().collect();
    let present: Vec<&str> = landings
        .iter()
        .filter(|sha| !missing.contains(*sha))
        .map(String::as_str)
        .collect();
    if present.is_empty() {
        return Ok(BTreeMap::new());
    }
    let mut args = vec!["log", "--no-walk=unsorted", "--format=%H%x1f%s%x1f%B%x1e"];
    args.extend(present);
    let out = repo.run(&args)?;
    if out.code != 0 {
        return err(
            "git",
            format!("读取被让路落地提交失败：{}", out.stderr.trim()),
        );
    }
    let mut map = BTreeMap::new();
    let text = String::from_utf8_lossy(&out.stdout);
    for rec in text.split('\x1e') {
        let rec = rec.trim_start_matches(['\n', '\r']);
        if rec.is_empty() {
            continue;
        }
        let mut parts = rec.splitn(3, '\x1f');
        let (Some(sha), Some(subject), Some(msg)) = (parts.next(), parts.next(), parts.next())
        else {
            continue;
        };
        let sha = sha.trim();
        if sha.is_empty() {
            continue;
        }
        let change = trailers(msg, "Aigit-Change")
            .into_iter()
            .last()
            .filter(|s| !s.is_empty());
        map.insert(sha.to_string(), (subject.trim().to_string(), change));
    }
    Ok(map)
}

fn load_change_dirs(
    center: &mut CenterConn,
    change_ids: &[String],
    on_disk: bool,
) -> Result<BTreeMap<String, String>> {
    let mut map = BTreeMap::new();
    if change_ids.is_empty() {
        return Ok(map);
    }
    for item in center.changes_by_ids(change_ids, &["dir"], on_disk)? {
        if item["ok"] != true {
            continue;
        }
        if let (Some(cid), Some(path)) = (
            item["id"].as_str(),
            item["dir"]["path"].as_str().filter(|s| !s.is_empty()),
        ) {
            map.insert(cid.to_string(), path.to_string());
        }
    }
    Ok(map)
}
