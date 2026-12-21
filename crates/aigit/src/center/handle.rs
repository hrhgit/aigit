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
            seen_warnings: RefCell::new(HashSet::new()),
            store,
        })
    }

    /// A long-lived runner must stop using an obsolete branch binding. The
    /// next command opens a fresh handle and publishes the new target.
    pub(crate) fn main_branch_current(&self) -> Result<bool> {
        Ok(self.main_branch == read_main_branch(&self.git)?)
    }

    /// Path of a CLI-owned lock file under the center data directory
    /// (`branch.lock`, `runner.lock`).
    pub fn lock_path(&self, name: &str) -> PathBuf {
        self.dir.join(name)
    }

    /// Send a raw JSON request to the kernel (`request::handle`).
    /// Any advisory `warnings` returned by the kernel are printed to stderr
    /// once per command/stream line while staying intact in the JSON answer.
    pub fn request(&self, req: &Value) -> Result<Value> {
        // Any request that may mutate state or trigger a queue landing pass
        // (including `op: "queue"`, which runs `queue::pass` and can land
        // queued reverts) must not keep stale same-command caches (W12).
        if Self::request_may_write(req) {
            self.invalidate_caches();
        }
        // Each worker owns its own `Center` and kernel store handle. Shared
        // resources are serialized by their actual kernel/file locks
        // (`queue.lock`, `refresh.lock`, and the Git dot-locks), so requests
        // from independent directories must not queue behind a process-wide
        // mutex here.
        let ans = request::handle(&self.store, req)?;
        // Even a read request may observe an externally advanced `main` via
        // opening reconcile; drop stale caches whenever `main` moved.
        if let Some(main) = ans.get("main").and_then(Value::as_str)
            && self.cached_main_differs(main)
        {
            self.invalidate_caches();
        }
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

    fn request_may_write(req: &Value) -> bool {
        !matches!(
            req.get("op").and_then(Value::as_str),
            Some("main" | "changes" | "events" | "merge")
        )
    }

    fn invalidate_caches(&self) {
        self.attached_snap.borrow_mut().take();
        self.last_wanted.set(None);
        self.main_cache.borrow_mut().take();
    }

    fn cached_main_differs(&self, main: &str) -> bool {
        if self
            .main_cache
            .borrow()
            .as_ref()
            .is_some_and(|c| c.info.main != main)
        {
            return true;
        }
        self.attached_snap
            .borrow()
            .as_ref()
            .is_some_and(|s| s.main != main)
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
    /// remember them for `close_gone`, `WorkDir::open`, and `spread`.
    pub fn fetch_attached(&self) -> Result<(String, Vec<Value>)> {
        let ans = self.ask(json!({
            "op": "changes",
            "open": true,
            "with": ["dir", "landings"],
            "on_disk": true,
        }))?;
        let main = ans["main"].as_str().unwrap_or("").to_string();
        let changes = ans["changes"].as_array().cloned().unwrap_or_default();
        *self.attached_snap.borrow_mut() = Some(AttachedSnap {
            main: main.clone(),
            changes: changes.clone(),
            close_gone_done: false,
        });
        Ok((main, changes))
    }

    /// Return the cached attached snapshot if it already covers `main`, avoiding
    /// redundant `op: "changes"` queries across `prepare` -> `spread` or worker threads.
    pub fn attached_snap_for(&self, main: &str) -> Option<(String, Vec<Value>)> {
        let snap = self.attached_snap.borrow();
        let snap = snap.as_ref()?;
        (snap.main == main).then(|| (snap.main.clone(), snap.changes.clone()))
    }

    /// Seed an isolated handle (e.g. a `spread` worker thread) with an
    /// already-fetched attached snapshot so per-worktree open skips `op: "changes"`.
    pub fn seed_attached_snap(&self, main: String, changes: Vec<Value>) {
        *self.attached_snap.borrow_mut() = Some(AttachedSnap {
            main,
            changes,
            close_gone_done: true,
        });
    }

    /// Take open changes already fetched during `mirror::align` for `close_gone`.
    /// A snapshot `close_gone` itself left behind is kept (see `close_gone_checked`).
    pub fn take_pending_attached(&self) -> Option<(String, Vec<Value>)> {
        let mut slot = self.attached_snap.borrow_mut();
        if slot.as_ref().is_some_and(|s| s.close_gone_done) {
            return None;
        }
        slot.take().map(|s| (s.main, s.changes))
    }

    /// Whether `close_gone` already checked every open change since the last
    /// write of this command: any write drops the snapshot it left, so a
    /// read-only command checks once, not again in `finish()`.
    pub fn close_gone_checked(&self) -> bool {
        self.attached_snap
            .borrow()
            .as_ref()
            .is_some_and(|s| s.close_gone_done)
    }

    /// Cache live open local changes verified by `close_gone` for `WorkDir::open`
    /// and same-command read reuse (cleared on any write or lock contention).
    pub fn cache_attached_after_close_gone(&self, main: String, changes: Vec<Value>) {
        *self.attached_snap.borrow_mut() = Some(AttachedSnap {
            main,
            changes,
            close_gone_done: true,
        });
    }

    /// Drop any cached attached changes snapshot.
    pub fn clear_attached_cache(&self) {
        self.attached_snap.borrow_mut().take();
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

    /// Look up all open changes on this machine matching `dir_id` from the fresh
    /// same-command snapshot.
    pub fn cached_open_for_dir(&self, dir_id: &str) -> Option<Vec<Value>> {
        if self.attached_snap.borrow().as_ref()?.changes.is_empty() {
            return Some(Vec::new());
        }
        // The first machine lookup may observe a new main and invalidate the
        // snapshot. Borrow it again afterwards, including in seeded workers.
        let ours = self.machine_id().ok()?;
        let slot = self.attached_snap.borrow();
        let items = slot
            .as_ref()?
            .changes
            .iter()
            .filter(|c| super::is_local_dir(c, dir_id, &ours))
            .cloned()
            .collect();
        Some(items)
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

#[cfg(test)]
mod tests {
    use super::Center;
    use crate::workdir::{Describe, WorkDir, publish_only};
    use std::fs;
    use std::path::Path;
    use std::process::Command;
    use std::sync::Barrier;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn run_git(root: &Path, dir: &Path, args: &[&str]) {
        let out = Command::new("git")
            .current_dir(dir)
            .env("HOME", root)
            .env("XDG_CONFIG_HOME", root.join(".config"))
            .env("GIT_CONFIG_GLOBAL", root.join("gitconfig"))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    #[test]
    fn same_process_sibling_centers_read_write_and_wait_without_nested() {
        let root =
            std::env::temp_dir().join(format!("aigit-test-center-siblings-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let repo = root.join("repo");
        let w1 = root.join("w1");
        let w2 = root.join("w2");
        fs::create_dir_all(&repo).unwrap();

        run_git(&root, &repo, &["init", "-q", "-b", "main"]);
        run_git(&root, &repo, &["config", "user.name", "tester"]);
        run_git(
            &root,
            &repo,
            &["config", "user.email", "tester@example.invalid"],
        );
        fs::write(repo.join("base.txt"), "base\n").unwrap();
        run_git(&root, &repo, &["add", "base.txt"]);
        run_git(&root, &repo, &["commit", "-q", "-m", "init"]);
        run_git(
            &root,
            &repo,
            &["worktree", "add", "-q", "-b", "b1", w1.to_str().unwrap()],
        );
        run_git(
            &root,
            &repo,
            &["worktree", "add", "-q", "-b", "b2", w2.to_str().unwrap()],
        );

        let common = Center::common_dir(&repo).unwrap();
        let init = Center::init(&common, &repo, Some("main")).unwrap();
        let base_main = init.main_info(true).unwrap().main;
        WorkDir::open(&init, &w1).unwrap().enlist().unwrap();
        WorkDir::open(&init, &w2).unwrap().enlist().unwrap();
        drop(init);

        // 1. Independent same-process reads + parallel writes across two workdirs.
        fs::write(w1.join("a.txt"), "from-w1\n").unwrap();
        fs::write(w2.join("b.txt"), "from-w2\n").unwrap();
        let read_b = Barrier::new(2);
        let write_b = Barrier::new(2);
        std::thread::scope(|s| {
            let handles: Vec<_> = [&w1, &w2]
                .into_iter()
                .map(|dir| {
                    let common = &common;
                    let base_main = &base_main;
                    let read_b = &read_b;
                    let write_b = &write_b;
                    s.spawn(move || {
                        let c = Center::open(common).unwrap();
                        read_b.wait();
                        assert_eq!(c.main_info(true).unwrap().main, *base_main);

                        write_b.wait();
                        let mut wd = WorkDir::open(&c, dir).unwrap();
                        let pub_res =
                            publish_only(&c, &mut wd, &Describe::default(), &[], &[], false, dir)
                                .unwrap();
                        assert!(pub_res["published"].as_str().is_some(), "{pub_res}");
                    })
                })
                .collect();
            for h in handles {
                h.join().unwrap();
            }
        });

        // 2. Sibling threads contending on the SAME workdir's lock wait instead of `nested`.
        let held = Barrier::new(2);
        let stage = AtomicUsize::new(0);
        std::thread::scope(|s| {
            let h1 = s.spawn(|| {
                let c1 = Center::open(&common).unwrap();
                let wd = WorkDir::open(&c1, &w1).unwrap();
                stage.store(1, Ordering::SeqCst);
                held.wait();
                std::thread::yield_now();
                stage.store(2, Ordering::SeqCst);
                drop(wd);
            });
            let h2 = s.spawn(|| {
                let c2 = Center::open(&common).unwrap();
                held.wait();
                let wd = WorkDir::open(&c2, &w1)
                    .expect("sibling waiting on same workdir lock must not fail with nested");
                assert_eq!(stage.load(Ordering::SeqCst), 2);
                drop(wd);
            });
            h1.join().unwrap();
            h2.join().unwrap();
        });

        let check = Center::open(&common).unwrap();
        let (_, changes) = check.fetch_attached().unwrap();
        assert_eq!(
            changes.len(),
            2,
            "both parallel publishes must be recorded: {changes:?}"
        );
        let _ = fs::remove_dir_all(&root);
    }
}
