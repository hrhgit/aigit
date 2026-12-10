//! The CLI's own handle to one center (`Center`).
//!
//! This is the ONLY file in `crates/aigit/src` allowed to touch the kernel's
//! `Store` directly: every other CLI module receives `&Center` and talks to
//! the kernel via `Center::ask` / `Center::request` (`request::handle`).
use super::cli_db::CliDb;
use aigit_core::error::{Result, err};
use aigit_core::git::{Git, Merge};
use aigit_core::platform;
use aigit_core::request;
use aigit_core::store::Store;
use serde_json::{Value, json};
use std::cell::{Cell, OnceCell, RefCell};
use std::collections::HashSet;
use std::path::{Path, PathBuf};

/// Kernel request protocol spoken by CLI wrappers.
const CLIENT_PROTOCOL: u64 = 2;

/// Parsed answer from `op: "main"`.
#[derive(Clone, Debug)]
pub struct MainInfo {
    pub main: String,
    pub machine: String,
    pub merge_rules: String,
    pub last_event: i64,
    pub wanted: i64,
}

struct AttachedSnap {
    main: String,
    changes: Vec<Value>,
    close_gone_done: bool,
}

struct MainCache {
    info: MainInfo,
    exact_event: bool,
}

/// CLI handle to one repository's center: git handle, data directory, mirrored
/// branch name, CLI-owned state DB (`cli/state.db`), and private kernel `Store`.
pub struct Center {
    pub git: Git,
    pub dir: PathBuf,
    pub main_branch: String,
    pub cli: CliDb,
    machine_id: OnceCell<String>,
    merge_rules: RefCell<Option<String>>,
    last_wanted: Cell<Option<i64>>,
    main_cache: RefCell<Option<MainCache>>,
    attached_snap: RefCell<Option<AttachedSnap>>,
    /// Open changes that have at least one reverted landing, keyed by `main`.
    /// Preserved across `op: "publish"` (which cannot create or undo reverts)
    /// so dirty `sync` avoids an extra `op: "changes"` when 0 reverts exist.
    reverted_open_snap: RefCell<Option<(String, Vec<Value>)>>,
    seen_warnings: RefCell<HashSet<String>>,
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
            merge_rules: RefCell::new(None),
            last_wanted: Cell::new(None),
            main_cache: RefCell::new(None),
            attached_snap: RefCell::new(None),
            reverted_open_snap: RefCell::new(None),
            seen_warnings: RefCell::new(HashSet::new()),
            store,
        })
    }

    /// Path of a CLI-owned lock file under the center data directory
    /// (`branch.lock`, `runner.lock`, `spread.lock`, `event.lock`).
    pub fn lock_path(&self, name: &str) -> PathBuf {
        self.dir.join(name)
    }

    /// Send a raw JSON request to the kernel (`request::handle`).
    /// Any advisory `warnings` returned by the kernel are printed to stderr
    /// once per command/stream line while staying intact in the JSON answer.
    pub fn request(&self, req: &Value) -> Result<Value> {
        let op = req.get("op").and_then(Value::as_str);
        let is_read = matches!(op, Some("main" | "changes" | "events" | "queue" | "merge"));
        if !is_read {
            self.attached_snap.borrow_mut().take();
            self.last_wanted.set(None);
            self.main_cache.borrow_mut().take();
            if op != Some("publish") {
                self.reverted_open_snap.borrow_mut().take();
            }
        }
        let ans = request::handle(&self.store, req)?;
        if let Some(list) = ans.get("warnings").and_then(Value::as_array) {
            let mut seen = self.seen_warnings.borrow_mut();
            for msg in list.iter().filter_map(Value::as_str) {
                if seen.insert(msg.to_string()) {
                    eprintln!("aigit: {msg}");
                }
            }
        }
        Ok(ans)
    }

    /// Send a protocol-v2 JSON request to the kernel.
    pub fn ask(&self, mut req: Value) -> Result<Value> {
        if let Some(obj) = req.as_object_mut() {
            obj.entry("protocol")
                .or_insert_with(|| json!(CLIENT_PROTOCOL));
        }
        self.request(&req)
    }

    /// Fetch `op: "main"` and cache `machine_id`, `merge_rules`, `wanted`, and
    /// `MainInfo` for the current command (cleared on any write or `done()`).
    /// Pass `on_disk: true` for internal reads that must not trigger a WAL fsync.
    pub fn main_info(&self, on_disk: bool) -> Result<MainInfo> {
        if let Some(cached) = self.main_cache.borrow().as_ref()
            && (on_disk || cached.exact_event)
        {
            return Ok(cached.info.clone());
        }
        let ans = self.ask(json!({"op": "main", "on_disk": on_disk}))?;
        let machine = ans["machine"].as_str().unwrap_or("").to_string();
        let merge_rules = ans["merge_rules"].as_str().unwrap_or("").to_string();
        let wanted = ans["wanted"].as_i64().unwrap_or(0);
        if !machine.is_empty() {
            let _ = self.machine_id.set(machine.clone());
        }
        if !merge_rules.is_empty() {
            *self.merge_rules.borrow_mut() = Some(merge_rules.clone());
        }
        self.last_wanted.set(Some(wanted));
        let info = MainInfo {
            main: ans["main"].as_str().unwrap_or("").to_string(),
            machine,
            merge_rules,
            last_event: ans["last_event"].as_i64().unwrap_or(0),
            wanted,
        };
        *self.main_cache.borrow_mut() = Some(MainCache {
            info: info.clone(),
            exact_event: !on_disk,
        });
        Ok(info)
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

    /// Active queue count observed by the most recent `op: "main"` before any write.
    pub fn last_wanted(&self) -> Option<i64> {
        self.last_wanted.get()
    }

    /// Query all open changes (with `dir` and `landings`) via `op: "changes"` and
    /// remember them for `close_gone`, `WorkDir::open`, `spread`, and `own_reverts`.
    pub fn fetch_attached(&self) -> Result<(String, Vec<Value>)> {
        let ans = self.ask(json!({
            "op": "changes",
            "open": true,
            "with": ["dir", "landings"],
            "on_disk": true,
        }))?;
        let main = ans["main"].as_str().unwrap_or("").to_string();
        let changes = ans["changes"].as_array().cloned().unwrap_or_default();
        self.remember_reverted_open(&main, &changes);
        *self.attached_snap.borrow_mut() = Some(AttachedSnap {
            main: main.clone(),
            changes: changes.clone(),
            close_gone_done: false,
        });
        Ok((main, changes))
    }

    fn remember_reverted_open(&self, main: &str, changes: &[Value]) {
        let reverted: Vec<Value> = changes
            .iter()
            .filter(|c| {
                c["ok"] == true
                    && c["landings"]
                        .as_array()
                        .is_some_and(|a| a.iter().any(|l| l["reverted"].is_string()))
            })
            .cloned()
            .collect();
        *self.reverted_open_snap.borrow_mut() = Some((main.to_string(), reverted));
    }

    /// Take open changes already fetched during `mirror::align` for `close_gone`.
    pub fn take_pending_attached(&self) -> Option<(String, Vec<Value>)> {
        let mut slot = self.attached_snap.borrow_mut();
        let snap = slot.as_ref()?;
        if snap.close_gone_done {
            return None;
        }
        slot.take().map(|s| (s.main, s.changes))
    }

    /// Cache live open local changes verified by `close_gone` for `WorkDir::open`
    /// and same-command read reuse (cleared on any write or lock contention).
    pub fn cache_attached_after_close_gone(&self, main: String, changes: Vec<Value>) {
        self.remember_reverted_open(&main, &changes);
        *self.attached_snap.borrow_mut() = Some(AttachedSnap {
            main,
            changes,
            close_gone_done: true,
        });
    }

    /// Drop any cached attached changes snapshot.
    pub fn clear_attached_cache(&self) {
        self.attached_snap.borrow_mut().take();
        self.reverted_open_snap.borrow_mut().take();
    }

    /// Look up one attached change item from the fresh same-command snapshot.
    pub fn cached_attached_item(&self, change: &str) -> Option<Value> {
        let slot = self.attached_snap.borrow();
        let snap = slot.as_ref()?;
        snap.changes
            .iter()
            .find(|c| c["id"].as_str() == Some(change) && c["dir"]["attached"] == true)
            .cloned()
    }

    /// Look up any open change item (attached or detached) from the same-command snapshot.
    pub fn cached_open_item(&self, change: &str) -> Option<Value> {
        let slot = self.attached_snap.borrow();
        let snap = slot.as_ref()?;
        snap.changes
            .iter()
            .find(|c| c["id"].as_str() == Some(change))
            .cloned()
    }

    /// Look up all open changes on this machine matching `dir_id` from the fresh
    /// same-command snapshot (optionally requiring the snapshot's `main` to match).
    pub fn cached_open_for_dir(
        &self,
        dir_id: &str,
        expected_main: Option<&str>,
    ) -> Option<(String, Vec<Value>)> {
        let (main, raw, needs_machine_filter) = {
            let slot = self.attached_snap.borrow();
            let snap = slot.as_ref()?;
            if expected_main.is_some_and(|m| m != snap.main) {
                return None;
            }
            let items: Vec<Value> = snap
                .changes
                .iter()
                .filter(|c| c["ok"] == true && c["dir"]["id"].as_str() == Some(dir_id))
                .cloned()
                .collect();
            (snap.main.clone(), items, !snap.close_gone_done)
        };
        if raw.is_empty() || !needs_machine_filter {
            return Some((main, raw));
        }
        let ours = self.machine_id().ok()?;
        let items = raw
            .into_iter()
            .filter(|c| {
                c["dir"]["machine"]
                    .as_str()
                    .is_none_or(|m| m.is_empty() || m == ours.as_str())
            })
            .collect();
        Some((main, items))
    }

    /// Look up open changes for `dir_id` that carry at least one reverted landing,
    /// reusing `reverted_open_snap` when `main` matches (survives `op: "publish"`).
    pub fn cached_reverted_for_dir(&self, dir_id: &str, expected_main: &str) -> Option<Vec<Value>> {
        let raw = {
            let slot = self.reverted_open_snap.borrow();
            let (snap_main, list) = slot.as_ref()?;
            if snap_main != expected_main {
                return None;
            }
            let items: Vec<Value> = list
                .iter()
                .filter(|c| c["ok"] == true && c["dir"]["id"].as_str() == Some(dir_id))
                .cloned()
                .collect();
            items
        };
        if raw.is_empty() {
            return Some(raw);
        }
        let ours = self.machine_id().ok()?;
        Some(
            raw.into_iter()
                .filter(|c| {
                    c["dir"]["machine"]
                        .as_str()
                        .is_none_or(|m| m.is_empty() || m == ours.as_str())
                })
                .collect(),
        )
    }

    /// Three-way merge of arbitrary commits/trees via `op: "merge"` (`theirs`).
    pub fn merge_trees(&self, base: &str, tree: &str, theirs: &str) -> Result<Merge> {
        let ans = self.ask(json!({
            "op": "merge",
            "base": base,
            "tree": tree,
            "theirs": theirs,
        }))?;
        let conflicts = ans["conflicts"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|v| v.as_str().map(str::to_string))
            .collect();
        Ok(Merge {
            tree: ans["tree"].as_str().unwrap_or("").to_string(),
            conflicts,
        })
    }

    /// Clear per-turn warning dedup state after `finish()` runs.
    pub fn clear_warnings(&self) {
        self.seen_warnings.borrow_mut().clear();
    }

    /// Fixed kernel boundary to clear per-request CLI and kernel caches and
    /// release open git handles: called between lines in `aigit request --stream`,
    /// across wait/queue-runner idle intervals (`wait`, `queue run`), and before
    /// invoking external hooks/plugins (`pre_land`, `plugin run`, `status`).
    pub fn done(&self) {
        self.merge_rules.borrow_mut().take();
        self.last_wanted.set(None);
        self.main_cache.borrow_mut().take();
        self.attached_snap.borrow_mut().take();
        self.reverted_open_snap.borrow_mut().take();
        self.seen_warnings.borrow_mut().clear();
        self.store.done();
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
