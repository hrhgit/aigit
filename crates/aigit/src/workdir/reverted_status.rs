//! Landing history for `status` and `dirs --status`, including closed changes.
//!
//! `reverted` lists this directory's reverted landings, the newest revert
//! first: ordered by where the revert commit sits on trunk, then (several
//! landings taken back by one `revert --to`) by where the landing sits, newer
//! first. `reverted_total` counts them all.
use super::items;
use super::origin::read_dir_id;
use crate::center::{Center, is_local_machine};
use aigit_core::error::{Result, err};
use serde_json::{Value, json};
use std::collections::{BTreeSet, HashMap};
use std::path::Path;

/// How many reverted landings `status`, `publish`, `sync` and `dirs --status`
/// list unless asked for all of them (`aigit status --all-reverted`).
pub(super) const SHOWN: usize = 20;

pub(super) fn history(center: &Center, gitdir: &Path) -> Result<Vec<Value>> {
    let Some(dir) = read_dir_id(gitdir)? else {
        return Ok(Vec::new());
    };
    let result = center
        .ask(json!({"op":"changes", "dir_id":dir, "with":["landings","dir"], "on_disk":true}))?;
    let ours = center.machine_id()?;
    Ok(items(&result["changes"])
        .filter(|c| is_local_machine(c, &ours))
        .cloned()
        .collect())
}

/// Decoded revert/rollback commit message cached per revert commit SHA.
struct DecodedReason {
    agent: Option<String>,
    reason: String,
    body: String,
    default_rollback: bool,
}

/// Trunk order of every landing and revert commit involved. Only the interval
/// spanned by them is read: the lower bound is their common ancestor, so
/// neither commits before it nor later unrelated history are walked. All
/// directories share the order and the decoded revert messages.
#[derive(Default)]
pub(super) struct Reports {
    /// Position in `rev-list --topo-order` output: 0 is the newest.
    rank: HashMap<String, usize>,
    /// `None` when the revert commit or its `Aigit-Rollback` target commit is
    /// missing from git so the entry is skipped without failing `status` (W15).
    reasons: HashMap<String, Option<DecodedReason>>,
}

pub(super) struct RevertedList {
    pub items: Vec<Value>,
    pub total: usize,
    pub superseded: usize,
    pub skipped: usize,
}

/// Distinct live (unreverted) landing commits in `history` reduced to their
/// maximal (independent) tips so superseded checks are O(1) per revert row.
fn live_landing_heads(center: &Center, history: &[Value]) -> Result<Vec<String>> {
    let mut live = BTreeSet::new();
    for change in history {
        for l in items(&change["landings"]) {
            if l["reverted"].is_null()
                && let Some(commit) = l["main_commit"].as_str().filter(|s| !s.is_empty())
            {
                live.insert(commit);
            }
        }
    }
    let valid: Vec<&str> = live
        .into_iter()
        .filter(|id| center.git.commit_info(id).is_ok())
        .collect();
    if valid.len() <= 1 {
        return Ok(valid.into_iter().map(str::to_owned).collect());
    }
    let mut heads: Vec<String> = Vec::new();
    for batch in valid.chunks(128) {
        let mut args = vec!["merge-base", "--independent"];
        args.extend(heads.iter().map(String::as_str));
        args.extend_from_slice(batch);
        let out = center.git.run(&args)?;
        heads = out
            .lines()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .collect();
    }
    Ok(heads)
}

/// `(change, landing, landing commit, revert commit)` for each reverted landing.
fn rows(history: &[Value]) -> impl Iterator<Item = (&Value, &Value, &str, &str)> {
    history.iter().flat_map(|change| {
        items(&change["landings"]).filter_map(move |l| {
            Some((
                change,
                l,
                l["main_commit"].as_str()?,
                l["reverted"].as_str()?,
            ))
        })
    })
}

/// `git merge-base --octopus`; `None` when the commits share no history (a
/// rewritten trunk), which git reports as exit code 1 without output.
fn merge_base(center: &Center, first: &str, rest: &[&str]) -> Result<Option<String>> {
    let mut args = vec!["merge-base", "--octopus", first];
    args.extend_from_slice(rest);
    let out = center.git.exec(&args, &[], None)?;
    match (out.code, out.stdout.trim()) {
        (0, base) if !base.is_empty() => Ok(Some(base.into())),
        (1, "") => Ok(None),
        _ => err(
            "git",
            format!("git {} 失败：{}", args.join(" "), out.stderr.trim()),
        ),
    }
}

/// Common ancestors bounding `ids`: one per unrelated history, normally one.
fn lower_bounds(center: &Center, ids: &[&str]) -> Result<Vec<String>> {
    let mut bounds = vec![ids[0].to_owned()];
    for batch in ids[1..].chunks(128) {
        if let Some(base) = merge_base(center, &bounds[0], batch)? {
            bounds[0] = base;
            continue;
        }
        'ids: for id in batch {
            for bound in bounds.iter_mut() {
                if let Some(base) = merge_base(center, bound, &[id])? {
                    *bound = base;
                    continue 'ids;
                }
            }
            bounds.push((*id).to_owned());
        }
    }
    Ok(bounds)
}

/// Strip `Aigit-*` trailer lines from a revert/rollback commit message:
/// drops `Aigit-*` lines from the final paragraph (git's trailer block), then
/// trims trailing blank lines and caller-supplied `Aigit-*` trailers (such as
/// `Aigit-Multi-Yield:` written before the kernel appended `Aigit-Rollback:`).
fn strip_aigit_trailers(raw: &str) -> String {
    let mut lines: Vec<&str> = raw.lines().collect();
    while lines.last().is_some_and(|l| l.trim().is_empty()) {
        lines.pop();
    }
    if lines.is_empty() {
        return String::new();
    }
    let last_para_start = lines
        .iter()
        .rposition(|l| l.trim().is_empty())
        .map_or(0, |blank| blank + 1);
    let mut kept: Vec<&str> = lines[..last_para_start].to_vec();
    let tail: Vec<&str> = lines[last_para_start..]
        .iter()
        .copied()
        .filter(|l| !l.starts_with("Aigit-"))
        .collect();
    if !tail.is_empty() {
        kept.extend(tail);
    }
    while kept
        .last()
        .is_some_and(|l| l.trim().is_empty() || l.starts_with("Aigit-"))
    {
        kept.pop();
    }
    let first = kept
        .iter()
        .position(|l| !l.trim().is_empty())
        .unwrap_or(kept.len());
    kept[first..].join("\n")
}

/// Split a trailer-stripped revert reason into `(title, body)` following git's
/// paragraph rule (first paragraph is the title, remaining paragraphs are the
/// body). When a single-paragraph message has multiple lines (e.g. legacy
/// multi-machine yield commits without blank lines), line 1 becomes the title
/// and the following lines become the body so human text is never cut off.
pub(crate) fn split_reason_title_body(reason: &str) -> (String, String) {
    let lines: Vec<&str> = reason.lines().collect();
    let start = lines
        .iter()
        .position(|l| !l.trim().is_empty())
        .unwrap_or(lines.len());
    let end = lines
        .iter()
        .rposition(|l| !l.trim().is_empty())
        .map_or(start, |i| i + 1);
    let lines = &lines[start..end];
    if lines.is_empty() {
        return (String::new(), String::new());
    }
    if let Some(blank) = lines.iter().position(|l| l.trim().is_empty()) {
        let title = lines[..blank]
            .iter()
            .map(|l| l.trim())
            .filter(|l| !l.is_empty())
            .collect::<Vec<_>>()
            .join(" ");
        let body_lines = &lines[blank + 1..];
        let body_start = body_lines
            .iter()
            .position(|l| !l.trim().is_empty())
            .unwrap_or(body_lines.len());
        let body = body_lines[body_start..]
            .iter()
            .map(|l| l.trim_end())
            .collect::<Vec<_>>()
            .join("\n");
        (title, body)
    } else {
        let title = lines[0].trim().to_string();
        let body = lines[1..]
            .iter()
            .map(|l| l.trim_end())
            .collect::<Vec<_>>()
            .join("\n");
        (title, body)
    }
}

/// Whether `reason` is what the kernel writes for a rollback without `-m`
/// (`aigit_core::message::rollback`).
fn default_rollback_reason(reason: &str, target: &str, subject: &str) -> bool {
    reason == format!("退回到 {}：{}", &target[..target.len().min(12)], subject)
}

/// Whether `reason` is what the kernel writes for a revert without `-m`
/// (`aigit_core::message::revert`): named after the landing's subject, or its
/// change or commit when the subject is empty.
fn default_revert_reason(reason: &str, subject: &str, change: &str, landing: &str) -> bool {
    let what = match subject.trim() {
        "" if !change.is_empty() => &change[..8.min(change.len())],
        "" => &landing[..12.min(landing.len())],
        title => title,
    };
    reason == format!("撤回：{what}")
}

impl Reports {
    pub(super) fn new<'a>(
        center: &Center,
        histories: impl Iterator<Item = &'a [Value]>,
    ) -> Result<Self> {
        let mut result = Self::default();
        let mut reverted = 0;
        let mut candidates = BTreeSet::new();
        for (_, _, landing, revert) in histories.flat_map(rows) {
            reverted += 1;
            candidates.insert(landing);
            candidates.insert(revert);
        }
        if reverted < 2 {
            return Ok(result);
        }
        let ids: Vec<_> = candidates
            .iter()
            .copied()
            .filter(|id| center.git.commit_info(id).is_ok())
            .collect();
        if ids.len() < 2 {
            return Ok(result);
        }
        let valid: BTreeSet<&str> = ids.iter().copied().collect();
        let mut query = ids.join("\n");
        for bound in lower_bounds(center, &ids)? {
            if let Ok(info) = center.git.commit_info(&bound) {
                for p in info.parents {
                    query.push_str(&format!("\n^{p}"));
                }
            }
        }
        query.push('\n');
        let order =
            center
                .git
                .run_env(&["rev-list", "--topo-order", "--stdin"], &[], Some(&query))?;
        result.rank = order
            .lines()
            .filter(|id| valid.contains(id))
            .enumerate()
            .map(|(i, id)| (id.into(), i))
            .collect();
        Ok(result)
    }

    fn reason(&mut self, center: &Center, revert: &str) -> Result<Option<&DecodedReason>> {
        if !self.reasons.contains_key(revert) {
            let undo = match center.git.commit_info(revert) {
                Ok(info) => info,
                Err(e) if e.code == "not_found" => {
                    self.reasons.insert(revert.into(), None);
                    return Ok(None);
                }
                Err(e) => return Err(e),
            };
            let reason = strip_aigit_trailers(&undo.message);
            let (_, body) = split_reason_title_body(&reason);
            let default_rollback = if let Some(target) = undo
                .trailers(aigit_core::trailers::ROLLBACK)
                .into_iter()
                .find(|s| !s.is_empty())
            {
                let target_info = match center.git.commit_info(&target) {
                    Ok(info) => info,
                    Err(e) if e.code == "not_found" => {
                        self.reasons.insert(revert.into(), None);
                        return Ok(None);
                    }
                    Err(e) => return Err(e),
                };
                default_rollback_reason(&reason, &target, target_info.subject())
            } else {
                false
            };
            self.reasons.insert(
                revert.into(),
                Some(DecodedReason {
                    agent: undo.trailers(aigit_core::trailers::AGENT).pop(),
                    reason,
                    body,
                    default_rollback,
                }),
            );
        }
        Ok(self.reasons[revert].as_ref())
    }

    /// This directory's reverted landings, newest revert first, at most
    /// `limit` of them (`None`: all), how many valid entries exist in total,
    /// and how many were skipped because their target commit was missing (W15).
    pub(super) fn list(
        &mut self,
        center: &Center,
        history: &[Value],
        limit: Option<usize>,
    ) -> Result<RevertedList> {
        let mut rows: Vec<_> = rows(history).collect();
        let rank = |id: &str| self.rank.get(id).copied().unwrap_or(usize::MAX);
        rows.sort_by_key(|(_, _, landing, revert)| (rank(revert), rank(landing)));
        let live_heads = if rows.is_empty() {
            Vec::new()
        } else {
            live_landing_heads(center, history)?
        };
        let mut list = Vec::new();
        let mut total = 0usize;
        let mut superseded_total = 0usize;
        let mut skipped = 0usize;
        for (change, landing, commit, revert) in rows {
            let info = match center.git.commit_info(commit) {
                Ok(info) => info,
                Err(e) if e.code == "not_found" => {
                    skipped += 1;
                    continue;
                }
                Err(e) => return Err(e),
            };
            let Some(decoded) = self.reason(center, revert)? else {
                skipped += 1;
                continue;
            };
            total += 1;
            let superseded = live_heads.iter().any(|live| {
                live != revert && center.git.is_ancestor(revert, live).unwrap_or(false)
            });
            if superseded {
                superseded_total += 1;
            }
            if limit.is_some_and(|n| list.len() >= n) {
                continue;
            }
            let default_reason = decoded.default_rollback
                || default_revert_reason(
                    &decoded.reason,
                    info.subject(),
                    change["id"].as_str().unwrap_or(""),
                    commit,
                );
            let reason = decoded.reason.clone();
            let reason_body = if default_reason {
                String::new()
            } else {
                decoded.body.clone()
            };
            let parent = match info.parents.first() {
                Some(parent) => center.git.tree_of(parent)?,
                None => center.git.empty_tree()?,
            };
            let files = center.git.changed_paths(&parent, &info.tree)?;
            list.push(json!({
                "landing": commit,
                "revert_commit": revert,
                "landing_agent": info.trailers(aigit_core::trailers::AGENT).pop(),
                "revert_agent": decoded.agent,
                "change": change["id"],
                "version": landing["version"],
                "title": info.subject(),
                "reason": reason,
                "reason_body": reason_body,
                "default_reason": default_reason,
                "superseded": superseded,
                "files": files,
            }));
        }
        Ok(RevertedList {
            items: list,
            total,
            superseded: superseded_total,
            skipped,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::{default_revert_reason, split_reason_title_body, strip_aigit_trailers};

    #[test]
    fn default_reason_names_landing_like_the_kernel() {
        assert!(default_revert_reason("撤回：加缓存", "加缓存", "c1", "l1"));
        assert!(default_revert_reason(
            "撤回：加缓存",
            " 加缓存 ",
            "c1",
            "l1"
        ));
        assert!(!default_revert_reason("撤回：别的", "加缓存", "c1", "l1"));
        let change = "0123456789abcdef";
        let landing = "fedcba9876543210fedc";
        assert!(default_revert_reason("撤回：01234567", "", change, landing));
        assert!(default_revert_reason("撤回：fedcba987654", "", "", landing));
        assert!(!default_revert_reason("撤回：", "", change, landing));
    }

    #[test]
    fn strips_aigit_trailers_and_splits_single_and_multi_paragraph_messages() {
        let legacy = "让路：冲突先撤下\n内容没丢，在原来的落地提交里。\nAigit-Multi-Yield: m-123\n\nAigit-Rollback: t1\nAigit-Revert: l1\n";
        let cleaned = strip_aigit_trailers(legacy);
        assert_eq!(cleaned, "让路：冲突先撤下\n内容没丢，在原来的落地提交里。");
        assert_eq!(
            split_reason_title_body(&cleaned),
            (
                "让路：冲突先撤下".to_string(),
                "内容没丢，在原来的落地提交里。".to_string()
            )
        );

        let multi = "让路：冲突先撤下\n\n内容没丢，在原来的落地提交里。\n第二行说明。\n\nAigit-Multi-Yield: m-123\n\nAigit-Rollback: t1\nAigit-Revert: l1\n";
        let cleaned_multi = strip_aigit_trailers(multi);
        assert_eq!(
            cleaned_multi,
            "让路：冲突先撤下\n\n内容没丢，在原来的落地提交里。\n第二行说明。"
        );
        assert_eq!(
            split_reason_title_body(&cleaned_multi),
            (
                "让路：冲突先撤下".to_string(),
                "内容没丢，在原来的落地提交里。\n第二行说明。".to_string()
            )
        );

        let wrapped_subject = "第一行标题\n第二行续写\n\n正文第一行\n\nAigit-Revert: l1\n";
        assert_eq!(
            split_reason_title_body(&strip_aigit_trailers(wrapped_subject)),
            (
                "第一行标题 第二行续写".to_string(),
                "正文第一行".to_string()
            )
        );

        let single = "测试失败\n\nAigit-Revert: l1\n";
        assert_eq!(
            split_reason_title_body(&strip_aigit_trailers(single)),
            ("测试失败".to_string(), String::new())
        );
    }
}
