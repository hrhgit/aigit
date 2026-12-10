//! In-process reachable trunk history traversal (`gix`) for step-batch
//! reconciliation and rollback scanning without spawning `git log`.
use super::Inside;
use crate::git::Ident;
use crate::git::history::{StepBatch, StepCommit, topo_sort_batch};
use gix::bstr::ByteSlice;
use gix::objs::Kind;
use gix::prelude::{Find, FindExt};
use std::collections::HashSet;

impl Inside {
    /// Read one commit object with all parent SHAs, author, and raw message.
    /// Returns `None` on non-commit, NUL byte in message, or `encoding` header
    /// so the caller falls back to `git` for exact parity.
    fn read_step_commit(&self, id: gix::ObjectId, buf: &mut Vec<u8>) -> Option<StepCommit> {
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

    /// Highest common commit on the first-parent chains of `a` and `b`, or
    /// `Some(None)` if their first-parent chains are disjoint. Runs in
    /// O(max(dist(a, lca), dist(b, lca))) via lockstep two-pointer walk.
    pub(crate) fn first_parent_lca(&self, a: &str, b: &str) -> Option<Option<String>> {
        let oa = self.commit(a)?;
        let ob = self.commit(b)?;
        if oa == ob {
            return Some(Some(oa.to_string()));
        }
        let mut seen_a = HashSet::from([oa]);
        let mut seen_b = HashSet::from([ob]);
        let mut cur_a = Some(oa);
        let mut cur_b = Some(ob);
        let mut buf = Vec::new();
        while cur_a.is_some() || cur_b.is_some() {
            if let Some(id) = cur_a {
                let iter = self.repo.objects.find_commit_iter(&id, &mut buf).ok()?;
                match iter.parent_ids().next() {
                    Some(p) => {
                        if seen_b.contains(&p) {
                            return Some(Some(p.to_string()));
                        }
                        seen_a.insert(p);
                        cur_a = Some(p);
                    }
                    None => cur_a = None,
                }
            }
            if let Some(id) = cur_b {
                let iter = self.repo.objects.find_commit_iter(&id, &mut buf).ok()?;
                match iter.parent_ids().next() {
                    Some(p) => {
                        if seen_a.contains(&p) {
                            return Some(Some(p.to_string()));
                        }
                        seen_b.insert(p);
                        cur_b = Some(p);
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

    /// First-parent steps from `stop` (exclusive, must lie on `to`'s first-parent
    /// chain when `Some`) up to `to` (inclusive), oldest first. Each step carries
    /// all commits newly brought in (`prev..tip` across all parents).
    pub(crate) fn step_batches(&self, stop: Option<&str>, to: &str) -> Option<Vec<StepBatch>> {
        let stop_oid = match stop {
            Some(s) => Some(self.commit(s)?),
            None => None,
        };
        let mut at = self.commit(to)?;
        let mut fp_commits = Vec::new();
        let mut buf = Vec::new();
        while Some(at) != stop_oid {
            let c = self.read_step_commit(at, &mut buf)?;
            let next = match c.parents.first() {
                Some(p) => Some(gix::ObjectId::from_hex(p.as_bytes()).ok()?),
                None => None,
            };
            fp_commits.push(c);
            match next {
                Some(p) => at = p,
                None => break,
            }
        }
        if stop_oid.is_some() && Some(at) != stop_oid {
            return None;
        }
        fp_commits.reverse();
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
        Some(batches)
    }
}
