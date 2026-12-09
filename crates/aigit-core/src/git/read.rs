//! Reading refs, commits, ancestry, history, and tree diffs.
use super::exec::{names, unreadable_name};
use super::{CommitInfo, DiffEntry, DiffKind, Git, Logged, is_id, shared};
use crate::error::{Result, err};
use std::collections::{BTreeSet, HashSet};
use std::sync::Arc;

impl Git {
    /// Resolve a name to a commit id, or `None` if it does not exist.
    pub fn rev(&self, spec: &str) -> Result<Option<String>> {
        let ask = || {
            if shared(spec)
                && let Some(id) = self.inside(|lib| lib.commit_id(spec))
            {
                return Ok(Some(id));
            }
            // Also when the library says there is no such thing: that
            // answer is rare, and git confirms it.
            let name = format!("{spec}^{{commit}}");
            let out = self.exec(&["rev-parse", "--verify", "--quiet", &name], &[], None)?;
            Ok((out.code == 0).then(|| out.stdout.trim().to_string()))
        };
        self.fact(is_id(spec), || format!("commit {spec}"), ask)
    }

    /// The commit that the ref of exactly this name points at; `None` if
    /// there is no such ref. (`rev` goes on to guess the way git does: with
    /// the ref missing, it finds a tag called `refs/aigit/main` under that
    /// name.) A symbolic ref is refused: moving it moves what it points at.
    pub fn ref_commit(&self, name: &str) -> Result<Option<String>> {
        if shared(name)
            && let Some(id) = self.inside(|lib| lib.ref_commit(name))
        {
            return Ok(Some(id));
        }
        let format = "--format=%(refname) %(objectname) %(objecttype) %(symref)";
        let listed = self.run(&["for-each-ref", format, name])?;
        for line in listed.lines() {
            let mut said = line.split(' ');
            if said.next() != Some(name) {
                continue; // a ref further down, in a directory of that name
            }
            let (id, kind) = (said.next().unwrap_or(""), said.next().unwrap_or(""));
            let points_at = said.next().unwrap_or("");
            if !points_at.is_empty() {
                let text = format!(
                    "引用 {name} 是指向 {points_at} 的符号引用，aigit 只认直接指向提交的引用"
                );
                return err("bad_ref", text);
            }
            if kind != "commit" {
                return err("bad_ref", format!("引用 {name} 指向的不是提交"));
            }
            return Ok(Some(id.to_string()));
        }
        Ok(None)
    }

    /// Whether a ref of exactly this name exists. With the library this
    /// starts no git, also when there is none.
    pub fn has_ref(&self, name: &str) -> Result<bool> {
        if shared(name)
            && let Some(known) = self.inside(|lib| lib.has_ref(name))
        {
            return Ok(known);
        }
        let listed = self.run(&["for-each-ref", "--format=%(refname)", name])?;
        Ok(listed.lines().any(|line| line == name))
    }

    pub fn tree_of(&self, commit: &str) -> Result<String> {
        let ask = || {
            if shared(commit)
                && let Some(id) = self.inside(|lib| lib.tree_id(commit))
            {
                return Ok(Some(id));
            }
            let name = format!("{commit}^{{tree}}");
            self.run(&["rev-parse", "--verify", "--quiet", &name])
                .map(Some)
        };
        let tree = self.fact(is_id(commit), || format!("tree {commit}"), ask)?;
        Ok(tree.unwrap_or_default())
    }

    /// Which of `paths` exist as non-tree entries in the tree of `rev`.
    /// Checks only the asked paths rather than walking the whole tree.
    pub fn tree_paths_present(&self, rev: &str, paths: &[&str]) -> Result<BTreeSet<String>> {
        if paths.is_empty() {
            return Ok(BTreeSet::new());
        }
        if shared(rev)
            && let Some(found) = self.inside(|lib| lib.tree_contains(rev, paths))
        {
            return Ok(found);
        }
        let wanted: BTreeSet<&[u8]> = paths.iter().map(|p| p.as_bytes()).collect();
        let mut found = BTreeSet::new();
        let mut i = 0;
        while i < paths.len() {
            // Keep argv well under Windows' 32 KiB CreateProcess command limit.
            let mut bytes = 0usize;
            let start = i;
            while i < paths.len() && (i == start || bytes + paths[i].len() < 16_000) {
                bytes += paths[i].len() + 1;
                i += 1;
            }
            let mut args = vec![
                "--literal-pathspecs",
                "ls-tree",
                "--full-tree",
                "-z",
                rev,
                "--",
            ];
            args.extend_from_slice(&paths[start..i]);
            let out = self.exec_bytes(&args, &[], None)?;
            if out.code != 0 {
                return err("git", format!("git ls-tree 失败：{}", out.stderr.trim()));
            }
            for entry in out.stdout.split(|&b| b == 0).filter(|e| !e.is_empty()) {
                let Some(tab) = entry.iter().position(|&b| b == b'\t') else {
                    continue;
                };
                if entry[..tab].starts_with(b"040000 ") {
                    continue;
                }
                let path = &entry[tab + 1..];
                if wanted.contains(path)
                    && let Ok(text) = std::str::from_utf8(path)
                {
                    found.insert(text.to_string());
                }
            }
        }
        Ok(found)
    }

    /// Look up `(mode_bits, oid_hex)` for each path in `tree` using the in-process
    /// git library. Returns `None` if the library is unavailable or any path hits
    /// a directory or blocker, signaling the caller to fall back to `merge3`.
    pub(crate) fn tree_entries_inside(
        &self,
        tree: &str,
        paths: &[&str],
    ) -> Option<Vec<Option<(u16, String)>>> {
        if !shared(tree) {
            return None;
        }
        self.inside(|lib| lib.tree_entries(tree, paths))
    }

    /// Which of `dirs` are directories in `tree`: asked of the library, or
    /// else of one `git ls-tree`. `None`: not known (a name read with
    /// replacement characters, too many to ask at once, git failed), and the
    /// caller assumes what keeps the merge.
    pub(crate) fn dirs_present(&self, tree: &str, dirs: &[&str]) -> Option<Vec<bool>> {
        if !shared(tree) {
            return None;
        }
        if let Some(known) = self.inside(|lib| lib.dirs_present(tree, dirs)) {
            return Some(known);
        }
        if dirs.is_empty() {
            return Some(vec![]);
        }
        if dirs.len() > 1000 || dirs.iter().any(|d| d.is_empty() || d.contains('\u{fffd}')) {
            return None;
        }
        let mut args = vec![
            "--literal-pathspecs",
            "ls-tree",
            "-z",
            "--full-tree",
            tree,
            "--",
        ];
        args.extend(dirs);
        let out = self.exec(&args, &[], None).ok()?;
        if out.code != 0 || !out.text {
            return None;
        }
        // Asked for a directory and one inside it, git lists what is inside
        // instead: a directory is there when it or something under it is.
        let mut there: HashSet<&str> = HashSet::new();
        for (meta, path) in out.stdout.split('\0').filter_map(|e| e.split_once('\t')) {
            if meta.split(' ').nth(1) == Some("tree") {
                there.insert(path);
            }
            there.extend(path.match_indices('/').map(|(i, _)| &path[..i]));
        }
        Some(dirs.iter().map(|d| there.contains(d)).collect())
    }

    /// `diff`, for trees with file names that are not UTF-8: such a name is
    /// read with replacement characters. Two names can then read the same;
    /// a caller that only looks for overlaps sees more, never fewer.
    /// Not remembered.
    pub fn diff_lossy(&self, a: &str, b: &str) -> Result<Vec<DiffEntry>> {
        if let Some(files) = self.inside(|lib| lib.changed(a, b)) {
            return Ok(files
                .into_iter()
                .map(|(path, link, kind)| DiffEntry {
                    path: String::from_utf8_lossy(&path).into_owned(),
                    link,
                    kind,
                })
                .collect());
        }
        let args = ["diff-tree", "-r", "--raw", "-z", "--no-renames", a, b];
        let out = self.exec_bytes(&args, &[], None)?;
        if out.code != 0 {
            return err("git", format!("git diff-tree 失败：{}", out.stderr.trim()));
        }
        Ok(parse_raw_diff(&String::from_utf8_lossy(&out.stdout)))
    }
}

/// Parse a git `author` / `committer` header value (`Name <email> timestamp tz`)
/// into `(name, email, date_tail)`.
pub fn parse_actor(value: &str) -> Option<(&str, &str, &str)> {
    let lt = value.find(" <")?;
    let gt = value.rfind('>')?;
    if gt < lt + 2 {
        return None;
    }
    Some((&value[..lt], &value[lt + 2..gt], value[gt + 1..].trim()))
}

impl Git {
    /// Resolve `spec` to a commit and return `(full_sha, raw_commit_bytes)`.
    /// Answered in-process via `gix` when possible; falls back to `git cat-file --batch`.
    pub fn commit_raw(&self, spec: &str) -> Result<(String, Vec<u8>)> {
        if spec.is_empty() || spec.contains(['\n', '\r', '\0']) {
            return err("not_found", format!("找不到提交 {spec}"));
        }
        if shared(spec)
            && let Some(found) = self.inside(|lib| lib.commit_raw(spec))
        {
            return Ok(found);
        }
        let query = format!("{spec}^{{commit}}\n");
        let out = self.exec_bytes(&["cat-file", "--batch"], &[], Some(query.as_bytes()))?;
        if out.code != 0 {
            return err("not_found", format!("找不到提交 {spec}"));
        }
        let Some(nl) = out.stdout.iter().position(|&b| b == b'\n') else {
            return err("not_found", format!("找不到提交 {spec}"));
        };
        let header = std::str::from_utf8(&out.stdout[..nl]).unwrap_or("");
        let mut parts = header.split(' ');
        let (Some(id), Some("commit"), Some(size)) = (parts.next(), parts.next(), parts.next())
        else {
            return err("not_found", format!("找不到提交 {spec}"));
        };
        let Ok(size) = size.parse::<usize>() else {
            return err("not_found", format!("找不到提交 {spec}"));
        };
        let body = &out.stdout[nl + 1..];
        if !is_id(id) || body.len() < size {
            return err("not_found", format!("找不到提交 {spec}"));
        }
        Ok((id.to_string(), body[..size].to_vec()))
    }

    /// The id of the empty tree object in this repository (cached per `Git` handle).
    pub fn empty_tree(&self) -> Result<String> {
        let tree = self.fact(
            true,
            || "empty_tree".to_string(),
            || self.run_env(&["mktree"], &[], Some("")).map(Some),
        )?;
        Ok(tree.unwrap_or_default())
    }

    pub fn commit_info(&self, sha: &str) -> Result<CommitInfo> {
        let (resolved, bytes) = self.commit_raw(sha)?;
        let text = String::from_utf8_lossy(&bytes);
        let (head, message) = text.split_once("\n\n").unwrap_or((text.as_ref(), ""));
        let mut info = CommitInfo {
            sha: resolved,
            message: message.to_string(),
            ..CommitInfo::default()
        };
        for line in head.lines() {
            if let Some(v) = line.strip_prefix("tree ") {
                info.tree = v.to_string();
            } else if let Some(v) = line.strip_prefix("parent ") {
                info.parents.push(v.to_string());
            } else if let Some(v) = line.strip_prefix("author ")
                && let Some((name, email, date)) = parse_actor(v)
            {
                info.author.name = name.to_string();
                info.author.email = email.to_string();
                info.time = date
                    .split_whitespace()
                    .next()
                    .and_then(|t| t.parse().ok())
                    .unwrap_or(0);
            }
        }
        Ok(info)
    }

    pub fn is_ancestor(&self, ancestor: &str, of: &str) -> Result<bool> {
        if ancestor == of {
            return Ok(true);
        }
        let ask = || {
            if let Some(is) = self.inside(|lib| lib.is_ancestor(ancestor, of)) {
                return Ok(Some(if is { "yes" } else { "no" }.to_string()));
            }
            let out = self.exec(&["merge-base", "--is-ancestor", ancestor, of], &[], None)?;
            match out.code {
                0 => Ok(Some("yes".to_string())),
                1 => Ok(Some("no".to_string())),
                _ => err(
                    "git",
                    format!("无法比较 {ancestor} 和 {of}：{}", out.stderr.trim()),
                ),
            }
        };
        let key = || format!("ancestor {ancestor} {of}");
        let answer = self.fact(is_id(ancestor) && is_id(of), key, ask)?;
        Ok(answer.as_deref() == Some("yes"))
    }

    /// Whether `ancestor` lies on `of`'s first-parent chain (including `ancestor == of`).
    pub fn is_first_parent_ancestor(&self, ancestor: &str, of: &str) -> Result<bool> {
        if ancestor == of {
            return Ok(true);
        }
        let ask = || {
            if let Some(is) = self.inside(|lib| lib.is_first_parent_ancestor(ancestor, of)) {
                return Ok(Some(if is { "yes" } else { "no" }.to_string()));
            }
            if !self.is_ancestor(ancestor, of)? {
                return Ok(Some("no".to_string()));
            }
            let Some(anc_id) = self.rev(ancestor)? else {
                return Ok(Some("no".to_string()));
            };
            let Some(of_id) = self.rev(of)? else {
                return Ok(Some("no".to_string()));
            };
            if anc_id == of_id {
                return Ok(Some("yes".to_string()));
            }
            let range = format!("{anc_id}..{of_id}");
            let out = self.run(&["rev-list", "--first-parent", "--parents", &range])?;
            let first_parent = out
                .lines()
                .rev()
                .find(|l| !l.is_empty())
                .and_then(|l| l.split(' ').nth(1));
            let is = first_parent == Some(anc_id.as_str());
            Ok(Some(if is { "yes" } else { "no" }.to_string()))
        };
        let key = || format!("fp_ancestor {ancestor} {of}");
        let answer = self.fact(is_id(ancestor) && is_id(of), key, ask)?;
        Ok(answer.as_deref() == Some("yes"))
    }

    /// The best common ancestor of two commits, or `None` when their
    /// histories have nothing in common.
    pub fn merge_base(&self, a: &str, b: &str) -> Result<Option<String>> {
        if a == b {
            return Ok(Some(a.to_string()));
        }
        let ask = || {
            if let Some(base) = self.inside(|lib| lib.merge_base(a, b)) {
                return Ok(base);
            }
            let out = self.exec(&["merge-base", a, b], &[], None)?;
            let base = out.stdout.trim();
            match out.code {
                0 if !base.is_empty() => Ok(Some(base.to_string())),
                0 | 1 => Ok(None),
                _ => err("git", format!("无法比较 {a} 和 {b}：{}", out.stderr.trim())),
            }
        };
        let ids = is_id(a) && is_id(b);
        let base = self.fact(ids, || format!("fork {a} {b}"), ask)?;
        if let Some(base) = base.as_ref().filter(|_| ids) {
            // It says this much as well, and both are asked right after.
            for of in [a, b] {
                self.learn(format!("ancestor {base} {of}"), "yes".to_string());
            }
        }
        Ok(base)
    }

    /// Structured diff between two trees, cached in-process as an `Arc` slice
    /// so callers share one copy without cloning paths.
    pub fn diff(&self, a: &str, b: &str) -> Result<Arc<[DiffEntry]>> {
        if a == b {
            return Ok(Arc::from([]));
        }
        let keep = is_id(a) && is_id(b);
        if keep
            && let Some(known) = self
                .diffs
                .lock()
                .unwrap()
                .get(&(a.to_string(), b.to_string()))
        {
            return Ok(known.clone());
        }
        let files: Vec<DiffEntry> = match self.inside(|lib| lib.changed(a, b)) {
            Some(files) => {
                let text = |(path, link, kind)| {
                    String::from_utf8(path).map(|path| DiffEntry { path, link, kind })
                };
                let files: std::result::Result<Vec<_>, _> = files.into_iter().map(text).collect();
                files.or_else(|_| unreadable_name())?
            }
            None => self.changed_says_git(a, b)?,
        };
        let shared: Arc<[DiffEntry]> = Arc::from(files);
        if keep {
            self.remember_diff(a, b, shared.clone());
        }
        Ok(shared)
    }

    /// In-memory lookup of a previously computed tree diff for `(a, b)`.
    pub(crate) fn cached_diff(&self, a: &str, b: &str) -> Option<Arc<[DiffEntry]>> {
        if !(is_id(a) && is_id(b)) {
            return None;
        }
        self.diffs
            .lock()
            .unwrap()
            .get(&(a.to_string(), b.to_string()))
            .cloned()
    }

    /// Populate the shared in-memory diff cache (e.g. from SQLite `diffs`).
    pub(crate) fn remember_diff(&self, a: &str, b: &str, entries: Arc<[DiffEntry]>) {
        if !(is_id(a) && is_id(b)) {
            return;
        }
        let mut diffs = self.diffs.lock().unwrap();
        if diffs.len() >= super::FACTS_MAX {
            diffs.clear();
        }
        diffs.insert((a.to_string(), b.to_string()), entries);
    }

    /// What differs between two trees: each path, and whether it is a
    /// submodule pointer on either side.
    pub fn changed(&self, a: &str, b: &str) -> Result<Vec<(String, bool)>> {
        Ok(self
            .diff(a, b)?
            .iter()
            .map(|e| (e.path.clone(), e.link))
            .collect())
    }

    /// The files that tree `b` has where tree `a` has none.
    pub fn added(&self, a: &str, b: &str) -> Result<Vec<String>> {
        Ok(self
            .diff(a, b)?
            .iter()
            .filter(|e| e.kind == DiffKind::Added)
            .map(|e| e.path.clone())
            .collect())
    }

    fn changed_says_git(&self, a: &str, b: &str) -> Result<Vec<DiffEntry>> {
        let args = ["diff-tree", "-r", "--raw", "-z", "--no-renames", a, b];
        let out = self.exec(&args, &[], None)?;
        if out.code != 0 {
            return err("git", format!("git diff-tree 失败：{}", out.stderr.trim()));
        }
        names(&out)?;
        Ok(parse_raw_diff(&out.stdout))
    }

    /// Paths that differ between two trees.
    pub fn changed_paths(&self, a: &str, b: &str) -> Result<Vec<String>> {
        Ok(self.changed(a, b)?.into_iter().map(|(p, _)| p).collect())
    }

    /// Commits on the first-parent line after `from` (or from the very first one) up to `to`,
    /// oldest first.
    pub fn log_first_parent(&self, from: Option<&str>, to: &str) -> Result<Vec<Logged>> {
        if let Some(commits) = self.inside(|lib| lib.log_first_parent(from, to)) {
            return Ok(commits);
        }
        let range = match from {
            Some(from) => format!("{from}..{to}"),
            None => to.to_string(),
        };
        // A message may hold any character but NUL: one commit per NUL, its
        // ids, author name and author email on the first three lines.
        let out = self.run(&[
            "log",
            "-z",
            "--first-parent",
            "--reverse",
            "--format=%H %P%n%an%n%ae%n%B",
            &range,
        ])?;
        let mut commits = vec![];
        for rec in out.split('\0') {
            let rec = rec.trim_start_matches(['\n', '\r']);
            let (ids, rest) = rec.split_once('\n').unwrap_or((rec, ""));
            let mut ids = ids.split(' ');
            let Some(id) = ids.next().filter(|id| !id.is_empty()) else {
                continue;
            };
            let (name, rest) = rest.split_once('\n').unwrap_or((rest, ""));
            let (email, message) = rest.split_once('\n').unwrap_or((rest, ""));
            commits.push(Logged {
                id: id.to_string(),
                parent: ids.next().filter(|p| !p.is_empty()).map(str::to_string),
                author: super::Ident {
                    name: name.to_string(),
                    email: email.to_string(),
                },
                message: message.to_string(),
            });
        }
        Ok(commits)
    }

    /// Walk `to`'s first-parent chain once. If `from` lies on it, returns
    /// `(true, commits_after_from)`; otherwise returns `(false, all_commits_of_to)`.
    /// Both lists are oldest first.
    pub fn log_first_parent_or_all(&self, from: &str, to: &str) -> Result<(bool, Vec<Logged>)> {
        if from == to {
            return Ok((true, vec![]));
        }
        if let Some(found) = self.inside(|lib| lib.log_first_parent_or_all(from, to)) {
            return Ok(found);
        }
        if let Some(from_id) = self.rev(from)? {
            if from_id == to || (!is_id(to) && self.rev(to)?.as_deref() == Some(from_id.as_str())) {
                return Ok((true, vec![]));
            }
            let commits = self.log_first_parent(Some(&from_id), to)?;
            if commits
                .first()
                .is_some_and(|c| c.parent.as_deref() == Some(from_id.as_str()))
            {
                return Ok((true, commits));
            }
            // If `from..to` walked all the way to root, it already holds `to`'s
            // complete first-parent history and needs no second `git log`.
            if commits.first().is_some_and(|c| c.parent.is_none()) {
                return Ok((false, commits));
            }
        }
        Ok((false, self.log_first_parent(None, to)?))
    }

    /// Non-empty git notes under `notes_ref` on the first `limit` commits of
    /// `from`'s first-parent line, newest first as `(commit_sha, behind, text)`.
    /// Answered in-process via `gix` when possible; falls back to `git log`.
    pub fn first_parent_notes(
        &self,
        from: &str,
        notes_ref: &str,
        limit: usize,
    ) -> Result<Vec<(String, usize, String)>> {
        if limit == 0 {
            return Ok(vec![]);
        }
        if shared(from)
            && shared(notes_ref)
            && let Some(found) = self.inside(|lib| lib.first_parent_notes(from, notes_ref, limit))
        {
            return Ok(found);
        }
        // A note may hold any character but NUL: one commit per NUL.
        let said = self.run(&[
            "log",
            "-z",
            "--first-parent",
            &format!("--max-count={limit}"),
            &format!("--notes={notes_ref}"),
            "--format=%H%n%N",
            from,
        ])?;
        let mut out = vec![];
        for (behind, record) in said.split('\0').enumerate() {
            let Some((commit, note)) = record.trim_start().split_once('\n') else {
                continue;
            };
            if !note.trim().is_empty() {
                out.push((commit.to_string(), behind, note.trim_end().to_string()));
            }
        }
        Ok(out)
    }
}

/// `git diff-tree -r --raw -z` output: ":<mode> <mode> <id> <id> <status>",
/// then the path, each ended by a NUL.
fn parse_raw_diff(stdout: &str) -> Vec<DiffEntry> {
    let mut parts = stdout.split('\0');
    let mut files = vec![];
    while let (Some(meta), Some(path)) = (parts.next(), parts.next()) {
        let link = meta
            .split(' ')
            .take(2)
            .any(|mode| mode.trim_start_matches(':') == "160000");
        let kind = if meta.ends_with(" A") {
            DiffKind::Added
        } else if meta.ends_with(" D") {
            DiffKind::Deleted
        } else {
            DiffKind::Modified
        };
        files.push(DiffEntry {
            path: path.to_string(),
            link,
            kind,
        });
    }
    files
}
