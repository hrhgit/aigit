//! Reachable trunk history queries (`step_batches`, `main_diff`, `first_parent_lca`,
//! `verify_range_complete`) answered in-process via `gix` (`inside/history.rs`)
//! with full `git` CLI parity.
use super::{Git, Ident, is_id};
use crate::error::Result;
use std::collections::HashMap;

/// One commit read from reachable trunk history, carrying all of its parents.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StepCommit {
    pub id: String,
    pub parents: Vec<String>,
    pub author: Ident,
    pub message: String,
}

/// One first-parent step along `main` together with every commit newly brought
/// into reachable history by that step (`first_parent..tip_id` across all
/// parents), in deterministic topological order (parents before children, `tip_id` last).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StepBatch {
    pub tip_id: String,
    pub first_parent: Option<String>,
    pub commits: Vec<StepCommit>,
}

/// How `refs/aigit/main` (`to`) relates to `meta.last_main` (`from`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MainDiff {
    /// True when `from` is NOT an ancestor of `to` (main was rewritten/reset).
    pub rewritten: bool,
    /// First-parent steps back from `from` to `fork` when `!rewritten && !full_replay`
    /// (`0` for first-parent fast-forward).
    pub fork_steps_back: u64,
    /// Sorted list of commits strictly in `from..to` when `!rewritten` and
    /// `batches` re-scans commits already reachable from `from` (side-branch
    /// merge or `fork == None`). `None` when every commit in `batches` is
    /// already in `from..to` (or when `rewritten`).
    pub new_commit_ids: Option<Vec<String>>,
    /// True when a full replay from root of `to` is required (`rewritten`, or
    /// `from` and `to` share no first-parent commit).
    pub full_replay: bool,
    /// Oldest-first first-parent steps to apply (`fork..to` or `root..to`).
    pub batches: Vec<StepBatch>,
}

/// Deterministically sort `commits` (the exact set of commits in `hidden..tip`)
/// in topological order (parents before children), visiting `parents` in git
/// parent order (`p1` before `p2`) so `tip_id` is always last.
pub(crate) fn topo_sort_batch(commits: Vec<StepCommit>, tip_id: &str) -> Vec<StepCommit> {
    if commits.len() <= 1 {
        return commits;
    }
    let mut by_id: HashMap<String, usize> = HashMap::with_capacity(commits.len());
    for (i, c) in commits.iter().enumerate() {
        by_id.insert(c.id.clone(), i);
    }
    let Some(&tip_idx) = by_id.get(tip_id) else {
        return commits;
    };
    let mut state = vec![0u8; commits.len()];
    let mut order = Vec::with_capacity(commits.len());
    let mut stack: Vec<(usize, usize)> = vec![(tip_idx, 0)];
    state[tip_idx] = 1;
    while let Some((idx, next_p)) = stack.last_mut() {
        let idx = *idx;
        if *next_p < commits[idx].parents.len() {
            let p_id = &commits[idx].parents[*next_p];
            *next_p += 1;
            if let Some(&p_idx) = by_id.get(p_id.as_str())
                && state[p_idx] == 0
            {
                state[p_idx] = 1;
                stack.push((p_idx, 0));
            }
        } else {
            state[idx] = 2;
            order.push(idx);
            stack.pop();
        }
    }
    for (i, &st) in state.iter().enumerate() {
        if st == 0 {
            order.push(i);
        }
    }
    let mut slots: Vec<Option<StepCommit>> = commits.into_iter().map(Some).collect();
    order.into_iter().filter_map(|i| slots[i].take()).collect()
}

/// Partition the complete commit set `stop..tip_id` (or `root..tip_id`) into
/// oldest-first first-parent `StepBatch`es in a single O(V + E) pass. Shared by
/// both `gix` (`inside/history.rs`) and `git` CLI (`git/history.rs`).
pub(crate) fn build_step_batches(
    commits: Vec<StepCommit>,
    stop: Option<&str>,
    tip_id: &str,
) -> Vec<StepBatch> {
    if commits.is_empty() {
        return Vec::new();
    }
    let mut by_id: HashMap<String, StepCommit> = HashMap::with_capacity(commits.len());
    for c in commits {
        by_id.insert(c.id.clone(), c);
    }
    let mut fp_chain = Vec::new();
    let mut cur = Some(tip_id.to_string());
    while let Some(id) = cur {
        if stop == Some(id.as_str()) {
            break;
        }
        let Some(c) = by_id.get(&id) else {
            break;
        };
        let next = c.parents.first().cloned();
        fp_chain.push(id);
        cur = next;
    }
    fp_chain.reverse();

    let mut batches = Vec::with_capacity(fp_chain.len());
    for fp_id in fp_chain {
        let Some(fp) = by_id.remove(&fp_id) else {
            continue;
        };
        let first_parent = fp.parents.first().cloned();
        if fp.parents.len() <= 1 {
            batches.push(StepBatch {
                tip_id: fp.id.clone(),
                first_parent,
                commits: vec![fp],
            });
            continue;
        }
        // Merge step: collect every commit still in `by_id` reachable from `fp`.
        // Commits reachable from earlier steps or `stop` are already absent from `by_id`.
        let mut stack: Vec<String> = fp.parents.clone();
        let mut raw = vec![fp];
        while let Some(pid) = stack.pop() {
            if let Some(c) = by_id.remove(&pid) {
                for gp in &c.parents {
                    if by_id.contains_key(gp) {
                        stack.push(gp.clone());
                    }
                }
                raw.push(c);
            }
        }
        let sorted = topo_sort_batch(raw, &fp_id);
        batches.push(StepBatch {
            tip_id: fp_id,
            first_parent,
            commits: sorted,
        });
    }
    batches
}

/// Parse `git log -z --format=%H %P%n%an%n%ae%n%B` output into `StepCommit`s.
pub(super) fn parse_step_log(out: &str) -> Vec<StepCommit> {
    let mut commits = Vec::new();
    for rec in out.split('\0') {
        let rec = rec.trim_start_matches(['\n', '\r']);
        let (ids, rest) = rec.split_once('\n').unwrap_or((rec, ""));
        let mut ids = ids.split(' ');
        let Some(id) = ids.next().filter(|id| !id.is_empty()) else {
            continue;
        };
        let parents: Vec<String> = ids.filter(|p| !p.is_empty()).map(str::to_string).collect();
        let (name, rest) = rest.split_once('\n').unwrap_or((rest, ""));
        let (email, message) = rest.split_once('\n').unwrap_or((rest, ""));
        commits.push(StepCommit {
            id: id.to_string(),
            parents,
            author: Ident {
                name: name.to_string(),
                email: email.to_string(),
            },
            message: message.to_string(),
        });
    }
    commits
}

fn parse_cached_lca(raw: &str) -> Option<(String, u64, u64)> {
    if raw.is_empty() {
        return None;
    }
    let mut parts = raw.split(':');
    let sha = parts.next()?.to_string();
    let da = parts.next()?.parse::<u64>().ok()?;
    let db = parts.next()?.parse::<u64>().ok()?;
    Some((sha, da, db))
}

impl Git {
    /// Read one commit with all parents, author, and message.
    pub(crate) fn step_commit(&self, sha: &str) -> Result<StepCommit> {
        if let Some(c) = self.inside(|lib| lib.step_commit(sha)) {
            return Ok(c);
        }
        let out = self.run(&["log", "-1", "-z", "--format=%H %P%n%an%n%ae%n%B", sha])?;
        if let Some(c) = parse_step_log(&out).into_iter().next() {
            return Ok(c);
        }
        let info = self.commit_info(sha)?;
        Ok(StepCommit {
            id: info.sha,
            parents: info.parents,
            author: info.author,
            message: info.message,
        })
    }

    /// Highest common commit on the first-parent chains of `a` and `b`, or
    /// `None` if their first-parent chains have no commit in common.
    pub fn first_parent_lca(&self, a: &str, b: &str) -> Result<Option<String>> {
        Ok(self.first_parent_lca_with_dist(a, b)?.map(|(id, _, _)| id))
    }

    /// Cached `(lca, dist_from_a, dist_from_b)` along first-parent chains.
    pub(crate) fn first_parent_lca_with_dist(
        &self,
        a: &str,
        b: &str,
    ) -> Result<Option<(String, u64, u64)>> {
        if a == b {
            return Ok(self.rev(a)?.map(|id| (id, 0, 0)));
        }
        let cacheable = is_id(a) && is_id(b);
        if cacheable {
            let key = format!("fplca:{a}:{b}");
            if let Some(raw) = self.facts.lock().unwrap().get(&key).cloned() {
                return Ok(parse_cached_lca(&raw));
            }
        }
        let res = self.compute_first_parent_lca(a, b)?;
        if cacheable {
            let mut map = self.facts.lock().unwrap();
            match &res {
                Some((lca, da, db)) => {
                    map.insert(format!("fplca:{a}:{b}"), format!("{lca}:{da}:{db}"));
                    map.insert(format!("fplca:{b}:{a}"), format!("{lca}:{db}:{da}"));
                }
                None => {
                    map.insert(format!("fplca:{a}:{b}"), String::new());
                    map.insert(format!("fplca:{b}:{a}"), String::new());
                }
            }
        }
        Ok(res)
    }

    fn compute_first_parent_lca(&self, a: &str, b: &str) -> Result<Option<(String, u64, u64)>> {
        if let Some(found) = self.inside(|lib| lib.first_parent_lca_with_dist(a, b)) {
            return Ok(found);
        }
        let (Some(aid), Some(bid)) = (self.rev(a)?, self.rev(b)?) else {
            return Ok(None);
        };
        if aid == bid {
            return Ok(Some((aid, 0, 0)));
        }
        let a_list = self.run(&["rev-list", "--first-parent", &aid])?;
        let mut a_lines: Vec<&str> = Vec::new();
        for (da, line) in a_list.lines().filter(|l| !l.is_empty()).enumerate() {
            if line == bid {
                return Ok(Some((bid, da as u64, 0)));
            }
            a_lines.push(line);
        }
        let b_list = self.run(&["rev-list", "--first-parent", &bid])?;
        let b_pos: HashMap<&str, u64> = b_list
            .lines()
            .filter(|l| !l.is_empty())
            .enumerate()
            .map(|(i, l)| (l, i as u64))
            .collect();
        for (da, line) in a_lines.into_iter().enumerate() {
            if let Some(&db) = b_pos.get(line) {
                return Ok(Some((line.to_string(), da as u64, db)));
            }
        }
        Ok(None)
    }

    /// All commits reachable from `tip` and not reachable from `hidden` (if any),
    /// sorted in deterministic topological order with `tip` last.
    pub fn range_commits(&self, hidden: Option<&str>, tip: &str) -> Result<Vec<StepCommit>> {
        if let Some(commits) = self.inside(|lib| lib.range_commits(hidden, tip)) {
            return Ok(commits);
        }
        let Some(tip_id) = self.rev(tip)? else {
            return Ok(Vec::new());
        };
        let range = match hidden {
            Some(h) => {
                let Some(hid) = self.rev(h)? else {
                    return Ok(Vec::new());
                };
                if hid == tip_id {
                    return Ok(Vec::new());
                }
                format!("{hid}..{tip_id}")
            }
            None => tip_id.clone(),
        };
        let out = self.run(&["log", "-z", "--format=%H %P%n%an%n%ae%n%B", &range])?;
        Ok(topo_sort_batch(parse_step_log(&out), &tip_id))
    }

    /// Commit SHAs reachable from `tip` and not reachable from `hidden`.
    pub(crate) fn range_commit_ids(&self, hidden: &str, tip: &str) -> Result<Vec<String>> {
        if hidden == tip {
            return Ok(Vec::new());
        }
        if let Some(ids) = self.inside(|lib| lib.range_commit_ids(hidden, tip)) {
            return Ok(ids);
        }
        let range = format!("{hidden}..{tip}");
        let out = self.run(&["rev-list", &range])?;
        Ok(out
            .lines()
            .filter(|l| !l.is_empty())
            .map(str::to_string)
            .collect())
    }

    /// First-parent steps after `stop` (or from root when `None`) up to `to`,
    /// oldest first, built in one single pass over `stop..to`.
    pub fn step_batches(&self, stop: Option<&str>, to: &str) -> Result<Vec<StepBatch>> {
        if let Some(s) = stop
            && s == to
        {
            return Ok(Vec::new());
        }
        if let Some(batches) = self.inside(|lib| lib.step_batches(stop, to)) {
            return Ok(batches);
        }
        let Some(tip_id) = self.rev(to)? else {
            return Ok(Vec::new());
        };
        let stop_id = match stop {
            Some(s) => self.rev(s)?,
            None => None,
        };
        if stop_id.as_deref() == Some(tip_id.as_str()) {
            return Ok(Vec::new());
        }
        let range = match &stop_id {
            Some(s) => format!("{s}..{tip_id}"),
            None => tip_id.clone(),
        };
        let out = self.run(&["log", "-z", "--format=%H %P%n%an%n%ae%n%B", &range])?;
        Ok(build_step_batches(
            parse_step_log(&out),
            stop_id.as_deref(),
            &tip_id,
        ))
    }

    /// Verify every commit, tree, and blob newly introduced in `from..to` is
    /// present in the object database before moving `refs/aigit/main`.
    pub(crate) fn verify_range_complete(&self, from: &str, to: &str) -> Result<()> {
        if from == to {
            return Ok(());
        }
        if self.inside(|lib| lib.verify_range_complete(from, to)) == Some(true) {
            return Ok(());
        }
        let range = format!("{from}..{to}");
        let _ = self.run(&[
            "rev-list",
            "--objects",
            "--missing=error",
            "--count",
            &range,
        ])?;
        Ok(())
    }

    /// Inspect how `to` relates to `from` (`meta.last_main`) for reconciliation.
    pub fn main_diff(&self, from: &str, to: &str) -> Result<MainDiff> {
        if from == to {
            return Ok(empty_diff());
        }
        let to_commit = self.step_commit(to)?;
        if to_commit.parents.len() == 1 && to_commit.parents[0] == from {
            return Ok(MainDiff {
                rewritten: false,
                fork_steps_back: 0,
                new_commit_ids: None,
                full_replay: false,
                batches: vec![StepBatch {
                    tip_id: to_commit.id.clone(),
                    first_parent: Some(from.to_string()),
                    commits: vec![to_commit],
                }],
            });
        }
        let Some(from_id) = self.rev(from)? else {
            return Ok(MainDiff {
                rewritten: true,
                fork_steps_back: 0,
                new_commit_ids: None,
                full_replay: true,
                batches: self.step_batches(None, &to_commit.id)?,
            });
        };
        if from_id == to_commit.id {
            return Ok(empty_diff());
        }
        let lca = self.first_parent_lca_with_dist(&to_commit.id, &from_id)?;
        if let Some((ref fork, _, 0)) = lca
            && fork == &from_id
        {
            return Ok(MainDiff {
                rewritten: false,
                fork_steps_back: 0,
                new_commit_ids: None,
                full_replay: false,
                batches: self.step_batches(Some(&from_id), &to_commit.id)?,
            });
        }
        if !self.is_ancestor(&from_id, &to_commit.id)? {
            return Ok(MainDiff {
                rewritten: true,
                fork_steps_back: 0,
                new_commit_ids: None,
                full_replay: true,
                batches: self.step_batches(None, &to_commit.id)?,
            });
        }
        let mut new_ids = self.range_commit_ids(&from_id, &to_commit.id)?;
        new_ids.sort();
        match lca {
            Some((fork, _, dist_from)) => Ok(MainDiff {
                rewritten: false,
                fork_steps_back: dist_from,
                new_commit_ids: Some(new_ids),
                full_replay: false,
                batches: self.step_batches(Some(&fork), &to_commit.id)?,
            }),
            None => Ok(MainDiff {
                rewritten: false,
                fork_steps_back: 0,
                new_commit_ids: Some(new_ids),
                full_replay: true,
                batches: self.step_batches(None, &to_commit.id)?,
            }),
        }
    }
}

fn empty_diff() -> MainDiff {
    MainDiff {
        rewritten: false,
        fork_steps_back: 0,
        new_commit_ids: None,
        full_replay: false,
        batches: Vec::new(),
    }
}
