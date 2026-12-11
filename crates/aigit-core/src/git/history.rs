//! Reachable trunk history queries (`step_batches`, `range_commits`,
//! `verify_range_complete`). Both backends use the same git object enumeration for
//! shared advances, and reuse its commit metadata during reconcile.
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

    /// All commits reachable from `tip` and not reachable from `hidden` (if any),
    /// sorted in deterministic topological order with `tip` last.
    pub fn range_commits(&self, hidden: Option<&str>, tip: &str) -> Result<Vec<StepCommit>> {
        if let Some(from) = hidden
            && let Some(commits) = self
                .history_cache
                .lock()
                .unwrap()
                .range
                .get(&(from.to_owned(), tip.to_owned()))
                .cloned()
        {
            return Ok(commits);
        }
        let commits = self.read_range(hidden, tip)?;
        if let Some(from) = hidden
            && is_id(from)
            && is_id(tip)
        {
            self.history_cache
                .lock()
                .unwrap()
                .range
                .insert((from.to_owned(), tip.to_owned()), commits.clone());
        }
        Ok(commits)
    }

    fn read_range(&self, hidden: Option<&str>, tip: &str) -> Result<Vec<StepCommit>> {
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

    /// First-parent steps after `stop` (or from root when `None`) up to `to`,
    /// oldest first, built in one single pass over `stop..to` and cached per request.
    pub fn step_batches(&self, stop: Option<&str>, to: &str) -> Result<Vec<StepBatch>> {
        if let Some(s) = stop
            && s == to
        {
            return Ok(Vec::new());
        }
        let cacheable = is_id(to) && stop.is_none_or(is_id);
        let cache_key = cacheable.then(|| (stop.map(str::to_string), to.to_string()));
        if let Some(key) = &cache_key
            && let Some(cached) = self
                .history_cache
                .lock()
                .unwrap()
                .step_batches
                .get(key)
                .cloned()
        {
            return Ok(cached);
        }
        let batches = if let Some(batches) = self.inside(|lib| lib.step_batches(stop, to)) {
            batches
        } else {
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
            build_step_batches(parse_step_log(&out), stop_id.as_deref(), &tip_id)
        };
        if let Some(key) = cache_key {
            self.history_cache
                .lock()
                .unwrap()
                .step_batches
                .insert(key, batches.clone());
        }
        Ok(batches)
    }

    /// Verify every commit, tree, and blob newly introduced in `from..to` is
    /// present in the object database before moving `refs/aigit/main`. Never
    /// triggers promisor lazy fetch (`GIT_NO_LAZY_FETCH=1`, R-24). When
    /// successful, retain the parsed commit range for reconciliation.
    pub(crate) fn verify_range_complete(&self, from: &str, to: &str) -> Result<bool> {
        let range = format!("{from}..{to}");
        let out = self.run_env(
            &[
                "rev-list",
                "--objects",
                "--missing=error",
                "--no-object-names",
                "--no-commit-header",
                "--format=%x00%H %P%n%an%n%ae%n%B%x00",
                &range,
            ],
            &[("GIT_NO_LAZY_FETCH", "1")],
            None,
        )?;
        let commits: Vec<_> = out
            .split('\0')
            .skip(1)
            .step_by(2)
            .flat_map(parse_step_log)
            .collect();
        let descendant = commits.iter().any(|c| c.parents.iter().any(|p| p == from));
        self.cache_range(from, to, topo_sort_batch(commits, to));
        Ok(descendant)
    }

    pub(crate) fn cache_range(&self, from: &str, to: &str, commits: Vec<StepCommit>) {
        self.history_cache
            .lock()
            .unwrap()
            .range
            .insert((from.to_owned(), to.to_owned()), commits);
    }

    pub(crate) fn commit_trailers(&self, c: &StepCommit) -> crate::message::CommitTrailers {
        self.history_cache
            .lock()
            .unwrap()
            .trailers
            .entry(c.id.clone())
            .or_insert_with(|| crate::message::CommitTrailers::parse(&c.message))
            .clone()
    }

    /// Re-read only commits from the old trunk that must be reordered by a side merge.
    pub(crate) fn commits_by_id(&self, ids: &[String]) -> Result<Vec<StepCommit>> {
        self.history_from_ids(ids, false)
    }

    /// Complete a rewritten history from parents excluded by the first range.
    pub(crate) fn history_from_roots(&self, roots: &[String]) -> Result<Vec<StepCommit>> {
        self.history_from_ids(roots, true)
    }

    fn history_from_ids(&self, ids: &[String], walk: bool) -> Result<Vec<StepCommit>> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let mut args = vec!["log", "-z", "--format=%H %P%n%an%n%ae%n%B", "--stdin"];
        if !walk {
            args.push("--no-walk=unsorted");
        }
        let out = self.run_env(&args, &[], Some(&ids.join("\n")))?;
        Ok(parse_step_log(&out))
    }
}
