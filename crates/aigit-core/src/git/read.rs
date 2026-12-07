//! Reading refs, commits, ancestry, history, and tree diffs.
use super::exec::{names, unreadable_name};
use super::{CommitInfo, Git, Ident, Logged, is_id, shared};
use crate::error::{Result, err};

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
        if is_id(spec) {
            self.fact(format!("commit {spec}"), ask)
        } else {
            ask()
        }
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
        let tree = if is_id(commit) {
            self.fact(format!("tree {commit}"), ask)?
        } else {
            ask()?
        };
        Ok(tree.unwrap_or_default())
    }

    pub fn commit_info(&self, sha: &str) -> Result<CommitInfo> {
        let known = if shared(sha) {
            self.inside(|lib| lib.commit_text(sha))
        } else {
            None
        };
        let text = match known {
            Some(text) => text,
            None => {
                let out = self.exec(&["cat-file", "commit", sha], &[], None)?;
                if out.code != 0 {
                    return err("not_found", format!("找不到提交 {sha}"));
                }
                out.stdout
            }
        };
        let (head, message) = text.split_once("\n\n").unwrap_or((text.as_str(), ""));
        let mut info = CommitInfo {
            sha: sha.to_string(),
            tree: String::new(),
            parents: vec![],
            author: Ident {
                name: String::new(),
                email: String::new(),
            },
            time: 0,
            message: message.to_string(),
        };
        for line in head.lines() {
            if let Some(v) = line.strip_prefix("tree ") {
                info.tree = v.to_string();
            } else if let Some(v) = line.strip_prefix("parent ") {
                info.parents.push(v.to_string());
            } else if let Some(v) = line.strip_prefix("author ")
                && let (Some(lt), Some(gt)) = (v.find(" <"), v.rfind('>'))
            {
                info.author.name = v[..lt].to_string();
                info.author.email = v[lt + 2..gt].to_string();
                info.time = v[gt + 1..]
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
        let answer = if is_id(ancestor) && is_id(of) {
            self.fact(format!("ancestor {ancestor} {of}"), ask)?
        } else {
            ask()?
        };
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
        if !(is_id(a) && is_id(b)) {
            return ask();
        }
        let base = self.fact(format!("fork {a} {b}"), ask)?;
        if let Some(base) = &base {
            // It says this much as well, and both are asked right after.
            for of in [a, b] {
                self.learn(format!("ancestor {base} {of}"), "yes".to_string());
            }
        }
        Ok(base)
    }

    /// What differs between two trees: each path, and whether it is a
    /// submodule pointer on either side.
    pub fn changed(&self, a: &str, b: &str) -> Result<Vec<(String, bool)>> {
        let files = self.differing(a, b)?;
        Ok(files.into_iter().map(|file| (file.0, file.1)).collect())
    }

    /// The files that tree `b` has where tree `a` has none.
    pub fn added(&self, a: &str, b: &str) -> Result<Vec<String>> {
        let files = self.differing(a, b)?.into_iter();
        Ok(files.filter(|file| file.2).map(|file| file.0).collect())
    }

    /// Per file that differs: the path, whether it is a submodule pointer on
    /// either side, and whether `a` has no file there.
    fn differing(&self, a: &str, b: &str) -> Result<Vec<(String, bool, bool)>> {
        if a == b {
            return Ok(vec![]);
        }
        let ask = || {
            let files = match self.inside(|lib| lib.changed(a, b)) {
                Some(files) => {
                    let text =
                        |(path, link, came)| String::from_utf8(path).map(|path| (path, link, came));
                    let files: std::result::Result<Vec<_>, _> =
                        files.into_iter().map(text).collect();
                    files.or_else(|_| unreadable_name())?
                }
                None => self.changed_says_git(a, b)?,
            };
            // Remembered as one text: per file two marks, the path, and a NUL.
            let mark = |(path, link, came): &(String, bool, bool)| {
                let (link, came) = (if *link { 'L' } else { '-' }, if *came { '+' } else { '-' });
                format!("{link}{came}{path}\0")
            };
            Ok(Some(files.iter().map(mark).collect::<String>()))
        };
        let text = if is_id(a) && is_id(b) {
            self.fact(format!("diff {a} {b}"), ask)?
        } else {
            ask()?
        }
        .unwrap_or_default();
        Ok(text
            .split_terminator('\0')
            .map(|file| {
                let marks = file.as_bytes();
                (file[2..].to_string(), marks[0] == b'L', marks[1] == b'+')
            })
            .collect())
    }

    fn changed_says_git(&self, a: &str, b: &str) -> Result<Vec<(String, bool, bool)>> {
        let args = ["diff-tree", "-r", "--raw", "-z", "--no-renames", a, b];
        let out = self.exec(&args, &[], None)?;
        if out.code != 0 {
            return err("git", format!("git diff-tree 失败：{}", out.stderr.trim()));
        }
        names(&out)?;
        // ":<mode> <mode> <id> <id> <status>", then the path, each ended by a NUL.
        let mut parts = out.stdout.split('\0');
        let mut files = vec![];
        while let (Some(meta), Some(path)) = (parts.next(), parts.next()) {
            let link = meta
                .split(' ')
                .take(2)
                .any(|mode| mode.trim_start_matches(':') == "160000");
            files.push((path.to_string(), link, meta.ends_with(" A")));
        }
        Ok(files)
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
        // ids on the first line.
        let out = self.run(&[
            "log",
            "-z",
            "--first-parent",
            "--reverse",
            "--format=%H %P%n%B",
            &range,
        ])?;
        let mut commits = vec![];
        for rec in out.split('\0') {
            let rec = rec.trim_start_matches(['\n', '\r']);
            let (ids, message) = rec.split_once('\n').unwrap_or((rec, ""));
            let mut ids = ids.split(' ');
            let Some(id) = ids.next().filter(|id| !id.is_empty()) else {
                continue;
            };
            commits.push(Logged {
                id: id.to_string(),
                parent: ids.next().filter(|p| !p.is_empty()).map(str::to_string),
                message: message.to_string(),
            });
        }
        Ok(commits)
    }
}
