//! Thin wrapper around the `git` program. The small questions that only read
//! objects and refs are answered inside this process where that is possible
//! (`inside/`); everything else, and whatever is not answered there, is the
//! git program.
mod config;
mod exec;
pub(crate) mod history;
mod merge;
mod merge_verify;
mod policy;
mod read;
mod tips;
mod tree_changes;
pub(crate) mod tree_edit;
mod worktree;
mod write;

pub use crate::inside::PlainIndex;
pub use aigit_git_env::local_config_unchanged;
pub(crate) use config::{normalize_config_key, parse_bool};
pub use exec::LOCATION_VARS;
pub use exec::{Out, RawOut};
pub use history::{StepBatch, StepCommit};
pub use merge::{Merge, MergeAsk};
pub(crate) use policy::{MergePolicy, POLICY_CORE_KEYS, POLICY_SECTIONS};
pub use read::parse_actor;
pub use tree_changes::{CheckoutBatch, TreeChange};
pub use tree_edit::{ExistingEntry, TreeEdit, TreeEditor, TreeMode};
pub use worktree::{PreparedCheckout, VerifiedWorktree};
pub use write::RefUpdate;

use crate::error::{Result, err};
use crate::inside::{self, Inside};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

/// Main. A ref of the center's own and not a branch: git cannot check it
/// out as one, so it never moves under anybody's files. In git commands it
/// can be written `aigit/main`.
pub const MAIN: &str = "refs/aigit/main";

/// Set for every git we start, and so for whatever that git starts in turn:
/// the repository's hooks. A command of ours run from there would wait for
/// what the command outside holds while it waits for git, and neither would
/// move. It refuses instead (`main.rs`).
pub const NESTED: &str = "AIGIT_NESTED";

/// Local git config key written by `mainhook::install` recording whether the
/// installed main-checkout `post-commit` hook chains a pre-existing user hook
/// (`"none"` or `"post-commit"`).
pub const MAIN_HOOK_CHAINED: &str = "aigit.mainHookChained";

/// Whether `value` (from `aigit.mainHookChained`) records `hook_name` as
/// chaining a pre-existing hook.
pub fn hook_is_chained(value: &str, hook_name: &str) -> bool {
    value.split(',').any(|part| part.trim() == hook_name)
}

/// How a path differs between two trees.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DiffKind {
    Added,
    Deleted,
    Modified,
}

/// One differing non-tree entry between two trees.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct DiffEntry {
    pub path: String,
    /// Whether either side is a submodule pointer (`160000`).
    pub link: bool,
    pub kind: DiffKind,
}

type DiffCache = HashMap<(String, String), Arc<[DiffEntry]>>;
type StepBatchCache = HashMap<(Option<String>, String), Vec<StepBatch>>;

/// Per-request history caches cleared on `Git::rest()` (R-28, R-38).
#[derive(Debug, Default)]
struct HistoryCache {
    trailers: HashMap<String, crate::message::CommitTrailers>,
    step_batches: StepBatchCache,
    range: HashMap<(String, String), Vec<StepCommit>>,
}

#[derive(Clone, Debug)]
pub struct Git {
    /// The shared git directory: objects and refs.
    pub common: PathBuf,
    /// A work tree to run in, for the commands that need one.
    pub work: Option<PathBuf>,
    /// This work tree's own git directory, passed explicitly as `--git-dir`
    /// so git never walks upward into an outer repository.
    pub gitdir: Option<PathBuf>,
    /// Answers that can never change, such as the tree of a commit named by
    /// its full id. Starting git is the expensive part of most commands, so
    /// these are asked once per process.
    facts: Arc<Mutex<HashMap<String, String>>>,
    /// Structured tree-diff cache keyed by full `(a, b)` tree ids so `changed`
    /// and `added` avoid serializing/deserializing strings on miss or hit.
    diffs: Arc<Mutex<DiffCache>>,
    /// Immutable answers shared only by the workers in one checkout batch.
    checkout_batch: Option<CheckoutBatch>,
    /// Per-request trunk history caches so `advance` + `record_main_transition` and
    /// `effective_base` / `conflict::refresh` do not repeat walks (R-28, R-38).
    history_cache: Arc<Mutex<HistoryCache>>,
    /// The git library's view of the same repository. A command asks dozens
    /// of small questions, and starting a git for each costs far more than
    /// the answers (tens of milliseconds apiece on Windows).
    lib: Arc<Mutex<Lib>>,
    /// How many gits have been started.
    started: Arc<AtomicUsize>,
}

/// Cached repository discovery result per directory (single cache shared by
/// `locate` and `discover_repo`).
#[derive(Clone, Debug)]
enum Discovered {
    /// Located via `inside::locate` or `git rev-parse`.
    Found(Located),
    /// `inside::locate` could not resolve it; `git rev-parse` has not run yet.
    LibMiss,
    /// Confirmed not inside a git repository by `git rev-parse`.
    NotRepo,
}

/// What the library has open (see `inside/`), each opened when first asked.
#[derive(Debug, Default)]
struct Lib {
    /// Ask the git program everything. For tests that compare the two.
    off: bool,
    /// The shared git directory. `Some(None)`: the library cannot be used on it.
    shared: Option<Option<Inside>>,
    /// The git directories of work trees, for their HEAD.
    trees: HashMap<PathBuf, Option<Inside>>,
    /// Single repo discovery cache per directory (`locate` and `discover_repo`).
    discovered: HashMap<PathBuf, Discovered>,
    /// The shared git directory `locate` opened on the way, until it is
    /// asked for (`shared`).
    opened: Option<(PathBuf, Inside)>,
    /// What merges are made under (`policy.rs`), keyed by `self.work`.
    policy: HashMap<Option<PathBuf>, Arc<policy::MergePolicy>>,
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
        self.discovered.clear();
        self.opened = None;
        self.policy.clear();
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

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Ident {
    pub name: String,
    pub email: String,
}

#[derive(Clone, Debug, Default)]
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
    let bare = format!("{key}:");
    let lines: Vec<&str> = message.trim_end_matches(['\n', '\r']).lines().collect();
    let start = lines
        .iter()
        .rposition(|l| l.trim().is_empty())
        .map_or(0, |blank| blank + 1);
    lines[start..]
        .iter()
        .filter_map(|l| {
            l.strip_prefix(&prefix)
                .or_else(|| (l.trim_end() == bare).then_some(""))
        })
        .map(|v| v.trim().to_string())
        .collect()
}

/// One commit of a history that was read.
pub struct Logged {
    pub id: String,
    /// Its first parent; `None` for the very first commit.
    pub parent: Option<String>,
    pub author: Ident,
    pub message: String,
}

impl Git {
    pub fn new(common: impl Into<PathBuf>) -> Git {
        Git {
            common: common.into(),
            work: None,
            gitdir: None,
            facts: Arc::default(),
            diffs: Arc::default(),
            checkout_batch: None,
            history_cache: Arc::default(),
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
        self.sharing(self.common.clone(), Some(work.to_path_buf()), None)
    }

    /// The same repository, pinned to both the work tree root `work` and its
    /// own git directory `gitdir` (`--git-dir` + `--work-tree`).
    pub fn for_worktree(&self, work: &Path, gitdir: &Path) -> Git {
        self.sharing(
            self.common.clone(),
            Some(work.to_path_buf()),
            Some(gitdir.to_path_buf()),
        )
    }

    /// Another handle that shares what this one knows and has open.
    fn sharing(&self, common: PathBuf, work: Option<PathBuf>, gitdir: Option<PathBuf>) -> Git {
        Git {
            common,
            work,
            gitdir,
            facts: self.facts.clone(),
            diffs: self.diffs.clone(),
            checkout_batch: self.checkout_batch.clone(),
            history_cache: self.history_cache.clone(),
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
        let lib = &mut *lib;
        if lib.off {
            return None;
        }
        if lib.shared.is_none() {
            let found = lib.opened.take().filter(|(dir, _)| *dir == self.common);
            let found = found.map(|(_, inside)| inside);
            lib.shared = Some(found.or_else(|| Inside::open(&self.common)));
        }
        ask(lib.shared.as_ref()?.as_ref()?)
    }

    /// Whether the library answers in this repository.
    pub fn has_library(&self) -> bool {
        self.inside(|_| Some(())).is_some()
    }

    /// Decode an ordinary index snapshot. Leave all other formats to Git.
    pub fn plain_index(&self, bytes: &[u8]) -> Option<PlainIndex> {
        self.inside(|lib| lib.plain_index(bytes))
    }

    /// Can an already checked ordinary index stand in for a Git index write?
    pub fn ordinary_index_writes(&self) -> bool {
        self.gitdir.as_ref().is_some_and(|dir| {
            matches!(dir.join("config.worktree").symlink_metadata(), Err(e) if e.kind() == std::io::ErrorKind::NotFound)
        }) && self.inside(Inside::ordinary_index_writes).is_some()
    }

    /// Where the HEAD of the work tree with the git directory `gitdir` is:
    /// the commit, and the full name of the branch it is on (`None` when it
    /// is on no branch). The outer `None`: not answered here, ask git.
    pub fn head_in(&self, gitdir: &Path) -> Option<(String, Option<String>)> {
        if gitdir.as_os_str().is_empty() {
            return None;
        }
        if !gitdir.join("config.worktree").exists()
            && let Some(found) = self.inside(|lib| lib.head_at(gitdir))
        {
            return Some(found);
        }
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
    /// Asked once per directory.
    pub fn locate(&self) -> Option<Located> {
        let work = self.work.as_deref()?;
        let mut lib = self.lib.lock().unwrap();
        if lib.off {
            return None;
        }
        if let Some(known) = lib.discovered.get(work) {
            return match known {
                Discovered::Found(loc) => Some(loc.clone()),
                Discovered::LibMiss | Discovered::NotRepo => None,
            };
        }
        let found = inside::locate(work);
        let located = found.as_ref().map(|(at, _)| at.clone());
        if let Some((at, inside)) = found
            && lib.shared.is_none()
            && lib.opened.is_none()
        {
            lib.opened = Some((PathBuf::from(&at.common), inside));
        }
        let entry = match &located {
            Some(loc) => Discovered::Found(loc.clone()),
            None => Discovered::LibMiss,
        };
        lib.discovered.insert(work.to_path_buf(), entry);
        located
    }

    /// Where the repository around this handle's directory is, found via the
    /// library when possible or `git rev-parse` otherwise. Cached per directory
    /// on this handle (and handles derived via `found_at` / `at`) so `AIGIT_NO_LIB=1`
    /// runs `git rev-parse` at most once per directory.
    pub fn discover_repo(&self) -> Result<Option<Located>> {
        let Some(work) = self.work.as_deref() else {
            return Ok(None);
        };
        let cached = self.lib.lock().unwrap().discovered.get(work).cloned();
        match cached {
            Some(Discovered::Found(loc)) => return Ok(Some(loc)),
            Some(Discovered::NotRepo) => return Ok(None),
            Some(Discovered::LibMiss) => {}
            None => {
                if let Some(located) = self.locate() {
                    return Ok(Some(located));
                }
            }
        }
        let located = self.discover_via_git()?;
        let entry = match &located {
            Some(loc) => Discovered::Found(loc.clone()),
            None => Discovered::NotRepo,
        };
        self.lib
            .lock()
            .unwrap()
            .discovered
            .insert(work.to_path_buf(), entry);
        Ok(located)
    }

    fn discover_via_git(&self) -> Result<Option<Located>> {
        let out = self.exec(
            &[
                "rev-parse",
                "--path-format=absolute",
                "--show-toplevel",
                "--absolute-git-dir",
                "--git-common-dir",
            ],
            &[],
            None,
        )?;
        if out.code == 0 {
            let lines = split_rev_parse_lines(&out.stdout, 3)?;
            return Ok(Some(Located {
                top: Some(lines[0].clone()),
                gitdir: lines[1].clone(),
                common: lines[2].clone(),
            }));
        }
        // Inside `.git` or a bare repository, `--show-toplevel` fails while
        // `--absolute-git-dir` and `--git-common-dir` still succeed.
        let out = self.exec(
            &[
                "rev-parse",
                "--path-format=absolute",
                "--absolute-git-dir",
                "--git-common-dir",
            ],
            &[],
            None,
        )?;
        if out.code != 0 {
            return Ok(None);
        }
        let lines = split_rev_parse_lines(&out.stdout, 2)?;
        Ok(Some(Located {
            top: None,
            gitdir: lines[0].clone(),
            common: lines[1].clone(),
        }))
    }

    /// The commit HEAD is at and the full branch name it points to (`None` when
    /// detached), answered via `head_in` when possible or `git --git-dir <gitdir> rev-parse`
    /// otherwise (never walking parent directories into an outer repository).
    pub fn head_position(&self, gitdir: &Path) -> Result<(String, Option<String>)> {
        if let Some(at) = self.head_in(gitdir) {
            return Ok(at);
        }
        let ask = ["rev-parse", "HEAD^{commit}", "--symbolic-full-name", "HEAD"];
        let out = if gitdir.as_os_str().is_empty() {
            self.exec(&ask, &[], None)?
        } else {
            self.sharing(self.common.clone(), None, Some(gitdir.to_path_buf()))
                .exec(&ask, &[], None)?
        };
        let mut lines = out.stdout.lines();
        // The commit, then the full name of the branch, or `HEAD` when detached.
        let (0, Some(head), Some(name)) = (out.code, lines.next(), lines.next()) else {
            return err("no_head", "这个目录还没有任何提交");
        };
        Ok((head.to_string(), (name != "HEAD").then(|| name.to_string())))
    }

    /// The handle for the repository whose shared git directory `common`
    /// was found with this one (`locate`): what the library opened and
    /// found on the way is kept.
    pub fn found_at(&self, common: &Path) -> Git {
        self.sharing(common.to_path_buf(), None, None)
    }

    /// Ask once what cannot change: when `keep` (it is asked of full ids
    /// only), the answer is remembered. `None` (it does not exist) is not.
    fn fact(
        &self,
        keep: bool,
        key: impl FnOnce() -> String,
        ask: impl FnOnce() -> Result<Option<String>>,
    ) -> Result<Option<String>> {
        if !keep {
            return ask();
        }
        let key = key();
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

    /// Reopen repositories and reread mutable configuration after waiting
    /// for a lock. Keep verified immutable commit ranges within this request.
    pub(crate) fn refresh_config(&self) {
        self.lib.lock().unwrap().close();
    }

    /// Let go of what the library has open; the next question opens it
    /// again. For before a long wait: the packs would stay open all that
    /// time, and on Windows git cannot tidy up files that are open.
    pub fn rest(&self) {
        self.refresh_config();
        let mut hc = self.history_cache.lock().unwrap();
        hc.step_batches.clear();
        hc.range.clear();
        hc.trailers.clear();
    }
}

fn split_rev_parse_lines(stdout: &str, expected: usize) -> Result<Vec<String>> {
    let trimmed = stdout.trim_end_matches(['\n', '\r']);
    let lines: Vec<String> = trimmed
        .split('\n')
        .map(|l| l.trim_end_matches('\r').to_string())
        .collect();
    if lines.len() != expected || lines.iter().any(String::is_empty) {
        let shown = stdout.escape_debug();
        return err(
            "path",
            format!("aigit 现在不支持这样的路径（带换行，或者 git 输出不完整）：{shown}"),
        );
    }
    Ok(lines)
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
