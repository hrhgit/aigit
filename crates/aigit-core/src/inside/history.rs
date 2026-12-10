//! In-process reachable trunk history traversal and object completeness checks
//! (`gix`) without spawning `git log` or `git rev-list`.
use super::Inside;
use crate::git::Ident;
use crate::git::history::{StepBatch, StepCommit, build_step_batches, topo_sort_batch};
use gix::bstr::ByteSlice;
use gix::objs::Kind;
use gix::prelude::{Find, FindExt};
use std::collections::{HashMap, HashSet};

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
        let text = obj.data.as_bstr();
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

    /// Read one commit as `StepCommit` by commit SHA.
    pub(crate) fn step_commit(&self, sha: &str) -> Option<StepCommit> {
        let id = self.commit(sha)?;
        let mut buf = Vec::new();
        self.read_step_commit(id, &mut buf)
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
    /// in `from..to` exists locally. Returns `Some(true)` only when every object
    /// is verified present; returns `None` on any missing/corrupt object so the
    /// caller falls back to `git rev-list --objects --missing=error`.
    pub(crate) fn verify_range_complete(&self, from: &str, to: &str) -> Option<bool> {
        let from_oid = self.commit(from)?;
        let to_oid = self.commit(to)?;
        if from_oid == to_oid {
            return Some(true);
        }
        let mut verified = HashSet::new();
        let mut tree_of_commit: HashMap<gix::ObjectId, gix::ObjectId> = HashMap::new();
        let mut buf = Vec::new();

        // Fast path: single non-merge commit directly on `from`.
        if let Some((tree_oid, parents)) = self.commit_tree_and_parents(to_oid, &mut buf)
            && parents.len() == 1
            && parents[0] == from_oid
        {
            let p_tree = self.commit_tree_oid(from_oid, &mut tree_of_commit, &mut buf)?;
            self.verify_tree_diff(tree_oid, Some(p_tree), &mut verified)?;
            return Some(true);
        }

        let iter = self
            .repo
            .rev_walk([to_oid])
            .with_hidden([from_oid])
            .all()
            .ok()?;
        let mut new_commits = Vec::new();
        for item in iter {
            new_commits.push(item.ok()?.id);
        }
        for cid in new_commits {
            let (tree_oid, parents) = self.commit_tree_and_parents(cid, &mut buf)?;
            tree_of_commit.insert(cid, tree_oid);
            for &pid in &parents {
                let hdr = self.repo.try_find_header(pid).ok()??;
                if hdr.kind() != Kind::Commit {
                    return None;
                }
            }
            let p1_tree = match parents.first().copied() {
                Some(p1) => Some(self.commit_tree_oid(p1, &mut tree_of_commit, &mut buf)?),
                None => None,
            };
            self.verify_tree_diff(tree_oid, p1_tree, &mut verified)?;
        }
        Some(true)
    }

    fn commit_tree_and_parents(
        &self,
        id: gix::ObjectId,
        buf: &mut Vec<u8>,
    ) -> Option<(gix::ObjectId, Vec<gix::ObjectId>)> {
        let iter = self.repo.objects.find_commit_iter(&id, buf).ok()?;
        let mut tree = None;
        let mut parents = Vec::new();
        for tok in iter {
            match tok.ok()? {
                gix::objs::commit::ref_iter::Token::Tree { id } => tree = Some(id),
                gix::objs::commit::ref_iter::Token::Parent { id } => parents.push(id),
                _ => break,
            }
        }
        Some((tree?, parents))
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
        let (t, _) = self.commit_tree_and_parents(id, buf)?;
        cache.insert(id, t);
        Some(t)
    }

    fn verify_tree_diff(
        &self,
        tree_oid: gix::ObjectId,
        base_tree: Option<gix::ObjectId>,
        verified: &mut HashSet<gix::ObjectId>,
    ) -> Option<()> {
        if Some(tree_oid) == base_tree || !verified.insert(tree_oid) {
            return Some(());
        }
        let mut buf = Vec::new();
        let obj = self.repo.objects.try_find(&tree_oid, &mut buf).ok()??;
        if obj.kind != Kind::Tree {
            return None;
        }
        let hash_kind = self.repo.object_hash();
        let tree_ref = gix::objs::TreeRefIter::from_bytes(obj.data, hash_kind);
        let mut base_buf = Vec::new();
        let base_entries: HashMap<Vec<u8>, (gix::objs::tree::EntryMode, gix::ObjectId)> =
            match base_tree {
                Some(b_oid) => {
                    let b_obj = self.repo.objects.try_find(&b_oid, &mut base_buf).ok()??;
                    if b_obj.kind != Kind::Tree {
                        return None;
                    }
                    let mut map = HashMap::new();
                    for e in gix::objs::TreeRefIter::from_bytes(b_obj.data, hash_kind) {
                        let e = e.ok()?;
                        map.insert(e.filename.to_vec(), (e.mode, e.oid.to_owned()));
                    }
                    map
                }
                None => HashMap::new(),
            };
        for entry in tree_ref {
            let entry = entry.ok()?;
            let oid = entry.oid.to_owned();
            if base_entries
                .get(entry.filename.as_bytes())
                .is_some_and(|&(bm, boid)| bm == entry.mode && boid == oid)
            {
                continue;
            }
            if entry.mode.is_tree() {
                let b_sub = base_entries
                    .get(entry.filename.as_bytes())
                    .filter(|(bm, _)| bm.is_tree())
                    .map(|&(_, boid)| boid);
                self.verify_tree_diff(oid, b_sub, verified)?;
            } else if entry.mode.is_commit() {
                // Submodule gitlink: not stored in this repo's ODB.
            } else if verified.insert(oid) {
                let hdr = self.repo.try_find_header(oid).ok()??;
                if hdr.kind() != Kind::Blob {
                    return None;
                }
            }
        }
        Some(())
    }
}
