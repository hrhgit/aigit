//! The CLI's own handle to one center (`Center`).
//!
//! This is the ONLY file in `crates/aigit/src` allowed to touch the kernel's
//! `Store` directly: every other CLI module receives `&Center` and talks to
//! the kernel via `Center::ask` / `Center::request` (`request::handle`), plus
//! the few wrapped calls documented in `docs/core/kernel-line.md`.
use super::cli_db::CliDb;
use aigit_core::error::{Error, Result, err};
use aigit_core::git::{Git, Merge};
use aigit_core::platform;
use aigit_core::request;
use aigit_core::store::Store;
use serde_json::{Value, json};
use std::cell::OnceCell;
use std::collections::HashSet;
use std::path::{Path, PathBuf};

/// Kernel request protocol spoken by CLI wrappers.
const CLIENT_PROTOCOL: u64 = 2;

/// A change a work directory on this machine is at work on.
pub struct LocalOrigin {
    pub change: String,
    pub git_dir: String,
    pub id: Option<String>,
}

/// Parsed answer from `op: "main"`.
#[derive(Clone, Debug)]
pub struct MainInfo {
    pub main: String,
    pub machine: String,
    pub merge_rules: String,
    pub last_event: i64,
    pub wanted: i64,
}

/// CLI handle to one repository's center: git handle, data directory, mirrored
/// branch name, CLI-owned state DB (`cli/state.db`), and private kernel `Store`.
pub struct Center {
    pub git: Git,
    pub dir: PathBuf,
    pub main_branch: String,
    pub cli: CliDb,
    machine_id: OnceCell<String>,
    merge_rules: std::cell::RefCell<Option<String>>,
    store: Store,
}

impl Center {
    /// Locate the shared git directory containing `start` using `git` directly.
    pub fn common_dir(start: &Path) -> Result<PathBuf> {
        let around = Git::around(start);
        common_of(&around, start)
    }

    /// Initialize a center in `common` (or open an existing one idempotently).
    pub fn init(common: &Path, from: &Path, main: Option<&str>) -> Result<Center> {
        let store = Store::init(common, from, main)?;
        let center = Self::build(Git::new(common), store)?;
        center.cli.ensure_created()?;
        Ok(center)
    }

    /// Open an existing center given its shared git directory `common`.
    pub fn open(common: &Path) -> Result<Center> {
        Self::open_git(Git::new(common))
    }

    /// Open an existing center from any directory inside the repository.
    pub fn discover(start: &Path) -> Result<Center> {
        let around = Git::around(start);
        let common = common_of(&around, start)?;
        Self::open_git(around.found_at(&common))
    }

    fn open_git(git: Git) -> Result<Center> {
        let store = Store::open_with(git.clone())?;
        Self::build(git, store)
    }

    fn build(git: Git, store: Store) -> Result<Center> {
        let dir = git.common.join("aigit");
        let main_branch = read_main_branch(&git)?;
        let cli = CliDb::new(dir.join("cli").join("state.db"));
        Ok(Center {
            git,
            dir,
            main_branch,
            cli,
            machine_id: OnceCell::new(),
            merge_rules: std::cell::RefCell::new(None),
            store,
        })
    }

    /// Path of a CLI-owned lock file under the center data directory
    /// (`branch.lock`, `runner.lock`, `spread.lock`, `event.lock`).
    pub fn lock_path(&self, name: &str) -> PathBuf {
        self.dir.join(name)
    }

    /// Send a raw JSON request to the kernel (`request::handle`).
    pub fn request(&self, req: &Value) -> Result<Value> {
        request::handle(&self.store, req)
    }

    /// Send a protocol-v2 JSON request to the kernel.
    pub fn ask(&self, mut req: Value) -> Result<Value> {
        if let Some(obj) = req.as_object_mut() {
            obj.entry("protocol")
                .or_insert_with(|| json!(CLIENT_PROTOCOL));
        }
        self.request(&req)
    }

    /// Fetch `op: "main"` and cache `machine_id` and `merge_rules`. Pass
    /// `on_disk: true` for internal reads that must not trigger a WAL fsync.
    pub fn main_info(&self, on_disk: bool) -> Result<MainInfo> {
        let ans = self.ask(json!({"op": "main", "on_disk": on_disk}))?;
        let machine = ans["machine"].as_str().unwrap_or("").to_string();
        let merge_rules = ans["merge_rules"].as_str().unwrap_or("").to_string();
        if !machine.is_empty() {
            let _ = self.machine_id.set(machine.clone());
        }
        if !merge_rules.is_empty() {
            *self.merge_rules.borrow_mut() = Some(merge_rules.clone());
        }
        Ok(MainInfo {
            main: ans["main"].as_str().unwrap_or("").to_string(),
            machine,
            merge_rules,
            last_event: ans["last_event"].as_i64().unwrap_or(0),
            wanted: ans["wanted"].as_i64().unwrap_or(0),
        })
    }

    /// Return `(machine, merge_rules)` for CLI status/show adapters, reusing
    /// values already observed from an earlier `op: "main"` in this handle.
    pub fn center_meta(&self) -> Result<(String, String)> {
        if let (Some(machine), Some(rules)) = (
            self.machine_id.get().cloned(),
            self.merge_rules.borrow().clone(),
        ) {
            return Ok((machine, rules));
        }
        let info = self.main_info(true)?;
        Ok((info.machine, info.merge_rules))
    }

    /// Immutable machine UUID of this center, cached after the first `op: "main"`.
    pub fn machine_id(&self) -> Result<String> {
        if let Some(id) = self.machine_id.get() {
            return Ok(id.clone());
        }
        Ok(self.main_info(true)?.machine)
    }

    /// Kernel wrapper (kept under stop condition): open attached changes on this machine.
    pub fn attached_on(&self) -> Result<Vec<LocalOrigin>> {
        Ok(self
            .store
            .attached_on()?
            .into_iter()
            .map(|o| LocalOrigin {
                change: o.change,
                git_dir: o.git_dir,
                id: o.id,
            })
            .collect())
    }

    /// Kernel wrapper (kept under stop condition): open attached changes for one dir.
    pub fn attached_to(&self, dir_id: &str) -> Result<Vec<String>> {
        self.store.attached_to(dir_id)
    }

    /// Kernel wrapper (kept under stop condition): record `dir_connected` event.
    pub fn record_dir_connected(&self, dir: &str, branch: Option<&str>) -> Result<i64> {
        self.store.record_dir_connected(dir, branch)
    }

    /// Kernel wrapper (kept under stop condition): subset of heads matching live landings.
    pub fn live_landed_heads(&self, heads: &[&str]) -> Result<HashSet<String>> {
        self.store.live_landed_heads(heads)
    }

    /// Kernel wrapper (kept under stop condition): 3-way merge for arbitrary trees.
    pub fn merge3(&self, base: &str, ours: &str, theirs: &str) -> Result<Merge> {
        self.store.merge3(base, ours, theirs)
    }

    /// Kernel wrapper (kept under stop condition): drain advisory conflict refresh errors.
    pub fn take_refresh_errors(&self) -> Vec<Error> {
        self.store.take_refresh_errors()
    }

    /// Kernel wrapper (kept under stop condition): clear reconcile cache between stream lines.
    pub fn clear_reconcile_cache(&self) {
        self.merge_rules.borrow_mut().take();
        self.store.clear_reconcile_cache();
    }
}

fn common_of(git: &Git, start: &Path) -> Result<PathBuf> {
    let Some(found) = git.discover_repo()? else {
        return err("not_a_repo", format!("{} 不在 git 仓库里", start.display()));
    };
    platform::usable_dir(&found.common)
}

fn read_main_branch(git: &Git) -> Result<String> {
    Ok(git.config("aigit.main")?.unwrap_or_else(|| "main".into()))
}
