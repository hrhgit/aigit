//! In-process reachable trunk history traversal and object completeness checks
//! (`gix`) without spawning `git log` or `git rev-list`.
use super::Inside;
use crate::git::Ident;
use crate::git::history::{StepBatch, StepCommit, build_step_batches, topo_sort_batch};
use gix::bstr::ByteSlice;
use gix::objs::Kind;
use gix::prelude::{Find, FindExt};
use std::cmp::Ordering;
use std::collections::{HashMap, HashSet, VecDeque};

/// Result of in-process object completeness verification over `from..to`.
pub(crate) struct VerifiedRange {
    pub commit_ids: Vec<String>,
    pub step_batches: Option<Vec<StepBatch>>,
}

impl Inside {
    /// Read one commit object with all parent SHAs, author, and raw message.
    /// Returns `None` on non-commit, NUL byte in message, or `encoding` header
    /// so the caller falls back to `git` for exact parity.
    pub(super) fn read_step_commit(
        &self,
        id: gix::ObjectId,
        buf: &mut Vec<u8>,
    ) -> Option<StepCommit> {
        let obj = self.repo.objects.try_find(&id, buf).ok()??;
        if obj.kind != Kind::Commit {
            return None;
        }
        parse_step_commit_bytes(id, obj.data)
    }

    /// Read one commit as `StepCommit` by commit SHA.
    pub(crate) fn step_commit(&self, sha: &str) -> Option<StepCommit> {
        let id = self.commit(sha)?;
        let mut buf = Vec::new();
        self.read_step_commit(id, &mut buf)
    }

    /// Map up to `max_steps` first-parent ancestors starting at `tip` (distance 0)
    /// to their step distance from `tip` (R-28).
    pub(crate) fn first_parent_window(
        &self,
        tip: &str,
        max_steps: usize,
    ) -> Option<HashMap<String, usize>> {
        let mut cur = self.commit(tip)?;
        let mut out = HashMap::with_capacity(max_steps.min(512) + 1);
        let mut buf = Vec::new();
        for dist in 0..=max_steps {
            out.insert(cur.to_string(), dist);
            if dist == max_steps {
                break;
            }
            let iter = self.repo.objects.find_commit_iter(&cur, &mut buf).ok()?;
            match iter.parent_ids().next() {
                Some(p) => cur = p,
                None => break,
            }
        }
        Some(out)
    }

    /// Highest common commit on the first-parent chains of `a` and `b`, together
    /// with `(dist_from_a, dist_from_b)` in first-parent steps, or `Some(None)`
    /// if their first-parent chains are disjoint. Runs in O(max(da, db)).
    pub(crate) fn first_parent_lca_with_dist(
        &self,
        a: &str,
        b: &str,
    ) -> Option<Option<(String, u64, u64)>> {
        let oa = self.commit(a)?;
        let ob = self.commit(b)?;
        if oa == ob {
            return Some(Some((oa.to_string(), 0, 0)));
        }
        let mut dist_a: HashMap<gix::ObjectId, u64> = HashMap::from([(oa, 0)]);
        let mut dist_b: HashMap<gix::ObjectId, u64> = HashMap::from([(ob, 0)]);
        let mut cur_a = Some((oa, 0u64));
        let mut cur_b = Some((ob, 0u64));
        let mut buf = Vec::new();
        while cur_a.is_some() || cur_b.is_some() {
            if let Some((id, da)) = cur_a {
                let iter = self.repo.objects.find_commit_iter(&id, &mut buf).ok()?;
                match iter.parent_ids().next() {
                    Some(p) => {
                        let nda = da + 1;
                        if let Some(&db) = dist_b.get(&p) {
                            return Some(Some((p.to_string(), nda, db)));
                        }
                        dist_a.insert(p, nda);
                        cur_a = Some((p, nda));
                    }
                    None => cur_a = None,
                }
            }
            if let Some((id, db)) = cur_b {
                let iter = self.repo.objects.find_commit_iter(&id, &mut buf).ok()?;
                match iter.parent_ids().next() {
                    Some(p) => {
                        let ndb = db + 1;
                        if let Some(&da) = dist_a.get(&p) {
                            return Some(Some((p.to_string(), da, ndb)));
                        }
                        dist_b.insert(p, ndb);
                        cur_b = Some((p, ndb));
                    }
                    None => cur_b = None,
                }
            }
        }
        Some(None)
    }

    /// All commits reachable from `tip` and not reachable from `hidden` (if any),
    /// sorted in deterministic topological order with `tip` last.
    pub(crate) fn range_commits(&self, hidden: Option<&str>, tip: &str) -> Option<Vec<StepCommit>> {
        let tip_oid = self.commit(tip)?;
        let hidden_oid = match hidden {
            Some(h) => Some(self.commit(h)?),
            None => None,
        };
        if hidden_oid == Some(tip_oid) {
            return Some(Vec::new());
        }
        let mut walk = self.repo.rev_walk([tip_oid]);
        if let Some(h) = hidden_oid {
            walk = walk.with_hidden([h]);
        }
        let iter = walk.all().ok()?;
        let mut buf = Vec::new();
        let mut commits = Vec::new();
        for item in iter {
            let info = item.ok()?;
            commits.push(self.read_step_commit(info.id, &mut buf)?);
        }
        Some(topo_sort_batch(commits, &tip_oid.to_string()))
    }

    /// Commit SHAs reachable from `tip` and not reachable from `hidden` (no body parse).
    pub(crate) fn range_commit_ids(&self, hidden: &str, tip: &str) -> Option<Vec<String>> {
        let tip_oid = self.commit(tip)?;
        let hidden_oid = self.commit(hidden)?;
        if tip_oid == hidden_oid {
            return Some(Vec::new());
        }
        let iter = self
            .repo
            .rev_walk([tip_oid])
            .with_hidden([hidden_oid])
            .all()
            .ok()?;
        let mut ids = Vec::new();
        for item in iter {
            ids.push(item.ok()?.id.to_string());
        }
        Some(ids)
    }

    /// First-parent steps from `stop` (exclusive) up to `to` (inclusive), oldest
    /// first, in one linear-time pass using `build_step_batches`.
    pub(crate) fn step_batches(&self, stop: Option<&str>, to: &str) -> Option<Vec<StepBatch>> {
        let tip_oid = self.commit(to)?;
        let stop_oid = match stop {
            Some(s) => Some(self.commit(s)?),
            None => None,
        };
        if stop_oid == Some(tip_oid) {
            return Some(Vec::new());
        }
        let mut walk = self.repo.rev_walk([tip_oid]);
        if let Some(s) = stop_oid {
            walk = walk.with_hidden([s]);
        }
        let iter = walk.all().ok()?;
        let mut buf = Vec::new();
        let mut commits = Vec::new();
        for item in iter {
            let info = item.ok()?;
            commits.push(self.read_step_commit(info.id, &mut buf)?);
        }
        let stop_str = stop_oid.map(|o| o.to_string());
        Some(build_step_batches(
            commits,
            stop_str.as_deref(),
            &tip_oid.to_string(),
        ))
    }

    /// Verify that every commit, parent commit, tree, and blob newly introduced
    /// in `from..to` exists locally, walking commits in topological (parent
    /// before child) order (R-01) with zero-allocation sorted tree diffs (R-31).
    /// Also collects commit IDs and (when `collect_batches` is true) `StepBatch`
    /// data in the same pass to eliminate redundant rev-walks (R-38).
    pub(crate) fn verify_range_complete(
        &self,
        from: &str,
        to: &str,
        collect_batches: bool,
    ) -> Option<VerifiedRange> {
        let from_oid = self.commit(from)?;
        let to_oid = self.commit(to)?;
        if from_oid == to_oid {
            return Some(VerifiedRange {
                commit_ids: Vec::new(),
                step_batches: collect_batches.then(Vec::new),
            });
        }
        let mut verified = HashSet::new();
        let mut tree_of_commit: HashMap<gix::ObjectId, gix::ObjectId> = HashMap::new();
        let mut buf = Vec::new();

        // Fast path: single non-merge commit directly on `from`.
        if let Some((tree_oid, parents, parsed_opt)) =
            self.read_commit_meta(to_oid, collect_batches, &mut buf)
            && parents.len() == 1
            && parents[0] == from_oid
        {
            let p_tree = self.commit_tree_oid(from_oid, &mut tree_of_commit, &mut buf)?;
            self.verify_tree_diff(tree_oid, Some(p_tree), &mut verified)?;
            let id_str = to_oid.to_string();
            let step_batches = parsed_opt.map(|sc| {
                vec![StepBatch {
                    tip_id: id_str.clone(),
                    first_parent: Some(from_oid.to_string()),
                    commits: vec![sc],
                }]
            });
            return Some(VerifiedRange {
                commit_ids: vec![id_str],
                step_batches,
            });
        }

        let iter = self
            .repo
            .rev_walk([to_oid])
            .with_hidden([from_oid])
            .all()
            .ok()?;
        let mut raw_commits = Vec::new();
        for item in iter {
            let cid = item.ok()?.id;
            let (tree_oid, parents, sc_opt) =
                self.read_commit_meta(cid, collect_batches, &mut buf)?;
            tree_of_commit.insert(cid, tree_oid);
            raw_commits.push((cid, tree_oid, parents, sc_opt));
        }

        // Process commits in strict parent-before-child topological order so
        // `verified` inductively covers every object introduced since `from` (R-01).
        let order = topo_order_oids(&raw_commits);
        let mut commit_ids = Vec::with_capacity(raw_commits.len());
        let mut step_commits = collect_batches.then(|| Vec::with_capacity(raw_commits.len()));
        let mut all_parsed = collect_batches;

        for idx in order {
            let (cid, tree_oid, parents, sc_opt) = &raw_commits[idx];
            for &pid in parents {
                let hdr = self.repo.try_find_header(pid).ok()??;
                if hdr.kind() != Kind::Commit {
                    return None;
                }
            }
            let p1_tree = match parents.first().copied() {
                Some(p1) => Some(self.commit_tree_oid(p1, &mut tree_of_commit, &mut buf)?),
                None => None,
            };
            self.verify_tree_diff(*tree_oid, p1_tree, &mut verified)?;
            commit_ids.push(cid.to_string());
            if let Some(list) = step_commits.as_mut() {
                if let Some(sc) = sc_opt {
                    list.push(sc.clone());
                } else {
                    all_parsed = false;
                }
            }
        }
        let step_batches = if all_parsed {
            step_commits
                .map(|cs| build_step_batches(cs, Some(&from_oid.to_string()), &to_oid.to_string()))
        } else {
            None
        };
        Some(VerifiedRange {
            commit_ids,
            step_batches,
        })
    }

    fn read_commit_meta(
        &self,
        id: gix::ObjectId,
        parse_step: bool,
        buf: &mut Vec<u8>,
    ) -> Option<(gix::ObjectId, Vec<gix::ObjectId>, Option<StepCommit>)> {
        let obj = self.repo.objects.try_find(&id, buf).ok()??;
        if obj.kind != Kind::Commit {
            return None;
        }
        let mut tree = None;
        let mut parents = Vec::new();
        for tok in gix::objs::CommitRefIter::from_bytes(obj.data, self.repo.object_hash()) {
            match tok.ok()? {
                gix::objs::commit::ref_iter::Token::Tree { id } => tree = Some(id),
                gix::objs::commit::ref_iter::Token::Parent { id } => parents.push(id),
                _ => break,
            }
        }
        let parsed = if parse_step {
            parse_step_commit_bytes(id, obj.data)
        } else {
            None
        };
        Some((tree?, parents, parsed))
    }

    fn commit_tree_oid(
        &self,
        id: gix::ObjectId,
        cache: &mut HashMap<gix::ObjectId, gix::ObjectId>,
        buf: &mut Vec<u8>,
    ) -> Option<gix::ObjectId> {
        if let Some(&t) = cache.get(&id) {
            return Some(t);
        }
        let (t, _, _) = self.read_commit_meta(id, false, buf)?;
        cache.insert(id, t);
        Some(t)
    }

    fn verify_tree_diff(
        &self,
        tree_oid: gix::ObjectId,
        base_tree: Option<gix::ObjectId>,
        verified: &mut HashSet<gix::ObjectId>,
    ) -> Option<()> {
        if Some(tree_oid) == base_tree || verified.contains(&tree_oid) {
            return Some(());
        }
        let mut buf = Vec::new();
        let obj = self.repo.objects.try_find(&tree_oid, &mut buf).ok()??;
        if obj.kind != Kind::Tree {
            return None;
        }
        let hash_kind = self.repo.object_hash();
        let mut new_iter = gix::objs::TreeRefIter::from_bytes(obj.data, hash_kind);

        let mut base_buf = Vec::new();
        let mut base_iter = match base_tree {
            Some(b_oid) => {
                let b_obj = self.repo.objects.try_find(&b_oid, &mut base_buf).ok()??;
                if b_obj.kind != Kind::Tree {
                    return None;
                }
                Some(gix::objs::TreeRefIter::from_bytes(b_obj.data, hash_kind))
            }
            None => None,
        };

        // Zero-allocation two-pointer scan over git's canonical sorted tree entries (R-31).
        let mut cur_base = match base_iter.as_mut() {
            Some(it) => match it.next() {
                Some(res) => Some(res.ok()?),
                None => None,
            },
            None => None,
        };

        for entry_res in &mut new_iter {
            let entry = entry_res.ok()?;
            let e_is_tree = entry.mode.is_tree();
            let mut matched_base = None;

            while let Some(be) = cur_base {
                match cmp_tree_entry(
                    be.filename.as_bytes(),
                    be.mode.is_tree(),
                    entry.filename.as_bytes(),
                    e_is_tree,
                ) {
                    Ordering::Less => {
                        cur_base = match base_iter.as_mut().and_then(Iterator::next) {
                            Some(res) => Some(res.ok()?),
                            None => None,
                        };
                    }
                    Ordering::Equal => {
                        matched_base = Some((be.mode, be.oid.to_owned()));
                        cur_base = match base_iter.as_mut().and_then(Iterator::next) {
                            Some(res) => Some(res.ok()?),
                            None => None,
                        };
                        break;
                    }
                    Ordering::Greater => break,
                }
            }

            let oid = entry.oid.to_owned();
            if matched_base.is_some_and(|(bm, boid)| bm == entry.mode && boid == oid) {
                continue;
            }
            if e_is_tree {
                let b_sub = matched_base
                    .filter(|(bm, _)| bm.is_tree())
                    .map(|(_, boid)| boid);
                self.verify_tree_diff(oid, b_sub, verified)?;
            } else if entry.mode.is_commit() {
                // Submodule gitlink: not stored in this repo's ODB.
            } else if !verified.contains(&oid) {
                let hdr = self.repo.try_find_header(oid).ok()??;
                if hdr.kind() != Kind::Blob {
                    return None;
                }
                verified.insert(oid);
            }
        }
        verified.insert(tree_oid);
        Some(())
    }
}

fn parse_step_commit_bytes(id: gix::ObjectId, data: &[u8]) -> Option<StepCommit> {
    let text = data.as_bstr();
    let (head, message) = match text.find("\n\n") {
        Some(end) => (&text[..end], &text[end + 2..]),
        None => (text, &text[text.len()..]),
    };
    if message.contains(&0) {
        return None; // git cuts the message at NUL
    }
    let mut parents = Vec::new();
    let mut author = Ident::default();
    for line in head.lines() {
        if line.starts_with(b"encoding ") {
            return None; // git re-encodes commit messages
        }
        if let Some(pid) = line.strip_prefix(b"parent ") {
            let oid = gix::ObjectId::from_hex(pid).ok()?;
            parents.push(oid.to_string());
        } else if let Some(v) = line.strip_prefix(b"author ") {
            let v = String::from_utf8_lossy(v);
            if let Some((name, email, _)) = crate::git::parse_actor(&v) {
                author.name = name.to_string();
                author.email = email.to_string();
            }
        }
    }
    Some(StepCommit {
        id: id.to_string(),
        parents,
        author,
        message: String::from_utf8_lossy(message).into_owned(),
    })
}

/// Canonical git tree entry order (`base_name_compare` in git's `tree.c`):
/// directory entries sort as if followed by `'/'`.
fn cmp_tree_entry(a: &[u8], a_tree: bool, b: &[u8], b_tree: bool) -> Ordering {
    let n = a.len().min(b.len());
    match a[..n].cmp(&b[..n]) {
        Ordering::Equal => {
            let ca = a.get(n).copied().or_else(|| a_tree.then_some(b'/'));
            let cb = b.get(n).copied().or_else(|| b_tree.then_some(b'/'));
            ca.cmp(&cb)
        }
        ord => ord,
    }
}

/// Topological order (parents before children) over `raw_commits`.
fn topo_order_oids(
    raw_commits: &[(
        gix::ObjectId,
        gix::ObjectId,
        Vec<gix::ObjectId>,
        Option<StepCommit>,
    )],
) -> Vec<usize> {
    let n = raw_commits.len();
    let by_oid: HashMap<gix::ObjectId, usize> = raw_commits
        .iter()
        .enumerate()
        .map(|(i, (cid, ..))| (*cid, i))
        .collect();
    let mut in_deg = vec![0usize; n];
    let mut children: Vec<Vec<usize>> = vec![Vec::new(); n];
    for (i, (_, _, parents, _)) in raw_commits.iter().enumerate() {
        for p in parents {
            if let Some(&pi) = by_oid.get(p) {
                children[pi].push(i);
                in_deg[i] += 1;
            }
        }
    }
    let mut ready = VecDeque::new();
    for (i, &deg) in in_deg.iter().enumerate() {
        if deg == 0 {
            ready.push_back(i);
        }
    }
    let mut order = Vec::with_capacity(n);
    while let Some(u) = ready.pop_front() {
        order.push(u);
        for &v in &children[u] {
            in_deg[v] -= 1;
            if in_deg[v] == 0 {
                ready.push_back(v);
            }
        }
    }
    if order.len() < n {
        for (i, &deg) in in_deg.iter().enumerate() {
            if deg > 0 {
                order.push(i);
            }
        }
    }
    order
}
