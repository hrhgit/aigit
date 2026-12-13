//! The work-directory side: turns files into versions and brings main into
//! the files. Nothing here is kernel: it calls the kernel's requests and git.
//!
//! Two facts are never stored, because git already knows them:
//! - what the files are based on: the merge base of HEAD and main;
//! - what the files contain: a snapshot taken through a private index.
mod adopt;
pub(crate) mod catch_up;
mod caught_steps;
mod connect;
mod dirs;
mod done;
mod follow;
pub(crate) mod follow_steps;
pub mod hold;
mod land;
mod markers;
mod origin;
mod paths;
mod peer_conflicts;
mod publish;
mod real_index;
mod report;
pub(crate) mod resolution;
mod reverted_status;
mod scan;
mod snapshot;
mod state;
mod state_slots;
mod sync;
pub(crate) mod unpublished;
mod view;
pub(crate) mod worktree;
pub(crate) mod write;

pub use connect::{connect_command, init_command};
pub use dirs::{close_gone, dirs};
pub(crate) use done::{
    after_main_checkout_ff, close_done_at_main, close_if_done_at_main, reached_main,
};
pub use land::{land, not_landed, rejection};
pub use origin::tell_gone;
pub(crate) use origin::{DirIdentity, tracked_identity};
pub use peer_conflicts::{PeerHint, peer_conflict_hints};
pub use publish::publish_only;
pub(crate) use report::show_rejection;
pub use report::status_command;
pub(crate) use reverted_status::split_reason_title_body;
pub use scan::unresolved_on_disk;
pub use state::State;
pub(crate) use state::TreeMove;
pub use sync::{abandon, close, new_change, sync};
pub use unpublished::{UncommittedHint, uncommitted_hint};
pub(crate) use view::item_err;
pub use view::{cli_entry, cli_ls, cli_queue, cli_show};
pub(crate) use worktree::git_busy;
pub use write::sync_recover;

use crate::center::Center;
use aigit_core::error::{Error, Result, err};
use aigit_core::git::{Git, Ident};
use aigit_core::names;
use aigit_core::platform::{self, FileStamp, LockGuard, test_pause, usable_dir};
use serde_json::{Value, json};
use std::cell::{Cell, OnceCell, RefCell};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

pub(crate) const LOCK: &str = "aigit-work.lock";

/// Every read-time queue entry state that has not ended.
pub const IN_LINE: &[&str] = &["queued", "waiting"];

/// Whether read-time queue entry `state` is still active (`queued` or `waiting`).
pub fn is_in_line(state: &str) -> bool {
    IN_LINE.contains(&state)
}

/// Explicit `--title` / `--label` flags passed to the current command.
/// Parsed at the command entry and applied only when a version is actually
/// recorded, so rejected or clean commands never mutate `aigit-work.json`.
#[derive(Default, Clone)]
pub struct Describe {
    /// `Some(Some(t))`: explicit non-empty title; `Some(None)`: explicit
    /// `--title ""` (clear title back to default); `None`: unchanged.
    pub title: Option<Option<String>>,
    pub labels: BTreeMap<String, String>,
    /// Attribution policy, not a request to change metadata.
    pub agent_on_change: bool,
}

impl Describe {
    pub fn parse(title: Option<&str>, labels: &[String]) -> Result<Self> {
        let mut out = Self {
            title: title.map(|t| {
                let t = clean(t);
                (!t.is_empty()).then_some(t)
            }),
            ..Self::default()
        };
        for label in labels {
            // Kept as written. It becomes one line of a commit message, so it has to be one line.
            let Some((k, v)) = names::parse_label(label) else {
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

/// What one run did, for the report.
#[derive(Default)]
pub struct Outcome {
    pub merged: bool,
    pub published: Option<String>,
    /// Fresh status-like change object returned by `op: "publish"` so
    /// `ReportMode::Publish` avoids a duplicate `op: "changes"` read.
    pub(super) published_item: Option<Value>,
    /// Paths that conflict; nothing was changed because of them (JSON `"pending"`).
    pub conflicts: Vec<String>,
    pub closed: Option<(String, String)>,
}

impl Outcome {
    pub(super) fn from_workdir(wd: &mut WorkDir) -> Self {
        Self {
            closed: wd.closed_change.take(),
            ..Self::default()
        }
    }
}

/// Result of attempting to open a work directory without blocking (`open_if_free`).
pub enum TryOpen {
    /// Directory is free and now locked by this handle.
    Free(Box<WorkDir>),
    /// A short-lived aigit command holds `aigit-work.lock` (worth retrying briefly in `spread`).
    CommandBusy,
    /// Occupied for the long term by `aigit hold` (including `land` PID holds).
    Occupied,
}

/// Result of [`WorkDir::open_if_free_matching`]: like [`TryOpen`], plus
/// [`IdentityMismatch`] when the directory's center, worktree/gitdir link, or
/// expected identity changed before recovery could run.
pub(crate) enum TryOpenChecked {
    Free(Box<WorkDir>),
    CommandBusy,
    Occupied,
    IdentityMismatch,
}

/// File stamps that determine `<gitdir>/HEAD`'s resolved commit and branch.
/// Cached on `WorkDir` so repeated `head()` / `branch()` / `position()` calls
/// in one command coalesce into one git read while still observing any external
/// ref move immediately.
#[derive(Clone, PartialEq, Eq)]
struct HeadStamp {
    head: Option<FileStamp>,
    branch_ref: Option<FileStamp>,
    packed: Option<FileStamp>,
    reftable: Option<FileStamp>,
}

struct CachedPosition {
    stamp: HeadStamp,
    head: String,
    branch: Option<String>,
}

pub struct WorkDir {
    pub root: PathBuf,
    pub gitdir: PathBuf,
    pub git: Git,
    pub state: State,
    pub(super) state_dirty: Cell<bool>,
    /// A journaled write (`WriteStep`) is being carried out by this process:
    /// snapshots taken inside it are part of it.
    pub(super) in_step: Cell<bool>,
    /// Change closed by `reached_main` earlier in this command (e.g. `publish --catch-up`).
    pub(super) closed_change: Option<(String, String)>,
    lock: Option<LockGuard>,
    waiting: Option<hold::PidHoldGuard>,
    at: RefCell<Option<CachedPosition>>,
    /// This step's real index, retained across file writes until finalization.
    checked_index: RefCell<Option<write::IndexWrite>>,
    ident: OnceCell<Ident>,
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

impl WorkDir {
    /// Open the work directory that contains `start`. One command at a time per directory.
    pub fn open(center: &Center, start: &Path) -> Result<WorkDir> {
        let (root, gitdir) = WorkDir::find(center, start)?;
        WorkDir::open_at(center, root, gitdir)
    }

    /// Read-only open for `aigit status`: loads state in memory without running
    /// write-step recovery or mutating worktree files (W22).
    pub fn open_readonly(center: &Center, start: &Path) -> Result<WorkDir> {
        let (root, gitdir) = WorkDir::find(center, start)?;
        let lock = match LockGuard::try_take(&gitdir.join(LOCK))? {
            Some(lock) => lock,
            None => {
                let lock = LockGuard::take(&gitdir.join(LOCK))?;
                center.clear_attached_cache();
                lock
            }
        };
        WorkDir::with_lock(center, root, gitdir, lock, false, false)
    }

    /// Open a work directory whose `(root, gitdir)` are already known.
    pub(crate) fn open_at(center: &Center, root: PathBuf, gitdir: PathBuf) -> Result<WorkDir> {
        let lock = match LockGuard::try_take(&gitdir.join(LOCK))? {
            Some(lock) => lock,
            None => {
                let lock = LockGuard::take(&gitdir.join(LOCK))?;
                center.clear_attached_cache();
                lock
            }
        };
        WorkDir::with_lock(center, root, gitdir, lock, false, true)
    }

    /// Open a work directory without blocking on `aigit-work.lock`, ignoring
    /// `aigit hold` (used by `mainhook/post_commit.rs`, M-05: holds only block
    /// automatic main catch-up, not recording/replaying commits).
    pub(crate) fn try_open_at(center: &Center, root: PathBuf, gitdir: PathBuf) -> Result<TryOpen> {
        let Some(lock) = LockGuard::try_take(&gitdir.join(LOCK))? else {
            return Ok(TryOpen::CommandBusy);
        };
        Ok(TryOpen::Free(Box::new(WorkDir::with_lock(
            center, root, gitdir, lock, true, true,
        )?)))
    }

    /// Open a work directory whose `(root, gitdir)` are already resolved, unless
    /// someone is at work in that directory: a command is running there
    /// (`CommandBusy`), or one holds it (`aigit hold`, including waiting `land`
    /// PID holds) (`Occupied`).
    pub(crate) fn open_if_free_at(
        center: &Center,
        root: PathBuf,
        gitdir: PathBuf,
    ) -> Result<TryOpen> {
        let Some(lock) = LockGuard::try_take(&gitdir.join(LOCK))? else {
            return Ok(TryOpen::CommandBusy);
        };
        if hold::held(&gitdir) {
            return Ok(TryOpen::Occupied);
        }
        Ok(TryOpen::Free(Box::new(WorkDir::with_lock(
            center, root, gitdir, lock, true, true,
        )?)))
    }

    /// Like [`open_if_free_at`], but verifies center ownership, `(root, gitdir)`
    /// correspondence, and `expected` identity both before taking
    /// `aigit-work.lock` and again inside the lock before entering
    /// `WorkDir::with_lock` recovery.
    pub(crate) fn open_if_free_matching(
        center: &Center,
        root: PathBuf,
        gitdir: PathBuf,
        expected: &DirIdentity,
    ) -> Result<TryOpenChecked> {
        if !worktree::verify_dir_identity(center, &root, &gitdir, expected) {
            return Ok(TryOpenChecked::IdentityMismatch);
        }
        let lock = match LockGuard::try_take(&gitdir.join(LOCK)) {
            Ok(Some(lock)) => lock,
            Ok(None) => return Ok(TryOpenChecked::CommandBusy),
            Err(e) => {
                if !worktree::verify_dir_identity(center, &root, &gitdir, expected) {
                    return Ok(TryOpenChecked::IdentityMismatch);
                }
                return Err(e);
            }
        };
        test_pause("open_if_free_after_lock");
        if !worktree::verify_dir_identity(center, &root, &gitdir, expected) {
            return Ok(TryOpenChecked::IdentityMismatch);
        }
        if hold::held(&gitdir) {
            return Ok(TryOpenChecked::Occupied);
        }
        Ok(TryOpenChecked::Free(Box::new(WorkDir::with_lock(
            center, root, gitdir, lock, true, true,
        )?)))
    }

    /// The top of the work tree around `start`, and its git directory.
    pub(crate) fn find(center: &Center, start: &Path) -> Result<(PathBuf, PathBuf)> {
        WorkDir::find_at(&center.git.at(start), start)
    }

    /// Locate a work directory without opening the center.
    pub(crate) fn find_at(git: &Git, start: &Path) -> Result<(PathBuf, PathBuf)> {
        let Some((top, gitdir)) = git
            .discover_repo()?
            .and_then(|found| found.top.map(|top| (top, found.gitdir)))
        else {
            return err(
                "not_a_workdir",
                format!(
                    "{} 不是工作目录（要在仓库的某个检出里运行）",
                    start.display()
                ),
            );
        };
        Ok((usable_dir(&top)?, usable_dir(&gitdir)?))
    }

    fn with_lock(
        center: &Center,
        root: PathBuf,
        gitdir: PathBuf,
        lock: LockGuard,
        quiet: bool,
        do_recover: bool,
    ) -> Result<WorkDir> {
        let mut wd = WorkDir {
            git: center.git.for_worktree(&root, &gitdir),
            root,
            gitdir,
            state: State::default(),
            state_dirty: Cell::new(false),
            in_step: Cell::new(false),
            closed_change: None,
            lock: Some(lock),
            waiting: None,
            at: RefCell::new(None),
            checked_index: RefCell::new(None),
            ident: OnceCell::new(),
        };
        wd.load(center, quiet, !do_recover)?;
        if do_recover {
            wd.recover_index_lock()?;
            wd.recover(center)?;
        }
        let _ = wd.refresh_merging(center);
        Ok(wd)
    }

    /// Refuse unrecognized records even for commands that take no snapshot.
    /// A known step that is still blocked can be retried before the snapshot.
    fn recover(&mut self, center: &Center) -> Result<()> {
        if let Err(e) = self.recover_files(center) {
            if e.code == "unfinished_write" {
                return Err(e);
            }
            eprintln!(
                "aigit: 恢复工作目录 {} 时受阻，下次重试：{}",
                self.root.display(),
                e.message
            );
        }
        Ok(())
    }

    /// Let other commands use this directory while we wait for something
    /// slow (waiting on landing). Writes a PID hold under `aigit-hold/` before
    /// releasing `aigit-work.lock` so `spread`/`align` leave this directory
    /// alone until `resume()` or exit.
    pub(super) fn pause(&mut self, prefix: &str) -> Result<()> {
        let waiting = hold::acquire_pid_hold(&self.gitdir, prefix)?;
        self.waiting = Some(waiting);
        self.checked_index.take();
        self.lock = None;
        Ok(())
    }

    /// Drop the PID hold written by `pause()` without re-acquiring the lock
    /// (used when returning early without touching the workdir again).
    pub(super) fn clear_pause(&mut self) {
        self.waiting = None;
    }

    pub(super) fn resume(&mut self, center: &Center) -> Result<()> {
        self.lock = Some(LockGuard::take(&self.gitdir.join(LOCK))?);
        self.waiting = None;
        center.clear_attached_cache();
        self.clear_position();
        self.closed_change = None;
        self.load(center, false, false)?;
        self.recover_index_lock()?;
        self.recover(center)?;
        let _ = self.refresh_merging(center);
        Ok(())
    }

    pub(super) fn clear_position(&self) {
        self.at.borrow_mut().take();
    }

    fn head_stamp(&self, branch: Option<&str>) -> HeadStamp {
        HeadStamp {
            head: platform::file_stamp(&self.gitdir.join("HEAD")),
            branch_ref: branch.and_then(|r| platform::file_stamp(&self.git.common.join(r))),
            packed: platform::file_stamp(&self.git.common.join("packed-refs")),
            reftable: platform::file_stamp(&self.git.common.join("reftable").join("tables.list")),
        }
    }

    /// Verify that the worktree root exists and `<root>/.git` points back to
    /// `self.gitdir` (not deleted, unmounted, replaced, or an unreadable FUSE mount).
    pub(crate) fn ensure_worktree(&self) -> Result<()> {
        match worktree::locate_at(&self.git, &self.root, &self.gitdir) {
            worktree::Location::Live { .. } => Ok(()),
            worktree::Location::Gone => err(
                "worktree_missing",
                format!(
                    "工作目录 {} 现在不在（目录不存在、已卸载或 .git 未指向该工作目录），保留进行中的状态等它回来再做",
                    self.root.display()
                ),
            ),
            worktree::Location::Unreachable { why } => err(
                "worktree_missing",
                format!(
                    "工作目录 {} 暂时无法访问（{why}），保留进行中的状态等它回来再做",
                    self.root.display()
                ),
            ),
        }
    }

    /// The commit HEAD is at and the branch it is on, cached per `HeadStamp`
    /// so repeated queries in one command coalesce into one read while any
    /// external or internal ref move invalidates immediately.
    pub(crate) fn position(&self) -> Result<(String, Option<String>)> {
        if let Some(cached) = self.at.borrow().as_ref()
            && cached.stamp == self.head_stamp(cached.branch.as_deref())
        {
            return Ok((cached.head.clone(), cached.branch.clone()));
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
        let stamp = self.head_stamp(at.1.as_deref());
        *self.at.borrow_mut() = Some(CachedPosition {
            stamp,
            head: at.0.clone(),
            branch: at.1.clone(),
        });
        Ok(at)
    }

    pub(crate) fn head(&self) -> Result<String> {
        Ok(self.position()?.0)
    }

    /// The branch HEAD is on, as a full ref name; `None` when detached.
    pub(crate) fn branch(&self) -> Result<Option<String>> {
        Ok(self.position()?.1)
    }

    /// Clear stale automatic catch-up notes once at main, marking local state dirty.
    pub(crate) fn clear_catch_up_notes(&mut self) {
        let cleared = self.state.catch_up_error.clear() | self.state.catch_up_blocked.clear();
        if cleared {
            self.state_dirty.set(true);
        }
    }

    /// The name versions made here are recorded under.
    pub(super) fn ident(&self) -> Ident {
        self.ident.get_or_init(|| self.git.ident()).clone()
    }

    pub(super) fn title_for(&self, center: &Center, explicit: Option<&str>) -> String {
        if let Some(t) = explicit.map(clean).filter(|t| !t.is_empty()) {
            return t;
        }
        if let Ok(Some(branch)) = self.branch() {
            let short = branch.strip_prefix("refs/heads/").unwrap_or(&branch);
            let short = short.strip_prefix("aigit/").unwrap_or(short);
            if short != center.main_branch {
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
    /// When `include_own_pending` is `false`, aigit's own `following`/`merging`
    /// records (which can still be settled automatically) are excluded.
    pub fn midway(&self, include_own_pending: bool) -> Option<String> {
        const MERGING: &str = "并入主干做到一半，在那里运行 aigit sync 把它做完";
        if self.pending_write().exists() {
            return Some("上一步写入未完成，稍后重试".into());
        }
        if let Some(what) = git_busy(&self.gitdir) {
            return Some(format!(" git 的 {what} 还没做完"));
        }
        if !self.state.unresolved.is_empty() {
            return Some(MERGING.to_string());
        }
        if include_own_pending {
            if self.state.following.is_some() {
                return Some(
                    "跟主干做到一半（aigit.followCommand），在那里运行 aigit sync 把它做完"
                        .to_string(),
                );
            }
            if self.state.merging.is_some() {
                return Some(MERGING.to_string());
            }
        }
        None
    }

    /// Conflict markers and non-text conflicts must be resolved before anything
    /// new is recorded (W06).
    pub(super) fn check_resolved(&mut self, center: &Center) -> Result<()> {
        if self.state.unresolved.is_empty() {
            return Ok(());
        }
        self.ensure_worktree()?;
        let all = self.state.unresolved.clone();
        let mut left = vec![];
        for p in &all {
            if self.is_path_unresolved(center, p, &all)? {
                left.push(p.clone());
            }
        }
        if left.is_empty() {
            self.state.unresolved.clear();
            self.state.unresolved_entries.clear();
            return self.save();
        }
        let e = Error::new(
            "unresolved",
            format!("还有 {} 个文件里的冲突没解，解完再运行", left.len()),
        );
        Err(e.with(json!({"paths": left})))
    }
}

#[cfg(test)]
mod tests {
    use super::Describe;
    use std::collections::BTreeMap;

    #[test]
    fn only_queued_and_waiting_are_in_line() {
        assert_eq!(super::IN_LINE, &["queued", "waiting"]);
        assert!(!super::is_in_line("running"));
    }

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
