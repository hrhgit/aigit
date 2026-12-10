//! Reachable trunk history queries (`step_batches`, `main_diff`, `first_parent_lca`)
//! answered in-process via `gix` (`inside/history.rs`) with full `git` CLI parity.
use super::{Git, Ident};
use crate::error::Result;
use std::collections::{HashMap, HashSet};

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
    /// Commits in `fork..from` to undo before replaying `batches` (non-empty only
    /// when `!rewritten && !full_replay` and `from` is off `to`'s first-parent line).
    pub undone_commits: Vec<String>,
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
    let mut state = vec![0u8; commits.len()]; // 0=unvisited, 1=visiting, 2=done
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

fn parse_step_log(out: &str) -> Vec<StepCommit> {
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
        if a == b {
            return self.rev(a);
        }
        if let Some(found) = self.inside(|lib| lib.first_parent_lca(a, b)) {
            return Ok(found);
        }
        let (Some(aid), Some(bid)) = (self.rev(a)?, self.rev(b)?) else {
            return Ok(None);
        };
        if aid == bid || self.is_first_parent_ancestor(&bid, &aid)? {
            return Ok(Some(bid));
        }
        if self.is_first_parent_ancestor(&aid, &bid)? {
            return Ok(Some(aid));
        }
        let a_list = self.run(&["rev-list", "--first-parent", &aid])?;
        let b_list = self.run(&["rev-list", "--first-parent", &bid])?;
        let b_set: HashSet<&str> = b_list.lines().filter(|l| !l.is_empty()).collect();
        Ok(a_list
            .lines()
            .find(|l| !l.is_empty() && b_set.contains(l))
            .map(str::to_string))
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
    /// oldest first. When `stop` is `Some`, it must lie on `to`'s first-parent line.
    pub fn step_batches(&self, stop: Option<&str>, to: &str) -> Result<Vec<StepBatch>> {
        if let Some(s) = stop
            && s == to
        {
            return Ok(Vec::new());
        }
        if let Some(batches) = self.inside(|lib| lib.step_batches(stop, to)) {
            return Ok(batches);
        }
        let range = match stop {
            Some(s) => format!("{s}..{to}"),
            None => to.to_string(),
        };
        let out = self.run(&[
            "log",
            "-z",
            "--first-parent",
            "--reverse",
            "--format=%H %P%n%an%n%ae%n%B",
            &range,
        ])?;
        let fp_commits = parse_step_log(&out);
        let mut batches = Vec::with_capacity(fp_commits.len());
        for fp in fp_commits {
            let first_parent = fp.parents.first().cloned();
            if fp.parents.len() <= 1 {
                batches.push(StepBatch {
                    tip_id: fp.id.clone(),
                    first_parent,
                    commits: vec![fp],
                });
            } else {
                let prev = fp.parents[0].as_str();
                let commits = self.range_commits(Some(prev), &fp.id)?;
                batches.push(StepBatch {
                    tip_id: fp.id,
                    first_parent,
                    commits,
                });
            }
        }
        Ok(batches)
    }

    /// Inspect how `to` relates to `from` (`meta.last_main`) for reconciliation:
    /// - Fast path: single non-merge step (`to.parents == [from]`) reads only `to`.
    /// - Descendant on first-parent line: incremental `step_batches(Some(from), to)`.
    /// - Descendant off first-parent line: undo `fork..from` and replay `fork..to`.
    /// - Non-descendant (or missing `from`): `rewritten = true`, full replay `root..to`.
    pub fn main_diff(&self, from: &str, to: &str) -> Result<MainDiff> {
        if from == to {
            return Ok(MainDiff {
                rewritten: false,
                undone_commits: Vec::new(),
                full_replay: false,
                batches: Vec::new(),
            });
        }
        let to_commit = self.step_commit(to)?;
        if to_commit.parents.len() == 1 && to_commit.parents[0] == from {
            return Ok(MainDiff {
                rewritten: false,
                undone_commits: Vec::new(),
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
                undone_commits: Vec::new(),
                full_replay: true,
                batches: self.step_batches(None, &to_commit.id)?,
            });
        };
        if from_id == to_commit.id {
            return Ok(MainDiff {
                rewritten: false,
                undone_commits: Vec::new(),
                full_replay: false,
                batches: Vec::new(),
            });
        }
        // Check first-parent LCA before general `is_ancestor`: when `from` lies
        // on `to`'s first-parent line (the common fast-forward case), lockstep
        // LCA finds `fork == from_id` in O(distance) without scanning older history.
        let fork = self.first_parent_lca(&to_commit.id, &from_id)?;
        if fork.as_deref() == Some(from_id.as_str()) {
            return Ok(MainDiff {
                rewritten: false,
                undone_commits: Vec::new(),
                full_replay: false,
                batches: self.step_batches(Some(&from_id), &to_commit.id)?,
            });
        }
        if !self.is_ancestor(&from_id, &to_commit.id)? {
            return Ok(MainDiff {
                rewritten: true,
                undone_commits: Vec::new(),
                full_replay: true,
                batches: self.step_batches(None, &to_commit.id)?,
            });
        }
        match fork {
            Some(fork) => {
                let mut undone_commits = self.range_commit_ids(&fork, &from_id)?;
                undone_commits.sort();
                let batches = self.step_batches(Some(&fork), &to_commit.id)?;
                Ok(MainDiff {
                    rewritten: false,
                    undone_commits,
                    full_replay: false,
                    batches,
                })
            }
            None => Ok(MainDiff {
                rewritten: false,
                undone_commits: Vec::new(),
                full_replay: true,
                batches: self.step_batches(None, &to_commit.id)?,
            }),
        }
    }
}
