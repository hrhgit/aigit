//! Landing history for `status` and `dirs --status`, including closed changes.
//!
//! `reverted` lists this directory's reverted landings, the newest revert
//! first: ordered by where the revert commit sits on trunk, then (several
//! landings taken back by one `revert --to`) by where the landing sits, newer
//! first. `reverted_total` counts them all.
use super::origin::{is_local_machine, read_dir_id};
use super::{ask, items};
use crate::center::Center;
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
    let result = ask(
        center,
        json!({"op":"changes", "dir_id":dir, "with":["landings","dir"], "on_disk":true}),
    )?;
    let ours = center.machine_id()?;
    Ok(items(&result["changes"])
        .filter(|c| is_local_machine(c, &ours))
        .cloned()
        .collect())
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
    reasons: HashMap<String, Option<(String, bool)>>,
}

pub(super) struct RevertedList {
    pub items: Vec<Value>,
    pub total: usize,
    pub skipped: usize,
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

    fn reason(&mut self, center: &Center, revert: &str) -> Result<Option<&(String, bool)>> {
        if !self.reasons.contains_key(revert) {
            let undo = match center.git.commit_info(revert) {
                Ok(info) => info,
                Err(e) if e.code == "not_found" => {
                    self.reasons.insert(revert.into(), None);
                    return Ok(None);
                }
                Err(e) => return Err(e),
            };
            let message = undo.message.trim_end();
            let (body, trailers) = message.rsplit_once("\n\n").unwrap_or(("", message));
            let tail = trailers
                .lines()
                .filter(|l| !l.starts_with("Aigit-"))
                .collect::<Vec<_>>()
                .join("\n");
            let reason = [body, &tail]
                .into_iter()
                .filter(|p| !p.is_empty())
                .collect::<Vec<_>>()
                .join("\n\n");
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
            self.reasons
                .insert(revert.into(), Some((reason, default_rollback)));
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
        let mut list = Vec::new();
        let mut total = 0usize;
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
            let Some((reason, default_rollback)) = self.reason(center, revert)? else {
                skipped += 1;
                continue;
            };
            total += 1;
            if limit.is_some_and(|n| list.len() >= n) {
                continue;
            }
            let default_reason = *default_rollback
                || default_revert_reason(
                    reason,
                    info.subject(),
                    change["id"].as_str().unwrap_or(""),
                    commit,
                );
            let reason = reason.clone();
            let parent = match info.parents.first() {
                Some(parent) => center.git.tree_of(parent)?,
                None => center.git.empty_tree()?,
            };
            let files = center.git.changed_paths(&parent, &info.tree)?;
            list.push(json!({
                "landing": commit,
                "revert_commit": revert,
                "change": change["id"],
                "version": landing["version"],
                "title": info.subject(),
                "reason": reason,
                "default_reason": default_reason,
                "files": files,
            }));
        }
        Ok(RevertedList {
            items: list,
            total,
            skipped,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::default_revert_reason;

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
}
