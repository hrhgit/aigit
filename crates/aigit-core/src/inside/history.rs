//! In-process reachable trunk history traversal and object completeness checks
//! (`gix`) without spawning `git log` or `git rev-list`.
use super::Inside;
use crate::git::Ident;
use crate::git::history::{StepBatch, StepCommit, build_step_batches, topo_sort_batch};
use gix::bstr::ByteSlice;
use gix::objs::Kind;
use gix::prelude::Find;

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
