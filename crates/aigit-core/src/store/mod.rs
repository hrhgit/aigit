//! The data directory: `<git-common-dir>/aigit`. One per repository.
//!
//! Git objects and refs hold the history of main. The store keeps queue,
//! version and event records and rebuilds trunk indexes from that history.
mod history;
mod history_diff;
pub(crate) mod landings;
pub(crate) mod native;
mod origins;
mod reconcile;
mod trunk_step;

pub(crate) use crate::git::MAIN;
pub(crate) use crate::platform::{failpoint, now, test_pause, usable_dir};
pub(crate) use native::{fnv, mark_stale, meta_get, meta_new, meta_set, parsed};
pub(crate) use origins::origin_json;
pub(crate) use reconcile::{MainTransition, TRUNK_MAIN};

use crate::error::{Error, Result, err};
use crate::git::Git;
pub(crate) use aigit_store::Database as Connection;
use std::cell::{OnceCell, RefCell};
use std::path::{Path, PathBuf};
use std::time::Duration;

pub struct Store {
    pub git: Git,
    pub dir: PathBuf,
    pub(crate) db: Connection,
    /// State that belongs to one request/stream turn. It is deliberately
    /// grouped apart from the durable database handle so the request
    /// boundary is visible in the type rather than spread across fields.
    pub(crate) request: RequestState,
    /// Immutable center machine UUID (`meta.machine`), cached for this process.
    machine_id: OnceCell<String>,
    /// The branch main was started from (`aigit.main`). The kernel reads it
    /// when main is started and never moves it. The command keeps the two
    /// level (`mirror/` there).
    pub(crate) main_branch: String,
}

#[derive(Default)]
pub(crate) struct RequestState {
    pub(crate) refresh_errors: RefCell<Vec<Error>>,
    /// Merge-rules fingerprint last checked against `meta.merge_rules`.
    pub(crate) rules_checked: RefCell<Option<String>>,
    /// Main commit already reconciled with a clean conflict refresh.
    pub(crate) reconciled_main: RefCell<Option<String>>,
}

impl RequestState {
    fn clear(&self) {
        self.rules_checked.borrow_mut().take();
        self.reconciled_main.borrow_mut().take();
    }
}

impl Store {
    fn common_of(git: &Git, start: &Path) -> Result<PathBuf> {
        let Some(found) = git.discover_repo()? else {
            return err("not_a_repo", format!("{} 不在 git 仓库里", start.display()));
        };
        usable_dir(&found.common)
    }

    /// Create the data directory, and say which branch main starts from:
    /// `main`, or what was set before, or the branch the directory `from`
    /// is on. Safe to run again: a center that exists is not changed.
    pub fn init(common: &Path, from: &Path, main: Option<&str>) -> Result<Store> {
        let git = Git::new(common);
        let dir = common.join("aigit");
        if dir.join("state.db").is_file() {
            native::check_existing_db_format(&dir)?;
        }
        let had_main_ref = git.ref_commit(MAIN)?.is_some();
        let set = git.config("aigit.main")?;
        let branch = if had_main_ref {
            let branch = set.unwrap_or_else(|| "main".to_string());
            if main.is_some_and(|asked| asked != branch) {
                let text = format!(
                    "这个仓库的中心已经建好，主干是从分支 {branch} 开始的；--main 只在建中心时用"
                );
                return err("exists", text);
            }
            branch
        } else {
            // The whole name, not the short one: with a tag of the same
            // name about, git shortens `refs/heads/main` to `heads/main`.
            let head = git
                .at(from)
                .exec(&["symbolic-ref", "--quiet", "HEAD"], &[], None)?;
            let on = head.stdout.trim().strip_prefix("refs/heads/");
            let on = on.filter(|_| head.code == 0).map(str::to_string);
            let Some(branch) = main.map(str::to_string).or(set).or(on.clone()) else {
                let text = "这个目录的 HEAD 不在分支上：用 --main <分支> 说主干从哪个分支开始";
                return err("no_branch", text);
            };
            if git.ref_commit("refs/heads/aigit/main")?.is_some() {
                let text = "已经有一个叫 aigit/main 的分支，它和主干 aigit/main 在 git 里重名。先给它改个名字";
                return err("name", text);
            }
            let branch_ref = format!("refs/heads/{branch}");
            if git.ref_commit(&branch_ref)?.is_none() {
                if on.as_deref() != Some(branch.as_str()) {
                    return err("no_branch", format!("没有分支 {branch}"));
                }
                // HEAD is on it and it has no commit: a new repository. The
                // branch starts from an empty commit, made only if there is
                // still none: a first commit made at this moment stays.
                let tree = git.empty_tree()?;
                let first = git.commit_tree(&tree, &[], "init\n", &git.ident(), now())?;
                git.update_ref(&branch_ref, &first, Some(""), None)?
                    .require_moved(&branch_ref)?;
            }
            git.config_set("aigit.main", &branch)?;
            branch
        };
        std::fs::create_dir_all(dir.join("hooks"))?;
        let db = native::init(&dir)?;
        let store = Store::with(git, dir, db, branch);
        store.machine_id()?;
        store.reconcile()?;
        // Events the opening reconcile wrote leave through this command, not a request.
        store.flush_events()?;
        Ok(store)
    }

    fn with(git: Git, dir: PathBuf, db: Connection, main_branch: String) -> Store {
        Store {
            git,
            dir,
            db,
            request: RequestState::default(),
            machine_id: OnceCell::new(),
            main_branch,
        }
    }

    /// Mark the end of one request on a long-lived `Store` handle (e.g.
    /// `aigit request --stream` between lines), clearing all per-request
    /// caches: reconcile cache, checked merge-rules mark, and `Git`'s
    /// config/merge-policy cache.
    pub fn done(&self) {
        self.request.clear();
        self.git.rest();
    }

    pub fn open(common: &Path) -> Result<Store> {
        Store::open_with(Git::new(common))
    }

    /// Open a center sharing an existing [`Git`] handle (its object/config caches).
    pub fn open_with(git: Git) -> Result<Store> {
        let dir = git.common.join("aigit");
        if !dir.join("state.db").is_file() {
            return err(
                "not_initialized",
                "这个仓库还没有 aigit 中心，先运行 aigit init",
            );
        }
        let db = native::open(&dir)?;
        let main_branch = git.config("aigit.main")?.unwrap_or_else(|| "main".into());
        Ok(Store::with(git, dir, db, main_branch))
    }

    /// Open the center of the repository that contains `start`.
    /// What was found and opened on the way is kept for the work tree's
    /// questions (`Git::found_at`).
    pub fn discover(start: &Path) -> Result<Store> {
        let around = Git::around(start);
        let common = Store::common_of(&around, start)?;
        Store::open_with(around.found_at(&common))
    }

    pub(crate) fn meta(&self, key: &str) -> Result<Option<String>> {
        meta_get(&self.db, key)
    }

    /// Record a `dir_connected` event (`change` is `null`) and return its
    /// sequence number (`op: "connect"`). Durability is handled by `request::handle`.
    pub(crate) fn record_dir_connected(
        &self,
        dir: &str,
        dir_id: Option<&str>,
        branch: Option<&str>,
    ) -> Result<i64> {
        let machine = self.machine_id()?;
        let mut data = serde_json::json!({
            "dir": dir,
            "branch": branch,
            "machine": machine,
        });
        if let Some(id) = dir_id {
            data["dir_id"] = serde_json::json!(id);
        }
        self.write(|db| event(db, "dir_connected", None, data))
    }

    /// Whether `commit` is an active (unreverted) landing commit on trunk.
    pub(crate) fn is_live_landing(&self, commit: &str) -> Result<bool> {
        landings::is_commit_live(&self.db, commit)
    }

    /// Try to exclusively lock `name` in the data directory without blocking.
    pub(crate) fn try_take_lock(&self, name: &str) -> Result<Option<crate::platform::LockGuard>> {
        crate::platform::LockGuard::try_take(&self.dir.join(name))
    }

    /// Exclusively lock `name` in the data directory, blocking up to `timeout`
    /// without polling. Returns `Ok(None)` if it stayed busy, or `Err("nested")`
    /// if held by a live ancestor in `AIGIT_LOCKS`.
    pub(crate) fn take_lock_timeout(
        &self,
        name: &str,
        timeout: Duration,
    ) -> Result<Option<crate::platform::LockGuard>> {
        crate::platform::LockGuard::take_timeout(&self.dir.join(name), timeout)
    }

    /// This machine's random id (`meta` key `"machine"`), created on first use
    /// and cached in-process (immutable once created).
    /// Shared by `Aigit-Machine` trailers and `publish`'s `dir.machine`.
    pub(crate) fn machine_id(&self) -> Result<String> {
        if let Some(id) = self.machine_id.get() {
            return Ok(id.clone());
        }
        let id = match self.meta(crate::names::MACHINE_META)? {
            Some(id) => id,
            None => {
                let id = crate::names::new_id()?;
                self.write(|db| meta_new(db, crate::names::MACHINE_META, &id).map(|_| ()))?;
                self.meta(crate::names::MACHINE_META)?.unwrap_or(id)
            }
        };
        let _ = self.machine_id.set(id.clone());
        Ok(id)
    }

    /// Advisory failures after main was recorded, drained at the end of each
    /// kernel request and attached as `warnings`.
    pub(crate) fn take_refresh_errors(&self) -> Vec<Error> {
        self.request.refresh_errors.take()
    }
}

/// Attribute events to their version, falling back to the latest author.
pub(crate) fn event(
    db: &Connection,
    kind: &str,
    change: Option<&str>,
    mut data: serde_json::Value,
) -> Result<i64> {
    use serde_json::Value;
    let change = change.filter(|c| !c.is_empty());
    if let Some(change) = change
        && let Some(map) = data.as_object_mut()
        && !map.contains_key("who")
    {
        let version = map
            .get("version")
            .and_then(Value::as_str)
            .filter(|v| !v.is_empty());
        let mut who = match version {
            Some(v) => crate::names::version_who(db, v)?,
            None => None,
        };
        if who.is_none() {
            who = crate::names::change_who(db, change)?;
        }
        map.insert(
            "who".to_string(),
            who.map(|w| w.to_json()).unwrap_or(Value::Null),
        );
    }
    native::append_event(db, now(), kind, change, &data)
}
