//! “本机那一段”的分类、让路退回的唯一识别与冲突让路处理。
//!
//! 归属规则复用 `crate::is_own_change`；本文件是全包唯一一处识别
//! `Aigit-Multi-Yield: <机器号>` 与分类 `merge-base..local_main` 第一父提交线的地方。

pub use crate::yield_msg::{
    YIELD_TRAILER_KEY, format_file_list, format_yield_message, is_own_yield_message, yield_machine,
};
use crate::{CenterConn, Error, Repo, Result, err, is_own_change, short_id};
use aigit_plugin_kit::git::trailers;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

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

    let own_landings = load_own_landings_map(center, self_machine, &change_ids, on_disk)?;

    let mut commits = Vec::with_capacity(raw.len());
    for (c, lp) in raw.into_iter().zip(parsed_landings) {
        let single_parent = c.parents.len() == 1;
        let kind = if single_parent
            && is_rollback_commit(&c.message)
            && is_own_yield_message(&c.message, self_machine)
        {
            SegmentCommitKind::OwnYield
        } else if let Some((cid, ver)) = lp
            && let Some((recorded_ver, live)) = own_landings.get(&(cid.clone(), c.sha.clone()))
            && recorded_ver == &ver
        {
            SegmentCommitKind::OwnLanding {
                change: cid,
                version: ver,
                live: *live,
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
    /// 排入时本机主干并发变动，下一轮重来。
    RetryNextRound,
}

/// 处理分叉冲突（先看整段 -> 检查排着的让路退回 -> 选目标退回）。
#[allow(clippy::too_many_arguments)]
pub fn handle_conflict(
    repo: &Repo,
    center: &mut CenterConn,
    self_machine: &str,
    branch: &str,
    local_main: &str,
    base: &str,
    conflicts: &[String],
) -> Result<ConflictResolution> {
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

    let landings = rolled_back_landings(&segment, &target, base);
    let msg = format_yield_message(conflicts, &landings, self_machine);
    let req = json!({
        "op": "enqueue",
        "to": target,
        "expect": {"main": local_main},
        "message": msg,
    });
    match center.answer(&req)? {
        Ok(_) => Ok(ConflictResolution::YieldEnqueued),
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

fn rolled_back_landings(segment: &LocalSegment, target: &str, base: &str) -> Vec<String> {
    let slice = if target == base {
        &segment.commits[..]
    } else if let Some(idx) = segment.commits.iter().position(|c| c.sha == target) {
        &segment.commits[idx + 1..]
    } else {
        &segment.commits[..]
    };
    let live: Vec<String> = slice
        .iter()
        .filter(|c| matches!(c.kind, SegmentCommitKind::OwnLanding { live: true, .. }))
        .map(|c| c.sha.clone())
        .collect();
    if !live.is_empty() {
        return live;
    }
    slice
        .iter()
        .filter(|c| matches!(c.kind, SegmentCommitKind::OwnLanding { .. }))
        .map(|c| c.sha.clone())
        .collect()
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

    // 在本机自己的落地里找改到冲突文件的（相对第一父提交），取最早的一个，退到它的第一父。
    for c in &segment.commits {
        if !matches!(c.kind, SegmentCommitKind::OwnLanding { .. }) {
            continue;
        }
        let Some(parent) = c.first_parent.as_deref() else {
            continue;
        };
        let touched = touched_files(repo, parent, &c.sha)?;
        if touched
            .iter()
            .any(|p| conflicts.iter().any(|cf| paths_overlap(p, cf)))
        {
            return Ok(Some(parent.to_string()));
        }
    }
    Ok(Some(base.to_string()))
}

fn read_first_parent_segment(repo: &Repo, base: &str, local_main: &str) -> Result<Vec<RawCommit>> {
    let range = format!("{base}..{local_main}");
    let out = repo.run(&[
        "log",
        "--first-parent",
        "--reverse",
        "--format=%H%x1f%P%x1f%s%x1f%B%x1e",
        &range,
    ])?;
    if out.code != 0 {
        return err(
            "git",
            format!("读取本机主干段 {range} 失败：{}", out.stderr.trim()),
        );
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let mut commits = Vec::new();
    for rec in text.split('\x1e') {
        let rec = rec.trim_start_matches(['\n', '\r']);
        if rec.is_empty() {
            continue;
        }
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

fn load_own_landings_map(
    center: &mut CenterConn,
    self_machine: &str,
    change_ids: &BTreeSet<String>,
    on_disk: bool,
) -> Result<BTreeMap<(String, String), (String, bool)>> {
    let mut map = BTreeMap::new();
    if change_ids.is_empty() {
        return Ok(map);
    }
    let ids: Vec<String> = change_ids.iter().cloned().collect();
    for item in center.changes_by_ids(&ids, &["dir", "landings"], on_disk)? {
        if item["ok"] != true || !is_own_change(&item, self_machine) {
            continue;
        }
        let Some(cid) = item["id"].as_str() else {
            continue;
        };
        for l in item["landings"].as_array().into_iter().flatten() {
            if let (Some(ver), Some(mc)) = (l["version"].as_str(), l["main_commit"].as_str()) {
                let live = l["reverted"].is_null();
                map.insert((cid.to_string(), mc.to_string()), (ver.to_string(), live));
            }
        }
    }
    Ok(map)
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

fn touched_files(repo: &Repo, parent: &str, commit: &str) -> Result<Vec<String>> {
    let out = repo.run(&[
        "diff-tree",
        "--no-commit-id",
        "--name-only",
        "--no-renames",
        "-r",
        "-z",
        parent,
        commit,
    ])?;
    if out.code != 0 {
        return err(
            "git",
            format!("读取提交 {commit} 改动文件失败：{}", out.stderr.trim()),
        );
    }
    Ok(out
        .stdout
        .split(|&b| b == 0)
        .filter(|s| !s.is_empty())
        .map(|s| String::from_utf8_lossy(s).into_owned())
        .collect())
}

fn paths_overlap(a: &str, b: &str) -> bool {
    if a == b {
        return true;
    }
    a.strip_prefix(b).is_some_and(|r| r.starts_with('/'))
        || b.strip_prefix(a).is_some_and(|r| r.starts_with('/'))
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
mod tests {
    use super::*;

    #[test]
    fn path_overlap_handles_exact_and_dir_file_conflicts() {
        assert!(paths_overlap("a/b.txt", "a/b.txt"));
        assert!(paths_overlap("a/b.txt", "a"));
        assert!(paths_overlap("a", "a/b.txt"));
        assert!(!paths_overlap("a/b.txt", "a/b"));
        assert!(!paths_overlap("ab.txt", "a"));
    }
}
