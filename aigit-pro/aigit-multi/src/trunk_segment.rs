//! “本机那一段”的分类、让路退回的唯一识别与冲突让路处理。
//!
//! 归属规则复用 `crate::is_own_change`；本文件是全包唯一一处识别
//! `Aigit-Multi-Yield: <机器号>` 与分类 `merge-base..local_main` 第一父提交线的地方。

use crate::round::RoundCtx;
use crate::state::State;
pub use crate::yield_msg::{
    YIELD_TRAILER_KEY, format_file_list, format_yield_message, is_own_yield_message, yield_machine,
};
use crate::{CenterConn, Error, Repo, Result, err, short_id};
use aigit_plugin_kit::git::trailers;
use serde_json::{Value, json};
use std::collections::{BTreeSet, HashSet};

/// 队列里排着的一条本机让路退回条目（供冲突判断与 `status` 共用）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingYieldRollback {
    pub entry: i64,
    pub to: String,
    pub state: String,
    pub enqueued: i64,
}

impl PendingYieldRollback {
    pub fn to_json(&self) -> Value {
        json!({
            "entry": self.entry,
            "to": self.to,
            "state": self.state,
            "enqueued": self.enqueued,
        })
    }
}

/// 查本机队列里排着的本机让路退回（`kind == "rollback"` 且 `message` 带本机识别行）。
pub fn pending_yield_rollbacks(
    center: &mut CenterConn,
    self_machine: &str,
    on_disk: bool,
) -> Result<Vec<PendingYieldRollback>> {
    let req = if on_disk {
        json!({"op": "queue", "on_disk": true})
    } else {
        json!({"op": "queue"})
    };
    let ans = center.ask(&req)?;
    let mut out = Vec::new();
    for item in ans["entries"].as_array().into_iter().flatten() {
        if item["kind"].as_str() != Some("rollback") {
            continue;
        }
        let msg = item["message"].as_str().unwrap_or("");
        if !is_own_yield_message(msg, self_machine) {
            continue;
        }
        out.push(PendingYieldRollback {
            entry: item["entry"].as_i64().unwrap_or(0),
            to: item["to"].as_str().unwrap_or("").to_string(),
            state: item["state"].as_str().unwrap_or("").to_string(),
            enqueued: item["enqueued"].as_i64().unwrap_or(0),
        });
    }
    Ok(out)
}

/// 本机第一父提交线段里单个提交的三类分类。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SegmentCommitKind {
    /// 本机自己的落地：内核 `trunk_landings` 里有、版本在本机中心、改动归本机。
    OwnLanding {
        change: String,
        version: String,
        live: bool,
    },
    /// 本机同步程序自己的让路退回。
    OwnYield,
    /// 别的一切（手工 git 提交、人做的撤回/退回、别机落地、版本不在本机的落地等）。
    Other,
}

/// 本机第一父提交线段里的一个提交。
#[derive(Debug, Clone)]
pub struct SegmentCommit {
    pub sha: String,
    pub first_parent: Option<String>,
    pub subject: String,
    pub kind: SegmentCommitKind,
}

/// `base..local_main` 沿第一父提交线的完整分类结果（按从旧到新顺序）。
#[derive(Debug, Clone, Default)]
pub struct LocalSegment {
    pub commits: Vec<SegmentCommit>,
}

impl LocalSegment {
    pub fn has_own_yield(&self) -> bool {
        self.commits
            .iter()
            .any(|c| matches!(c.kind, SegmentCommitKind::OwnYield))
    }

    pub fn other_commits(&self) -> Vec<&SegmentCommit> {
        self.commits
            .iter()
            .filter(|c| matches!(c.kind, SegmentCommitKind::Other))
            .collect()
    }

    /// 这一段里仍生效的本机落地数（用于合并提交说明）。
    pub fn live_own_landings_count(&self) -> usize {
        self.commits
            .iter()
            .filter(|c| matches!(c.kind, SegmentCommitKind::OwnLanding { live: true, .. }))
            .count()
    }
}

struct RawCommit {
    sha: String,
    parents: Vec<String>,
    subject: String,
    message: String,
}

/// 按第一父提交线分类 `base..local_main`（不含 `base`，从旧到新）；全包唯一一处实现。
pub fn classify_local_segment(
    repo: &Repo,
    center: &mut CenterConn,
    self_machine: &str,
    local_main: &str,
    base: &str,
    on_disk: bool,
) -> Result<LocalSegment> {
    let raw = read_first_parent_segment(repo, base, local_main)?;
    if raw.is_empty() {
        return Ok(LocalSegment::default());
    }

    let mut parsed_landings: Vec<Option<(String, String)>> = Vec::with_capacity(raw.len());
    let mut change_ids: BTreeSet<String> = BTreeSet::new();
    for c in &raw {
        let lp = if c.parents.len() == 1 {
            parse_landing_trailers(&c.message)
        } else {
            None
        };
        if let Some((cid, _)) = &lp {
            change_ids.insert(cid.clone());
        }
        parsed_landings.push(lp);
    }

    let ids: Vec<String> = change_ids.into_iter().collect();
    let own_landings = center.own_landings_map(self_machine, &ids, on_disk)?;

    let mut commits = Vec::with_capacity(raw.len());
    for (c, lp) in raw.into_iter().zip(parsed_landings) {
        let single_parent = c.parents.len() == 1;
        let kind = if single_parent && is_own_yield_commit(&c.message, self_machine) {
            SegmentCommitKind::OwnYield
        } else if let Some((cid, ver)) = lp
            && let Some(rec) = own_landings.get(&(cid.clone(), c.sha.clone()))
            && rec.version == ver
        {
            SegmentCommitKind::OwnLanding {
                change: cid,
                version: ver,
                live: rec.live,
            }
        } else {
            SegmentCommitKind::Other
        };
        commits.push(SegmentCommit {
            sha: c.sha,
            first_parent: c.parents.into_iter().next(),
            subject: c.subject,
            kind,
        });
    }
    Ok(LocalSegment { commits })
}

/// 分叉冲突时的处理结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConflictResolution {
    /// 含第三类提交或退到 `merge-base` 仍冲突：主干停下报 `main_conflict`。
    MainConflict(String),
    /// 队列里已排着本机让路退回，这一轮等它落。
    WaitingQueuedYield,
    /// 已排入本机让路退回，不等它落，下一轮接着看。
    YieldEnqueued,
    /// 推进前的插件尚未确认，或排入时本机主干并发变动，下一轮重来。
    RetryNextRound,
}

/// 处理分叉冲突（先看整段 -> 检查排着的让路退回 -> 选目标退回）。
pub(crate) fn handle_conflict(
    ctx: &RoundCtx<'_>,
    center: &mut CenterConn,
    state: &mut State,
    base: &str,
    shared_main: &str,
    conflicts: &[String],
) -> Result<ConflictResolution> {
    let repo = ctx.repo;
    let main_info = ctx.main_info;
    let self_machine = main_info.machine.as_str();
    let branch = main_info.branch.as_str();
    let local_main = main_info.main.as_str();
    let segment = classify_local_segment(repo, center, self_machine, local_main, base, false)?;
    let others = segment.other_commits();
    if !others.is_empty() {
        return Ok(ConflictResolution::MainConflict(format_main_conflict(
            branch, conflicts, &others,
        )));
    }
    if segment.commits.is_empty()
        || segment
            .commits
            .first()
            .and_then(|c| c.first_parent.as_deref())
            != Some(base)
    {
        return Ok(ConflictResolution::MainConflict(format_main_conflict(
            branch,
            conflicts,
            &[],
        )));
    }

    // 队列里已经排着本机的让路退回：这一轮不再退，等它落。
    if !pending_yield_rollbacks(center, self_machine, false)?.is_empty() {
        return Ok(ConflictResolution::WaitingQueuedYield);
    }

    let target = choose_rollback_target(repo, &segment, local_main, base, conflicts)?;
    let Some(target) = target else {
        return Ok(ConflictResolution::MainConflict(format_main_conflict(
            branch,
            conflicts,
            &[],
        )));
    };

    // 入队就可能改动主干，先交接触发让路的共有历史，目录才能来得及占住。
    if !crate::before_advance::prepare(ctx, state, local_main, shared_main)? {
        return Ok(ConflictResolution::RetryNextRound);
    }
    let affected = segment
        .commits
        .iter()
        .skip_while(|c| c.first_parent.as_deref() != Some(&target))
        .filter(|c| matches!(c.kind, SegmentCommitKind::OwnLanding { live: true, .. }))
        .map(|c| short_id(&c.sha))
        .collect::<Vec<_>>();
    let msg = format_yield_message(conflicts, self_machine, &affected);
    let req = json!({
        "op": "enqueue",
        "to": target,
        "expect": {"main": local_main},
        "message": msg,
    });
    match center.answer(&req)? {
        Ok(_) => {
            crate::before_advance::proceeded(ctx, state);
            Ok(ConflictResolution::YieldEnqueued)
        }
        Err(r) if r.code == "changed" || r.code == "not_on_main" => {
            Ok(ConflictResolution::RetryNextRound)
        }
        Err(r) if r.code == "empty" => Ok(ConflictResolution::MainConflict(format_main_conflict(
            branch,
            conflicts,
            &[],
        ))),
        Err(r) => Err(Error::new(r.code, r.message)),
    }
}

fn choose_rollback_target(
    repo: &Repo,
    segment: &LocalSegment,
    local_main: &str,
    base: &str,
    conflicts: &[String],
) -> Result<Option<String>> {
    // 这一段已经退过一次还冲突：直接退到 merge-base；树已与 merge-base 相同仍冲突则停下。
    if segment.has_own_yield() {
        if repo.tree_of(local_main)? == repo.tree_of(base)? {
            return Ok(None);
        }
        return Ok(Some(base.to_string()));
    }

    let versions: Vec<_> = segment
        .commits
        .iter()
        .filter_map(|c| {
            if matches!(c.kind, SegmentCommitKind::OwnLanding { .. }) {
                c.first_parent
                    .as_deref()
                    .map(|parent| (c.sha.as_str(), parent))
            } else {
                None
            }
        })
        .collect();
    let paths = ConflictPaths::new(conflicts);
    let mut remaining = versions.as_slice();
    let mut width = 1;
    // 从旧到新查，首笔命中仍只读一笔。往后每批翻倍，避免长前缀逐笔起 Git。
    while !remaining.is_empty() {
        let (batch, rest) = remaining.split_at(width.min(remaining.len()));
        let diffs = match repo.diff_names_batch(batch, None) {
            Ok(diffs) => diffs,
            Err(_) if batch.len() > 1 => {
                // 未到达的提交若读不出，仍要先按旧顺序检查它之前有无命中。
                width = batch.len() / 2;
                continue;
            }
            Err(e) => return Err(e),
        };
        for ((_, parent), (files, _)) in batch.iter().zip(diffs) {
            if files.iter().any(|p| paths.overlaps(p)) {
                return Ok(Some((*parent).to_owned()));
            }
        }
        remaining = rest;
        width = width.saturating_mul(2);
    }
    Ok(Some(base.to_string()))
}

fn read_first_parent_segment(repo: &Repo, base: &str, local_main: &str) -> Result<Vec<RawCommit>> {
    let range = format!("{base}..{local_main}");
    let records = repo.log_records(
        &[
            "log",
            "--first-parent",
            "--reverse",
            "--format=%H%x1f%P%x1f%s%x1f%B%x1e",
            &range,
        ],
        &format!("读取本机主干段 {range}"),
    )?;
    let mut commits = Vec::with_capacity(records.len());
    for rec in records {
        let mut parts = rec.splitn(4, '\x1f');
        let (Some(sha), Some(parents_s), Some(subject), Some(msg)) =
            (parts.next(), parts.next(), parts.next(), parts.next())
        else {
            return err("git", format!("无法解析 git log 提交记录：{rec:?}"));
        };
        let sha = sha.trim();
        if sha.is_empty() {
            continue;
        }
        commits.push(RawCommit {
            sha: sha.to_string(),
            parents: parents_s.split_whitespace().map(str::to_string).collect(),
            subject: subject.trim().to_string(),
            message: msg.to_string(),
        });
    }
    Ok(commits)
}

/// 本机的让路标记只有写入实际退回提交后才算让路历史。
pub(crate) fn is_own_yield_commit(message: &str, self_machine: &str) -> bool {
    is_rollback_commit(message) && is_own_yield_message(message, self_machine)
}

/// 严格按内核规则识别退回提交的末段说明行。
pub(crate) fn is_rollback_commit(message: &str) -> bool {
    let rollbacks = trailers(message, "Aigit-Rollback");
    if rollbacks.is_empty() || rollbacks.iter().any(String::is_empty) {
        return false;
    }
    if !trailers(message, "Aigit-Change").is_empty()
        || !trailers(message, "Aigit-Version").is_empty()
    {
        return false;
    }
    let uptos = trailers(message, "Aigit-Rollback-Upto");
    let reverts = trailers(message, "Aigit-Revert");
    !uptos.iter().any(String::is_empty) && !reverts.iter().any(String::is_empty)
}

/// 严格按内核规则解析落地提交的 `(Aigit-Change, Aigit-Version)`。
fn parse_landing_trailers(message: &str) -> Option<(String, String)> {
    let changes = trailers(message, "Aigit-Change");
    let versions = trailers(message, "Aigit-Version");
    if changes.is_empty()
        || versions.is_empty()
        || changes.iter().any(String::is_empty)
        || versions.iter().any(String::is_empty)
    {
        return None;
    }
    if !trailers(message, "Aigit-Revert").is_empty()
        || !trailers(message, "Aigit-Rollback").is_empty()
        || !trailers(message, "Aigit-Rollback-Upto").is_empty()
    {
        return None;
    }
    Some((changes.into_iter().last()?, versions.into_iter().last()?))
}

struct ConflictPaths<'a> {
    exact: HashSet<&'a str>,
    parents: HashSet<&'a str>,
}

impl<'a> ConflictPaths<'a> {
    fn new(paths: &'a [String]) -> Self {
        Self {
            exact: paths.iter().map(String::as_str).collect(),
            parents: paths.iter().flat_map(|p| parent_paths(p)).collect(),
        }
    }

    fn overlaps(&self, path: &str) -> bool {
        self.exact.contains(path)
            || self.parents.contains(path)
            || parent_paths(path).any(|p| self.exact.contains(p))
    }
}

fn parent_paths(path: &str) -> impl Iterator<Item = &str> {
    path.match_indices('/').map(|(i, _)| &path[..i])
}

fn format_main_conflict(branch: &str, conflicts: &[String], others: &[&SegmentCommit]) -> String {
    let files = format_file_list(conflicts, 5);
    if others.is_empty() {
        return format!(
            "主干与共有主干冲突（{files}），无法自动让路，主干同步已停下：在检出 {branch} 的目录里用 git revert 撤掉冲突提交，等同步上了，在新的主干上重做"
        );
    }
    let shown: Vec<String> = others
        .iter()
        .take(5)
        .map(|c| {
            if c.subject.is_empty() {
                short_id(&c.sha).to_string()
            } else {
                format!("{}（{}）", short_id(&c.sha), c.subject)
            }
        })
        .collect();
    let commits_desc = if others.len() > 5 {
        format!("{} 等 {} 个", shown.join("、"), others.len())
    } else {
        shown.join("、")
    };
    let target_arg = others
        .iter()
        .rev()
        .map(|c| short_id(&c.sha))
        .collect::<Vec<_>>()
        .join(" ");
    format!(
        "主干与共有主干冲突（{files}），本机主干上含非本机落地的提交（{commits_desc}），同步已停下：在检出 {branch} 的目录里运行 git revert {target_arg}，等同步上了，在新的主干上重做"
    )
}

#[cfg(test)]
mod tests;
