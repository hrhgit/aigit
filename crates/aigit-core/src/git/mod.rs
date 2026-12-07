//! Thin wrapper around the `git` program. The small questions that only read
//! objects and refs are answered inside this process where that is possible
//! (`inside.rs`); everything else, and whatever is not answered there, is the
//! git program.
mod config;
mod exec;
mod merge;
mod read;
mod write;

pub use exec::Out;
pub use merge::Merge;

use crate::error::Result;
use crate::inside::{self, Inside};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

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

/// One commit of a history that was read.
pub struct Logged {
    pub id: String,
    /// Its first parent; `None` for the very first commit.
    pub parent: Option<String>,
    pub message: String,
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
