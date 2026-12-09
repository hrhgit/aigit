//! The work-directory side: turns files into versions and brings main into
//! the files. Nothing here is kernel: it calls the kernel's requests and git.
//!
//! Two facts are never stored, because git already knows them:
//! - what the files are based on: the merge base of HEAD and main;
//! - what the files contain: a snapshot taken through a private index.
mod apply;
mod connect;
mod dirs;
mod done;
mod follow;
pub mod hold;
mod origin;
mod paths;
mod publish;
mod report;
mod runner;
mod snapshot;
pub(crate) mod spread;
mod state;
mod sync;

pub use connect::{connect_command, init_command};
pub use dirs::{close_gone, dirs};
pub(crate) use done::after_main_checkout_ff;
pub use follow::KEY as FOLLOW_KEY;
pub use publish::publish_only;
pub use report::status_command;
pub use runner::{kick_runner, run_queue, runner_lives, spawn_runner};
pub use state::State;
pub use state::tell_gone;
pub use sync::{abandon, close, land, new_change, not_landed, rejection, sync, wait_for};

use aigit_core::error::{Error, Result, err};
use aigit_core::git::{Git, Ident};
use aigit_core::request;
use aigit_core::store::{Store, usable_dir};
pub(crate) use aigit_core::store::{lock_at, try_take};
use paths::has_markers;
use serde_json::{Value, json};
use std::cell::{OnceCell, RefCell};
use std::collections::BTreeMap;
use std::fs::{self, File};
use std::path::{Path, PathBuf};

const LOCK: &str = "aigit-work.lock";
/// Held, shared, by a command that waits in the directory for its landing.
const WAIT: &str = "aigit-wait.lock";

/// Explicit `--title` / `--label` flags passed to the current command.
/// Parsed at the command entry and applied only when a version is actually
/// recorded, so rejected or clean commands never mutate `aigit-work.json`.
#[derive(Default, Clone)]
pub struct Describe {
    /// `Some(Some(t))`: explicit non-empty title; `Some(None)`: explicit
    /// `--title ""` (clear title back to default); `None`: unchanged.
    pub title: Option<Option<String>>,
    pub labels: BTreeMap<String, String>,
}

impl Describe {
    pub fn parse(title: Option<&str>, labels: &[String]) -> Result<Self> {
        let mut out = Self {
            title: title.map(|t| {
                let t = clean(t);
                (!t.is_empty()).then_some(t)
            }),
            labels: BTreeMap::new(),
        };
        for label in labels {
            // Kept as written. It becomes one line of a commit message, so it has to be one line.
            let Some((k, v)) = aigit_core::publish::parse_label(label) else {
                let shown = label.escape_debug();
                return err("usage", format!("标签要写成一行 键=值，键不能空：{shown}"));
            };
            out.labels.insert(k.to_string(), v.to_string());
        }
        Ok(out)
    }

    pub fn is_empty(&self) -> bool {
        self.title.is_none() && self.labels.is_empty()
    }

    pub(super) fn apply_to(
        &self,
        title: &mut Option<String>,
        labels: &mut BTreeMap<String, String>,
    ) {
        if let Some(t) = &self.title {
            *title = t.clone();
        }
        for (k, v) in &self.labels {
            labels.insert(k.clone(), v.clone());
        }
    }
}

/// Pre-fetched kernel `status` paired with DB change tokens so `report_with`
/// reuses it only when neither another connection nor this one changed the DB.
pub struct StatusSnap {
    pub value: Value,
    pub dv_before: i64,
    pub seq_after: i64,
}

/// What one run did, for the report.
#[derive(Default)]
pub struct Outcome {
    pub merged: bool,
    pub published: Option<String>,
    /// Paths that conflict; nothing was changed because of them.
    pub pending: Vec<String>,
    pub closed: Option<(String, String)>,
    /// Pre-fetched kernel `status` for this directory's change on the current
    /// main, reused by `report` only when nothing in the center changed since.
    pub status: Option<StatusSnap>,
}

/// Result of attempting to open a work directory without blocking (`open_if_free`).
pub enum TryOpen {
    /// Directory is free and now locked by this handle.
    Free(Box<WorkDir>),
    /// A short-lived aigit command holds `aigit-work.lock` (worth retrying briefly in `spread`).
    CommandBusy,
    /// Occupied for the long term by `aigit hold` or a waiting `land` (`aigit-wait.lock`).
    Occupied,
}

pub struct WorkDir {
    pub root: PathBuf,
    pub gitdir: PathBuf,
    pub git: Git,
    pub state: State,
    lock: Option<File>,
    waiting: Option<File>,
    /// HEAD and the branch it is on. Asked once: while a command holds the
    /// directory's lock, it is the only program of ours that moves them.
    /// (From outside the directory only the queue runner moves them, when
    /// it carries main to the directories, and it holds this lock as well:
    /// `mirror.rs`.)
    pub(super) at: RefCell<Option<(String, Option<String>)>>,
    ident: OnceCell<Ident>,
}

pub fn ask(store: &Store, req: Value) -> Result<Value> {
    request::handle(store, &req)
}

pub(super) fn data_version(store: &Store) -> i64 {
    store.db_data_version()
}

pub(super) fn has_stale_for(store: &Store, change: &str) -> bool {
    store.has_stale_for(change)
}

pub(super) fn ask_status(store: &Store, req: Value) -> Result<StatusSnap> {
    let dv_before = data_version(store);
    let value = ask(store, req)?;
    let seq_after = aigit_core::events::last_event(store).unwrap_or(-1);
    Ok(StatusSnap {
        value,
        dv_before,
        seq_after,
    })
}

/// The items of a JSON array; none when it is not one.
pub(crate) fn items(v: &Value) -> impl Iterator<Item = &Value> {
    v.as_array().into_iter().flatten()
}

pub(crate) fn strings(v: &Value) -> Vec<String> {
    items(v)
        .filter_map(|x| x.as_str().map(str::to_string))
        .collect()
}

pub(super) fn text(v: &Value) -> String {
    v.as_str().unwrap_or("").to_string()
}

/// A title is one line. Nothing else is done to what the author wrote.
pub fn clean(text: &str) -> String {
    text.lines().next().unwrap_or("").trim().to_string()
}

/// Taken and held, waiting for it if need be.
pub(crate) fn take_lock(path: &Path) -> Result<File> {
    let file = lock_at(path)?;
    file.lock()?;
    Ok(file)
}

/// What git itself is in the middle of in the git directory `gitdir`.
pub(crate) fn git_busy(gitdir: &Path) -> Option<&'static str> {
    [
        ("rebase-merge", "rebase"),
        ("rebase-apply", "rebase"),
        ("MERGE_HEAD", "merge"),
        ("CHERRY_PICK_HEAD", "cherry-pick"),
        ("REVERT_HEAD", "revert"),
        ("sequencer", "sequencer"),
        ("BISECT_LOG", "bisect"),
    ]
    .into_iter()
    .find(|(file, _)| gitdir.join(file).exists())
    .map(|(_, what)| what)
}

impl WorkDir {
    /// Open the work directory that contains `start`. One command at a time per directory.
    pub fn open(store: &Store, start: &Path) -> Result<WorkDir> {
        let (root, gitdir) = WorkDir::find(store, start)?;
        let lock = take_lock(&gitdir.join(LOCK))?;
        Ok(WorkDir::held(store, root, gitdir, lock, false))
    }

    /// The same, unless someone is at work in that directory: a command is
    /// running there (`CommandBusy`), or one waits there for its landing
    /// (`aigit-wait.lock`) or holds it (`aigit hold`) (`Occupied`).
    pub fn open_if_free(store: &Store, start: &Path) -> Result<TryOpen> {
        let (root, gitdir) = WorkDir::find(store, start)?;
        WorkDir::open_if_free_at(store, root, gitdir)
    }

    /// `open_if_free` reusing `(root, gitdir)` already resolved by `WorkDir::find`.
    pub(crate) fn open_if_free_at(
        store: &Store,
        root: PathBuf,
        gitdir: PathBuf,
    ) -> Result<TryOpen> {
        let lock = lock_at(&gitdir.join(LOCK))?;
        if !try_take(&lock)? {
            return Ok(TryOpen::CommandBusy);
        }
        // With the directory held nobody can begin to wait in it: whoever
        // does holds it until it waits. No such file: nobody ever waited here.
        if let Ok(waiting) = File::open(gitdir.join(WAIT))
            && !try_take(&waiting)?
        {
            return Ok(TryOpen::Occupied);
        }
        // Someone at work here who is not a command of ours (`hold.rs`).
        if hold::held(&gitdir) {
            return Ok(TryOpen::Occupied);
        }
        Ok(TryOpen::Free(Box::new(WorkDir::held(
            store, root, gitdir, lock, true,
        ))))
    }

    /// The top of the work tree around `start`, and its git directory.
    pub(crate) fn find(store: &Store, start: &Path) -> Result<(PathBuf, PathBuf)> {
        let git = store.git.at(start);
        let Some(found) = git.discover_repo()? else {
            return err(
                "not_a_workdir",
                format!(
                    "{} 不是工作目录（要在仓库的某个检出里运行）",
                    start.display()
                ),
            );
        };
        let Some(top) = found.top else {
            return err(
                "not_a_workdir",
                format!(
                    "{} 不是工作目录（要在仓库的某个检出里运行）",
                    start.display()
                ),
            );
        };
        Ok((usable_dir(&top)?, usable_dir(&found.gitdir)?))
    }

    fn held(store: &Store, root: PathBuf, gitdir: PathBuf, lock: File, quiet: bool) -> WorkDir {
        let mut wd = WorkDir {
            git: store.git.at(&root),
            root,
            gitdir,
            state: State::default(),
            lock: Some(lock),
            waiting: None,
            at: RefCell::new(None),
            ident: OnceCell::new(),
        };
        wd.load(store, quiet);
        wd
    }

    /// Let other commands use this directory while we wait for something
    /// slow. Whoever comes from outside to move the files finds it taken all
    /// the same (`open_if_free`): a command is at work here.
    pub(super) fn pause(&mut self) -> Result<()> {
        let waiting = lock_at(&self.gitdir.join(WAIT))?;
        waiting.lock_shared()?; // shared: a second command may come to wait here too
        self.waiting = Some(waiting);
        self.lock = None;
        Ok(())
    }

    pub(super) fn resume(&mut self, store: &Store) -> Result<()> {
        self.lock = Some(take_lock(&self.gitdir.join(LOCK))?);
        self.waiting = None;
        self.load(store, false);
        self.at.replace(None); // anything may have happened here meanwhile
        Ok(())
    }

    /// Clear the cached `(HEAD, branch)` so the next `head()` / `branch()` re-reads git.
    pub(crate) fn refresh_position(&self) {
        self.at.replace(None);
    }

    /// Verify that the worktree root and its `.git` entry currently exist and are
    /// accessible (not deleted, unmounted, or a disconnected FUSE mount). Any
    /// snapshot or working-tree check refuses to draw conclusions when the worktree
    /// is missing, keeping in-progress state (`following`/`merging`/`unresolved`) intact.
    pub(crate) fn ensure_worktree(&self) -> Result<()> {
        if fs::metadata(&self.root).is_ok_and(|m| m.is_dir())
            && fs::metadata(self.root.join(".git")).is_ok()
        {
            return Ok(());
        }
        err(
            "worktree_missing",
            format!(
                "工作目录 {} 现在不在（目录不存在、已卸载或缺少 .git），保留进行中的状态等它回来再做",
                self.root.display()
            ),
        )
    }

    /// The commit HEAD is at and the branch it is on, from one git.
    fn position(&self) -> Result<(String, Option<String>)> {
        if let Some(known) = self.at.borrow().as_ref() {
            return Ok(known.clone());
        }
        let at = self.git.head_position(&self.gitdir)?;
        // Put there by hand (`git symbolic-ref`): what moves HEAD here would
        // move main or a version, and a landing would move HEAD under the files.
        if let Some(on) = at.1.as_deref().filter(|on| on.starts_with("refs/aigit/")) {
            let text = format!(
                "这个目录的 HEAD 挂在 aigit 自己的引用 {on} 上，它不是分支。用 git checkout <分支> 换到一个分支上再运行"
            );
            return err("odd_head", text);
        }
        self.at.replace(Some(at.clone()));
        Ok(at)
    }

    pub(crate) fn head(&self) -> Result<String> {
        Ok(self.position()?.0)
    }

    /// The branch HEAD is on, as a full ref name; `None` when detached.
    pub(crate) fn branch(&self) -> Result<Option<String>> {
        Ok(self.position()?.1)
    }

    /// The name versions made here are recorded under.
    pub(super) fn ident(&self) -> Ident {
        self.ident.get_or_init(|| self.git.ident()).clone()
    }

    pub(super) fn title_for(&self, store: &Store, explicit: Option<&str>) -> String {
        if let Some(t) = explicit.map(clean).filter(|t| !t.is_empty()) {
            return t;
        }
        if let Ok(Some(branch)) = self.branch() {
            let short = branch.strip_prefix("refs/heads/").unwrap_or(&branch);
            let short = short.strip_prefix("aigit/").unwrap_or(short);
            if short != store.main_branch {
                return clean(short);
            }
        }
        let dir = self
            .root
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        if dir.is_empty() {
            "改动".to_string()
        } else {
            clean(&dir)
        }
    }

    /// Before anything is recorded or moved. While git is half way through an
    /// operation of its own, the files are not something the author made, and
    /// HEAD and the index belong to that operation.
    pub(super) fn check_idle(&self) -> Result<()> {
        let Some(what) = git_busy(&self.gitdir) else {
            return Ok(());
        };
        let e = Error::new(
            "git_busy",
            format!("这个目录里 git 的 {what} 还没做完。做完或者放弃它之后再运行"),
        );
        Err(e.with(json!({"operation": what})))
    }

    /// What this directory is half way through, if anything: then its files
    /// and its HEAD are for a command run here to move, and for no one else.
    pub fn midway(&self) -> Option<String> {
        if let Some(what) = git_busy(&self.gitdir) {
            return Some(format!(" git 的 {what} 还没做完"));
        }
        if self.state.following.is_some() {
            return Some(
                "跟主干做到一半（aigit.followCommand），在那里运行 aigit sync 把它做完".to_string(),
            );
        }
        if self.state.merging.is_some() || !self.state.unresolved.is_empty() {
            return Some("并入主干做到一半，在那里运行 aigit sync 把它做完".to_string());
        }
        None
    }

    /// Conflict markers must be gone before anything new is recorded.
    pub(super) fn check_resolved(&mut self) -> Result<()> {
        if self.state.unresolved.is_empty() {
            return Ok(());
        }
        self.ensure_worktree()?;
        let left: Vec<String> = self
            .state
            .unresolved
            .iter()
            .filter(|p| has_markers(&self.root.join(p)))
            .cloned()
            .collect();
        if left.is_empty() {
            self.state.unresolved.clear();
            return self.save();
        }
        let e = Error::new(
            "unresolved",
            format!("还有 {} 个文件里的冲突标记没解，解完再运行", left.len()),
        );
        Err(e.with(json!({"paths": left})))
    }
}

#[cfg(test)]
mod tests {
    use super::Describe;
    use std::collections::BTreeMap;

    #[test]
    fn describe_parse_normalizes_empty_title_and_applies_cleanly() {
        let empty = Describe::parse(None, &[]).unwrap();
        assert!(empty.is_empty());

        let cleared = Describe::parse(Some("   \nsecond line"), &[]).unwrap();
        assert!(!cleared.is_empty());
        assert_eq!(cleared.title, Some(None));
        let mut title = Some("old".to_string());
        let mut labels = BTreeMap::from([("k".to_string(), "v".to_string())]);
        cleared.apply_to(&mut title, &mut labels);
        assert_eq!(title, None);
        assert_eq!(labels.get("k").map(String::as_str), Some("v"));

        let set = Describe::parse(Some("new\nignored"), &["a=1".to_string()]).unwrap();
        assert_eq!(set.title, Some(Some("new".to_string())));
        set.apply_to(&mut title, &mut labels);
        assert_eq!(title.as_deref(), Some("new"));
        assert_eq!(labels.get("a").map(String::as_str), Some("1"));

        assert!(Describe::parse(None, &["=bad".to_string()]).is_err());
    }
}
