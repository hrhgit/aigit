//! Thin wrapper around the `git` program. The small questions that only read
//! objects and refs are answered inside this process where that is possible
//! (`inside.rs`); everything else, and whatever is not answered there, is the
//! git program.
use crate::error::{Error, Result, err};
use crate::inside::{self, Inside};
use crate::platform;
use std::collections::HashMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

/// Set for every git we start, and so for whatever that git starts in turn:
/// the repository's hooks. A command of ours run from there would wait for
/// what the command outside holds while it waits for git, and neither would
/// move. It refuses instead (`main.rs`).
pub const NESTED: &str = "AIGIT_NESTED";

#[derive(Clone, Debug)]
pub struct Git {
    /// The shared git directory: objects and refs.
    pub common: PathBuf,
    /// A work tree to run in, for the commands that need one.
    pub work: Option<PathBuf>,
    /// Answers that can never change, such as the tree of a commit named by
    /// its full id. Starting git is the expensive part of most commands, so
    /// these are asked once per process.
    facts: Arc<Mutex<HashMap<String, String>>>,
    /// The git library's view of the same repository. A command asks dozens
    /// of small questions, and starting a git for each costs far more than
    /// the answers (tens of milliseconds apiece on Windows).
    lib: Arc<Mutex<Lib>>,
    /// How many gits have been started.
    started: Arc<AtomicUsize>,
}

/// What the library has open (see `inside.rs`), each opened when first asked.
#[derive(Debug, Default)]
struct Lib {
    /// Ask the git program everything. For tests that compare the two.
    off: bool,
    /// The shared git directory. `Some(None)`: the library cannot be used on it.
    shared: Option<Option<Inside>>,
    /// The git directories of work trees, for their HEAD.
    trees: HashMap<PathBuf, Option<Inside>>,
}

/// Where a repository is: the three places as git prints them.
#[derive(Clone, Debug, PartialEq)]
pub struct Located {
    /// The top of the work tree. `None` inside a git directory, and in a
    /// repository without a work tree.
    pub top: Option<String>,
    /// The git directory of this work tree.
    pub gitdir: String,
    /// The git directory that all work trees share.
    pub common: String,
}

impl Lib {
    /// Let go of what is open; the next question opens it again.
    fn close(&mut self) {
        self.shared = None;
        self.trees.clear();
    }
}

/// So many remembered answers, and they are dropped: a queue runner under
/// steady load would otherwise collect them without end.
const FACTS_MAX: usize = 50_000;

/// A full object id, as opposed to a name that may point somewhere else later.
pub fn is_id(text: &str) -> bool {
    matches!(text.len(), 40 | 64) && text.bytes().all(|b| b.is_ascii_hexdigit())
}

/// A name that means the same wherever it is asked: an id, a branch, notes,
/// or a ref of our own. `HEAD` and the like depend on the work tree and are
/// not. One plain word: with blanks in it, it is no name, and git says so.
fn shared(name: &str) -> bool {
    let plain = name.bytes().all(|b| b > b' ' && b != 0x7f);
    let refs = ["refs/heads/", "refs/aigit/", "refs/notes/"];
    plain && (is_id(name) || refs.iter().any(|r| name.starts_with(r)))
}

#[derive(Clone, Debug, PartialEq)]
pub struct Ident {
    pub name: String,
    pub email: String,
}

#[derive(Clone, Debug)]
pub struct CommitInfo {
    pub sha: String,
    pub tree: String,
    pub parents: Vec<String>,
    pub author: Ident,
    pub time: i64,
    pub message: String,
}

impl CommitInfo {
    pub fn subject(&self) -> &str {
        self.message.lines().next().unwrap_or("")
    }
    pub fn trailers(&self, key: &str) -> Vec<String> {
        trailers(&self.message, key)
    }
}

/// Values of every `Key: value` line in the last paragraph of a commit
/// message, which is where git keeps trailers. A line that only looks like
/// one further up (a quoted message, say) is text.
pub fn trailers(message: &str, key: &str) -> Vec<String> {
    let prefix = format!("{key}: ");
    let lines: Vec<&str> = message.trim_end().lines().collect();
    let start = lines
        .iter()
        .rposition(|l| l.trim().is_empty())
        .map_or(0, |blank| blank + 1);
    lines[start..]
        .iter()
        .filter_map(|l| l.strip_prefix(&prefix))
        .map(|v| v.trim().to_string())
        .collect()
}

pub struct Out {
    pub code: i32,
    pub stdout: String,
    pub stderr: String,
    /// Whether what git printed was text (UTF-8). If not, `stdout` has a
    /// replacement character wherever it was not.
    pub text: bool,
}

/// File names travel as text here. One that text cannot carry (bytes that
/// are not UTF-8) is refused rather than half understood.
fn names(out: &Out) -> Result<()> {
    if out.text {
        return Ok(());
    }
    unreadable_name()
}

fn unreadable_name<T>() -> Result<T> {
    err(
        "path",
        "aigit 现在不支持不是 UTF-8 的文件名：有这样名字的文件被改了。把它改个名字再试",
    )
}

/// One commit of a history that was read.
pub struct Logged {
    pub id: String,
    /// Its first parent; `None` for the very first commit.
    pub parent: Option<String>,
    pub message: String,
}

/// Result of a three-way merge of trees. With conflicts, `tree` holds conflict markers.
#[derive(Clone, Debug)]
pub struct Merge {
    pub tree: String,
    pub conflicts: Vec<String>,
}

impl Merge {
    pub fn clean(&self) -> bool {
        self.conflicts.is_empty()
    }
}

impl Git {
    pub fn new(common: impl Into<PathBuf>) -> Git {
        Git {
            common: common.into(),
            work: None,
            facts: Arc::default(),
            lib: Arc::default(),
            started: Arc::default(),
        }
    }

    /// How many gits this handle (and the ones made from it) has started.
    /// For tests.
    pub fn started(&self) -> usize {
        self.started.load(Ordering::SeqCst)
    }

    /// The same repository, with every question put to the git program.
    /// For tests that compare its answers with the library's.
    pub fn only_git(self) -> Git {
        *self.lib.lock().unwrap() = Lib {
            off: true,
            ..Lib::default()
        };
        self
    }

    /// Whatever repository `dir` is in, before we know where its git directory is.
    pub fn around(dir: &Path) -> Git {
        Git::new(PathBuf::new()).at(dir)
    }

    /// The same repository, with commands run inside the work tree `work`.
    pub fn at(&self, work: &Path) -> Git {
        Git {
            common: self.common.clone(),
            work: Some(work.to_path_buf()),
            facts: self.facts.clone(),
            lib: self.lib.clone(),
            started: self.started.clone(),
        }
    }

    /// Put a question to the git library inside this process. `None`: it has
    /// no answer, and the caller asks the git program.
    fn inside<T>(&self, ask: impl FnOnce(&Inside) -> Option<T>) -> Option<T> {
        if self.common.as_os_str().is_empty() {
            return None;
        }
        let mut lib = self.lib.lock().unwrap();
        if lib.off {
            return None;
        }
        let opened = lib.shared.get_or_insert_with(|| Inside::open(&self.common));
        ask(opened.as_ref()?)
    }

    /// Whether the library answers in this repository.
    pub fn has_library(&self) -> bool {
        self.inside(|_| Some(())).is_some()
    }

    /// Where the HEAD of the work tree with the git directory `gitdir` is:
    /// the commit, and the full name of the branch it is on (`None` when it
    /// is on no branch). The outer `None`: not answered here, ask git.
    pub fn head_in(&self, gitdir: &Path) -> Option<(String, Option<String>)> {
        self.tree(gitdir, Inside::head)
    }

    /// Put a question to the library about the work tree with the git
    /// directory `gitdir`.
    fn tree<T>(&self, gitdir: &Path, ask: impl FnOnce(&Inside) -> Option<T>) -> Option<T> {
        if gitdir.as_os_str().is_empty() {
            return None;
        }
        let mut lib = self.lib.lock().unwrap();
        if lib.off {
            return None;
        }
        let opened = lib
            .trees
            .entry(gitdir.to_path_buf())
            .or_insert_with(|| Inside::open(gitdir));
        ask(opened.as_ref()?)
    }

    /// Where the repository around this handle's directory is, found without
    /// starting a git. `None`: not found this way; `git rev-parse` says
    /// where it is, or that there is none.
    pub fn locate(&self) -> Option<Located> {
        if self.lib.lock().unwrap().off {
            return None;
        }
        inside::locate(self.work.as_deref()?)
    }

    /// Ask once what cannot change. `None` (it does not exist) is not remembered.
    fn fact(
        &self,
        key: String,
        ask: impl FnOnce() -> Result<Option<String>>,
    ) -> Result<Option<String>> {
        if let Some(known) = self.facts.lock().unwrap().get(&key) {
            return Ok(Some(known.clone()));
        }
        let answer = ask()?;
        if let Some(answer) = &answer {
            self.learn(key, answer.clone());
        }
        Ok(answer)
    }

    fn learn(&self, key: String, answer: String) {
        let mut facts = self.facts.lock().unwrap();
        if facts.len() >= FACTS_MAX {
            facts.clear();
        }
        facts.insert(key, answer);
    }

    /// Let go of what the library has open; the next question opens it
    /// again. For before a long wait: the packs would stay open all that
    /// time, and on Windows git cannot tidy up files that are open.
    pub fn rest(&self) {
        self.lib.lock().unwrap().close();
    }

    pub fn command(&self) -> Command {
        self.command_in(self.work.as_deref())
    }

    fn command_in(&self, work: Option<&Path>) -> Command {
        let mut c = Command::new(platform::git_program());
        match work {
            Some(w) => c.arg("-C").arg(w),
            None => c.arg("--git-dir").arg(&self.common),
        };
        // Do not let a surrounding git process (a hook, an alias) redirect us.
        for k in [
            "GIT_DIR",
            "GIT_WORK_TREE",
            "GIT_INDEX_FILE",
            "GIT_COMMON_DIR",
            "GIT_PREFIX",
        ] {
            c.env_remove(k);
        }
        c.env("GIT_TERMINAL_PROMPT", "0");
        // What is recorded is what the objects say. A replacement set up in
        // this repository (git replace) would make one object read as another.
        c.env("GIT_NO_REPLACE_OBJECTS", "1");
        c.env(NESTED, "1");
        c
    }

    pub fn exec(&self, args: &[&str], envs: &[(&str, &str)], stdin: Option<&str>) -> Result<Out> {
        self.exec_input(args, envs, stdin.map(str::as_bytes))
    }

    pub fn exec_input(
        &self,
        args: &[&str],
        envs: &[(&str, &str)],
        stdin: Option<&[u8]>,
    ) -> Result<Out> {
        if args.first() == Some(&"config") && !args.iter().any(|a| a.starts_with("--get")) {
            // The configuration changes. The library read it when it opened.
            self.lib.lock().unwrap().close();
        }
        self.started.fetch_add(1, Ordering::SeqCst);
        let mut c = self.command();
        c.args(args).stdout(Stdio::piped()).stderr(Stdio::piped());
        for (k, v) in envs {
            c.env(k, v);
        }
        c.stdin(if stdin.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        });
        let mut child = c
            .spawn()
            .map_err(|e| Error::new("git", format!("无法运行 git：{e}")))?;
        if let Some(bytes) = stdin {
            let mut pipe = child.stdin.take().expect("stdin was piped");
            if let Err(e) = pipe.write_all(bytes)
                && e.kind() != std::io::ErrorKind::BrokenPipe
            {
                return Err(e.into());
            }
        }
        let out = child.wait_with_output()?;
        let (stdout, text) = match String::from_utf8(out.stdout) {
            Ok(text) => (text, true),
            Err(odd) => (String::from_utf8_lossy(odd.as_bytes()).into_owned(), false),
        };
        Ok(Out {
            code: out.status.code().unwrap_or(-1),
            stdout,
            stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
            text,
        })
    }

    /// Run a git command that must succeed; returns its output without the final newline.
    pub fn run_env(
        &self,
        args: &[&str],
        envs: &[(&str, &str)],
        stdin: Option<&str>,
    ) -> Result<String> {
        let out = self.exec(args, envs, stdin)?;
        if out.code != 0 {
            return err(
                "git",
                format!("git {} 失败：{}", args.join(" "), out.stderr.trim()),
            );
        }
        Ok(out.stdout.trim_end_matches(['\n', '\r']).to_string())
    }

    pub fn run(&self, args: &[&str]) -> Result<String> {
        self.run_env(args, &[], None)
    }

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

    pub fn commit_tree(
        &self,
        tree: &str,
        parents: &[&str],
        message: &str,
        who: &Ident,
        time: i64,
    ) -> Result<String> {
        let mut args = vec!["commit-tree", tree];
        for p in parents {
            args.push("-p");
            args.push(p);
        }
        if let Some(id) = self.inside(|lib| lib.commit_tree(tree, parents, message, who, time)) {
            return Ok(id);
        }
        let date = format!("{time} +0000");
        let envs = [
            ("GIT_AUTHOR_NAME", who.name.as_str()),
            ("GIT_AUTHOR_EMAIL", who.email.as_str()),
            ("GIT_AUTHOR_DATE", date.as_str()),
            ("GIT_COMMITTER_NAME", who.name.as_str()),
            ("GIT_COMMITTER_EMAIL", who.email.as_str()),
            ("GIT_COMMITTER_DATE", date.as_str()),
        ];
        self.run_env(&args, &envs, Some(message))
    }

    /// Point the ref `name` at `new`. With `old`, only if it currently points
    /// at `old`; returns `false` when it does not. The ref of that name is
    /// written itself, never what a symbolic ref of that name points at.
    ///
    /// The library only makes refs of ours. Moving a ref from a known place
    /// is git's to do: git reads where the ref is while it holds the lock.
    /// The library reads the list of packed refs first and takes the lock
    /// after; a `git pack-refs` in between leaves it comparing with what is
    /// no longer there.
    pub fn update_ref(&self, name: &str, new: &str, old: Option<&str>) -> Result<bool> {
        if old.is_none() && self.inside(|lib| lib.create_ref(name, new)).is_some() {
            return Ok(true);
        }
        let mut args = vec!["update-ref", "--no-deref", name, new];
        if let Some(o) = old {
            args.push(o);
        }
        let out = self.exec(&args, &[], None)?;
        self.moved(name, old, out)
    }

    /// Move `name` from `old` to `new` and drop the ref `spent`, in one step
    /// of git's: both, or neither. `false`: `name` is not at `old`.
    pub fn update_and_drop(&self, name: &str, new: &str, old: &str, spent: &str) -> Result<bool> {
        let steps = format!("update {name} {new} {old}\ndelete {spent}\n");
        let args = ["update-ref", "--no-deref", "--stdin"];
        let out = self.exec(&args, &[], Some(&steps))?;
        self.moved(name, Some(old), out)
    }

    /// What became of a move that git was asked for.
    fn moved(&self, name: &str, old: Option<&str>, out: Out) -> Result<bool> {
        if out.code == 0 {
            return Ok(true);
        }
        if let Some(o) = old
            && self.ref_commit(name)?.as_deref() != Some(o)
        {
            return Ok(false);
        }
        err(
            "git",
            format!("更新引用 {name} 失败：{}", out.stderr.trim()),
        )
    }

    /// Drop the ref `name` itself. Always git's to do: taking a ref out of
    /// the packed list rewrites the whole list, and the library would write
    /// it from what it read before it had the lock.
    pub fn delete_ref(&self, name: &str) {
        let _ = self.exec(&["update-ref", "--no-deref", "-d", name], &[], None);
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

    pub fn config(&self, key: &str) -> Result<Option<String>> {
        if let Some(values) = self.inside(|lib| lib.config(key)) {
            let last = values.last().map(|value| value.trim().to_string());
            return Ok(last.filter(|value| !value.is_empty()));
        }
        let out = self.exec(&["config", "--get", key], &[], None)?;
        Ok((out.code == 0)
            .then(|| out.stdout.trim().to_string())
            .filter(|v| !v.is_empty()))
    }

    /// Every value of a key that may be set several times, in the order git reads them.
    pub fn config_all(&self, key: &str) -> Result<Vec<String>> {
        let tidy = |values: Vec<String>| {
            let values = values.into_iter().map(|value| value.trim().to_string());
            values.filter(|value| !value.is_empty()).collect()
        };
        if let Some(values) = self.inside(|lib| lib.config(key)) {
            return Ok(tidy(values));
        }
        let out = self.exec(&["config", "--get-all", key], &[], None)?;
        Ok(tidy(out.stdout.lines().map(str::to_string).collect()))
    }

    /// The name recorded on versions: configured, or the login name. Never verified.
    pub fn ident(&self) -> Ident {
        const KEYS: [&str; 4] = ["aigit.name", "aigit.email", "user.name", "user.email"];
        let inside = |lib: &Inside| {
            let mut found = vec![];
            for key in KEYS {
                let values = lib.config(key)?;
                found.extend(values.into_iter().map(|value| (key.to_string(), value)));
            }
            Some(found)
        };
        // Every value of the four, with its key, in the order git reads them.
        let found = self.inside(inside).unwrap_or_else(|| {
            let wanted = r"^(aigit|user)\.(name|email)$";
            let out = self.exec(&["config", "--get-regexp", wanted], &[], None);
            let printed = out.map(|out| out.stdout).unwrap_or_default();
            // One "key value" per line.
            let lines = printed.lines().filter_map(|line| line.split_once(' '));
            lines.map(|(k, v)| (k.to_string(), v.to_string())).collect()
        });
        let get = |key: &str| {
            // Where a key is set more than once the last one counts.
            found
                .iter()
                .filter(|(k, v)| k.eq_ignore_ascii_case(key) && !v.trim().is_empty())
                .map(|(_, v)| v.trim().to_string())
                .next_back()
        };
        let name = get("aigit.name")
            .or_else(|| get("user.name"))
            .or_else(platform::username)
            .unwrap_or_else(|| "unknown".to_string());
        let email = get("aigit.email")
            .or_else(|| get("user.email"))
            .unwrap_or_else(|| {
                let local: String = name
                    .chars()
                    .filter(|c| c.is_ascii_alphanumeric() || "-_.".contains(*c))
                    .collect();
                format!(
                    "{}@aigit.local",
                    if local.is_empty() { "unknown" } else { &local }
                )
            });
        Ident { name, email }
    }

    /// Three-way merge of trees: the one merge the kernel knows.
    pub fn merge3(&self, base: &str, ours: &str, theirs: &str) -> Result<Merge> {
        let common = [
            "merge-tree",
            "--write-tree",
            "--name-only",
            "--no-messages",
            "-z",
        ];
        // How a file is merged (merge=union, say) is what the .gitattributes
        // of the side merged in says, and not what those of the directory the
        // command runs in say: the same three trees give the same result
        // wherever they are merged, and that result is remembered.
        let attrs = format!("--attr-source={theirs}");
        let told = version(self)? >= (2, 40);
        let mut args: Vec<&str> = if told { vec![attrs.as_str()] } else { vec![] };
        args.extend(common);
        let mb;
        let (o, t);
        if version(self)? >= (2, 45) {
            mb = format!("--merge-base={base}");
            args.extend([mb.as_str(), ours, theirs]);
        } else {
            // Older git merges commits only: wrap the three trees in throwaway commits.
            let b = self.synthetic(base, None)?;
            o = self.synthetic(ours, Some(&b))?;
            t = self.synthetic(theirs, Some(&b))?;
            args.extend([o.as_str(), t.as_str()]);
        }
        let out = if told {
            self.exec(&args, &[], None)?
        } else {
            // Git before 2.40 cannot be told where to read them. Run inside
            // the git directory it has no work tree, so it reads none but
            // info/attributes, which is the same from wherever it is run.
            self.at(&self.common).exec(&args, &[], None)?
        };
        if out.code != 0 && out.code != 1 {
            return err("git", format!("合并失败：{}", out.stderr.trim()));
        }
        names(&out)?;
        let mut parts = out.stdout.split('\0').filter(|p| !p.is_empty());
        let tree = parts
            .next()
            .map(|t| t.trim().to_string())
            .ok_or_else(|| Error::new("git", "合并没有输出"))?;
        let mut conflicts: Vec<String> = parts.map(str::to_string).collect();
        conflicts.sort();
        conflicts.dedup();
        if out.code == 1 && conflicts.is_empty() {
            return err("git", "合并报告冲突但没有给出文件");
        }
        Ok(Merge { tree, conflicts })
    }

    fn synthetic(&self, tree: &str, parent: Option<&str>) -> Result<String> {
        let who = Ident {
            name: "aigit".into(),
            email: "aigit@aigit.local".into(),
        };
        let parents: Vec<&str> = parent.into_iter().collect();
        self.commit_tree(tree, &parents, "aigit merge input\n", &who, 1_000_000_000)
    }
}

/// The version of the git program, as (major, minor). Two things are done
/// another way for an older git, in this file, and go when the newer git
/// can be asked for everywhere (`merge3`): before 2.45, `merge-tree
/// --merge-base` does not take plain trees; before 2.40, there is no
/// `--attr-source`.
fn version(git: &Git) -> Result<(u32, u32)> {
    static VERSION: OnceLock<(u32, u32)> = OnceLock::new();
    if let Some(v) = VERSION.get() {
        return Ok(*v);
    }
    // Test hook: behave as with that version.
    let text = match std::env::var("AIGIT_TEST_GIT_VERSION") {
        Ok(text) => text,
        Err(_) => git.run(&["version"])?,
    };
    let mut nums = text
        .split(|c: char| !c.is_ascii_digit())
        .filter(|s| !s.is_empty())
        .map(|s| s.parse::<u32>().unwrap_or(0));
    let v = (nums.next().unwrap_or(0), nums.next().unwrap_or(0));
    if v < (2, 38) {
        return err("git", format!("需要 git 2.38 以上，现在是 {text}"));
    }
    Ok(*VERSION.get_or_init(|| v))
}

#[cfg(test)]
mod tests {
    use super::trailers;

    #[test]
    fn trailers_are_read_from_the_last_paragraph_only() {
        let quoted = "title\n\nAs the old commit said:\nAigit-Version: old\n";
        let message =
            format!("{quoted}\nAigit-Change: c1\nAigit-Version: v1\nAigit-Label: a=b\n\n");
        assert_eq!(trailers(&message, "Aigit-Version"), ["v1"]);
        assert_eq!(trailers(&message, "Aigit-Label"), ["a=b"]);
        let followed_by_text = "title\n\nAigit-Change: c1\n\nmore text\n";
        assert!(trailers(followed_by_text, "Aigit-Change").is_empty());
    }
}
