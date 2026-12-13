//! Call-chain and cross-process exclusive lock tracking (`AIGIT_LOCKS`).
//!
//! Fails fast with `nested` when a same-call-chain step or an external callback
//! (`pre-land`, `followCommand`, `on-event`, `status`) hits a lock held by its
//! caller (`docs/core/main-branch.md`, `docs/plan-local/locks/kernel.md`).
//! In-process locks are tracked per call chain (thread-local owned guards plus
//! inherited [`LockContext`] frames) so sibling threads wait on the OS file
//! lock and external callbacks never inherit sibling locks.
use crate::error::{Error, Result};
use crate::platform;
use serde_json::{Value, json};
use std::cell::RefCell;
use std::fs::File;
use std::io;
use std::marker::PhantomData;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Weak};
use std::time::Duration;

/// Environment variable listing exclusive lock files held by calling aigit
/// processes as a JSON array of `{"pid": <u32>, "path": "<path>"}`.
pub const ENV: &str = "AIGIT_LOCKS";

static NEXT_TOKEN: AtomicU64 = AtomicU64::new(1);

struct HeldLock {
    token: u64,
    pid: u32,
    path: PathBuf,
    /// Inherited by child processes via `export_env()` (`false` => `child_env()` only).
    inherit_child: bool,
}

struct EnteredFrame {
    id: u64,
    locks: Vec<Weak<HeldLock>>,
    lost: bool,
}

#[derive(Default)]
struct CallContext {
    owned: Vec<Weak<HeldLock>>,
    inherited: Vec<EnteredFrame>,
}

impl CallContext {
    fn push_owned(&mut self, lock: Weak<HeldLock>) {
        self.owned.retain(|w| w.strong_count() > 0);
        self.owned.push(lock);
    }

    fn remove_owned(&mut self, token: u64) {
        self.owned
            .retain(|w| w.upgrade().is_some_and(|h| h.token != token));
    }

    fn push_frame(&mut self, id: u64, locks: Vec<Weak<HeldLock>>, lost: bool) {
        self.inherited.push(EnteredFrame { id, locks, lost });
    }

    fn remove_frame(&mut self, id: u64) {
        self.inherited.retain(|f| f.id != id);
    }

    fn is_lost(&self) -> bool {
        self.inherited.iter().any(|f| f.lost)
    }

    fn live_locks(&mut self) -> Vec<Arc<HeldLock>> {
        let mut live: Vec<Arc<HeldLock>> = Vec::new();
        let mut collect = |list: &mut Vec<Weak<HeldLock>>| {
            list.retain(|w| match w.upgrade() {
                Some(held) => {
                    if !live.iter().any(|existing| existing.token == held.token) {
                        live.push(held);
                    }
                    true
                }
                None => false,
            });
        };
        for frame in &mut self.inherited {
            collect(&mut frame.locks);
        }
        collect(&mut self.owned);
        live
    }

    fn capture_weak(&mut self) -> (Vec<Weak<HeldLock>>, bool) {
        let locks = self
            .live_locks()
            .into_iter()
            .map(|h| Arc::downgrade(&h))
            .collect();
        (locks, self.is_lost())
    }

    fn find_path(
        &mut self,
        want: &Path,
    ) -> std::result::Result<Option<(u32, PathBuf)>, &'static str> {
        if let Some(h) = self
            .live_locks()
            .into_iter()
            .find(|h| same_path(&h.path, want))
        {
            return Ok(Some((h.pid, h.path.clone())));
        }
        if self.is_lost() {
            return Err("继承的调用链锁上下文已丢失");
        }
        Ok(None)
    }
}

thread_local! {
    static CONTEXT: RefCell<CallContext> = RefCell::new(CallContext::default());
}

/// Snapshot of the current call chain's live locks (`Send + Sync + Clone`),
/// used to propagate held locks to scoped/child worker threads via [`Self::enter`].
#[derive(Clone, Default)]
pub struct LockContext {
    locks: Vec<Weak<HeldLock>>,
    lost: bool,
}

impl LockContext {
    /// Capture the current thread's active call-chain locks.
    pub fn capture() -> Self {
        match CONTEXT.try_with(|ctx| ctx.borrow_mut().capture_weak()) {
            Ok((locks, lost)) => Self { locks, lost },
            Err(_) => Self {
                locks: Vec::new(),
                lost: true,
            },
        }
    }

    /// Enter this call-chain context on the current thread until the returned
    /// guard is dropped.
    pub fn enter(&self) -> LockContextGuard {
        let frame_id = NEXT_TOKEN.fetch_add(1, Ordering::Relaxed);
        let _ = CONTEXT.try_with(|ctx| {
            ctx.borrow_mut()
                .push_frame(frame_id, self.locks.clone(), self.lost);
        });
        LockContextGuard {
            frame_id,
            _local: PhantomData,
        }
    }
}

/// RAII guard restoring the current thread's call-chain lock context on drop.
pub struct LockContextGuard {
    frame_id: u64,
    _local: PhantomData<Rc<()>>,
}

impl Drop for LockContextGuard {
    fn drop(&mut self) {
        let _ = CONTEXT.try_with(|ctx| ctx.borrow_mut().remove_frame(self.frame_id));
    }
}

/// A file to take a lock on, made if missing; not taken yet.
pub fn lock_at(path: &Path) -> io::Result<File> {
    let mut options = File::options();
    options.create(true).write(true).truncate(false).open(path)
}

/// Take a lock if it is free. `false`: someone else holds it.
pub fn try_take(lock: &File) -> Result<bool> {
    match lock.try_lock() {
        Ok(()) => Ok(true),
        Err(std::fs::TryLockError::WouldBlock) => Ok(false),
        Err(std::fs::TryLockError::Error(e)) => Err(e.into()),
    }
}

/// Exclusive OS file lock guard registered in the current call chain (`!Send`).
/// Use [`LockGuard::detach`] + [`LockTransfer::attach`] to move across threads.
pub struct LockGuard {
    entry: Option<Arc<HeldLock>>,
    file: Option<File>,
    _local: PhantomData<Rc<()>>,
}

/// A held exclusive OS file lock detached from its acquiring thread so it can
/// be moved to another thread and re-attached with [`LockTransfer::attach`].
pub struct LockTransfer {
    entry: Arc<HeldLock>,
    file: File,
}

impl LockTransfer {
    /// Attach this transferred lock to the current thread's call-chain context.
    pub fn attach(self) -> LockGuard {
        let weak = Arc::downgrade(&self.entry);
        let _ = CONTEXT.try_with(|ctx| ctx.borrow_mut().push_owned(weak));
        LockGuard {
            entry: Some(self.entry),
            file: Some(self.file),
            _local: PhantomData,
        }
    }
}

impl Drop for LockGuard {
    fn drop(&mut self) {
        let token = self.entry.as_ref().map(|e| e.token);
        // Drop the strong ref before releasing `self.file` so any inherited
        // `Weak<HeldLock>` sees the release before the OS lock unlocks.
        self.entry.take();
        if let Some(token) = token {
            let _ = CONTEXT.try_with(|ctx| ctx.borrow_mut().remove_owned(token));
        }
    }
}

impl LockGuard {
    /// Blocking acquire; fails fast with `nested` on same-chain or ancestor re-entry.
    pub fn take(path: &Path) -> Result<Self> {
        check_not_held(path)?;
        let file = lock_at(path)?;
        file.lock()?;
        Self::register(file, path, true)
    }

    /// Acquire up to `timeout`; fails fast with `nested`, returns `Ok(None)` on timeout.
    pub(crate) fn take_timeout(path: &Path, timeout: Duration) -> Result<Option<Self>> {
        check_not_held(path)?;
        let file = lock_at(path)?;
        let Some(file) = platform::lock_timeout(file, timeout)? else {
            return Ok(None);
        };
        Ok(Some(Self::register(file, path, true)?))
    }

    /// Non-blocking acquire; returns `Ok(None)` if held.
    pub fn try_take(path: &Path) -> Result<Option<Self>> {
        Self::try_take_scoped(path, true)
    }

    /// Non-blocking acquire kept out of `export_env()` (exported only via [`Self::child_env`]).
    pub fn try_take_private(path: &Path) -> Result<Option<Self>> {
        Self::try_take_scoped(path, false)
    }

    /// Serialize `AIGIT_LOCKS` for a child explicitly authorized by this lock holder.
    pub fn child_env(&self) -> Option<String> {
        export_for(self.entry.as_deref())
    }

    /// Detach from this thread so the lock can be transferred and re-attached.
    pub fn detach(mut self) -> LockTransfer {
        let old = self.entry.take().expect("LockGuard entry present");
        let file = self.file.take().expect("LockGuard file present");
        let (token, pid, path, inherit_child) =
            (old.token, old.pid, old.path.clone(), old.inherit_child);
        // Drop the old Arc before allocating the transferred one so any earlier
        // `LockContext` stops observing this lock as held by the source chain.
        drop(old);
        let _ = CONTEXT.try_with(|ctx| ctx.borrow_mut().remove_owned(token));
        let entry = Arc::new(HeldLock {
            token: NEXT_TOKEN.fetch_add(1, Ordering::Relaxed),
            pid,
            path,
            inherit_child,
        });
        LockTransfer { entry, file }
    }

    fn try_take_scoped(path: &Path, inherit_child: bool) -> Result<Option<Self>> {
        match check_holder(path) {
            HeldCheck::Free => {}
            HeldCheck::Held(_, _) => return Ok(None),
            HeldCheck::ContextLost(reason) => return Err(context_lost_error(path, reason)),
        }
        let file = lock_at(path)?;
        if !try_take(&file)? {
            return Ok(None);
        }
        Ok(Some(Self::register(file, path, inherit_child)?))
    }

    fn register(file: File, path: &Path, inherit_child: bool) -> Result<Self> {
        let entry = Arc::new(HeldLock {
            token: NEXT_TOKEN.fetch_add(1, Ordering::Relaxed),
            pid: std::process::id(),
            path: normalize(path),
            inherit_child,
        });
        let weak = Arc::downgrade(&entry);
        if CONTEXT
            .try_with(|ctx| ctx.borrow_mut().push_owned(weak))
            .is_err()
        {
            return Err(context_lost_error(path, "线程局部锁上下文已不可用"));
        }
        Ok(Self {
            entry: Some(entry),
            file: Some(file),
            _local: PhantomData,
        })
    }
}

fn normalize(path: &Path) -> PathBuf {
    let resolved: io::Result<PathBuf> = std::fs::canonicalize(path).or_else(|_| {
        let abs = std::path::absolute(path)?;
        let (Some(parent), Some(name)) = (abs.parent(), abs.file_name()) else {
            return Ok(abs);
        };
        match std::fs::canonicalize(parent) {
            Ok(dir) => Ok(dir.join(name)),
            Err(_) => Ok(abs),
        }
    });
    resolved.unwrap_or_else(|_| path.to_path_buf())
}

fn same_path(a: &Path, b: &Path) -> bool {
    if platform::NAMES_FOLD {
        a.to_string_lossy().to_lowercase() == b.to_string_lossy().to_lowercase()
    } else {
        a == b
    }
}

fn parse_live(raw: &str) -> std::result::Result<Vec<(u32, PathBuf)>, &'static str> {
    if raw.trim().is_empty() {
        return Ok(Vec::new());
    }
    let Value::Array(items) = serde_json::from_str::<Value>(raw)
        .map_err(|_| "环境变量 AIGIT_LOCKS 不是合法 JSON 数组")?
    else {
        return Err("环境变量 AIGIT_LOCKS 不是 JSON 数组");
    };
    let mut live = Vec::new();
    for item in items {
        let Some(pid_u64) = item.get("pid").and_then(Value::as_u64) else {
            return Err("环境变量 AIGIT_LOCKS 缺少合法的 pid");
        };
        let Ok(pid) = u32::try_from(pid_u64) else {
            return Err("环境变量 AIGIT_LOCKS 里的 pid 超出范围");
        };
        let Some(path) = item
            .get("path")
            .and_then(Value::as_str)
            .filter(|p| !p.is_empty())
        else {
            return Err("环境变量 AIGIT_LOCKS 缺少合法的 path");
        };
        if pid > 0 && platform::process_alive(pid) {
            live.push((pid, normalize(Path::new(path))));
        }
    }
    Ok(live)
}

fn inherited_live() -> std::result::Result<Vec<(u32, PathBuf)>, &'static str> {
    match std::env::var(ENV) {
        Ok(raw) => parse_live(&raw),
        Err(std::env::VarError::NotPresent) => Ok(Vec::new()),
        Err(std::env::VarError::NotUnicode(_)) => Err("环境变量 AIGIT_LOCKS 不是合法 UTF-8"),
    }
}

enum HeldCheck {
    Free,
    Held(u32, PathBuf),
    ContextLost(&'static str),
}

fn check_holder(path: &Path) -> HeldCheck {
    let want = normalize(path);
    match CONTEXT.try_with(|ctx| ctx.borrow_mut().find_path(&want)) {
        Ok(Ok(Some((pid, held_path)))) => return HeldCheck::Held(pid, held_path),
        Ok(Ok(None)) => {}
        Ok(Err(reason)) => return HeldCheck::ContextLost(reason),
        Err(_) => return HeldCheck::ContextLost("线程局部锁上下文已不可用"),
    }
    match inherited_live() {
        Ok(live) => match live.into_iter().find(|(_, p)| same_path(p, &want)) {
            Some((pid, held_path)) => HeldCheck::Held(pid, held_path),
            None => HeldCheck::Free,
        },
        Err(reason) => HeldCheck::ContextLost(reason),
    }
}

fn nested_error(path: &Path, pid: u32) -> Error {
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("lock");
    let text = format!(
        "嵌套调用撞上了调用方正拿着的锁 {name}（{}，由 PID {pid} 持有），继续等会自锁。不要在回调里同步调用需要这把锁的 aigit 命令；放到后台运行请去掉环境变量 {ENV}",
        path.display()
    );
    Error::new("nested", text).with(json!({
        "lock": name,
        "path": path.to_string_lossy(),
        "pid": pid,
    }))
}

fn context_lost_error(path: &Path, reason: &str) -> Error {
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("lock");
    let text = format!(
        "锁调用链上下文不可用（{reason}），无法确认 {name}（{}）是否被调用方持有，按嵌套调用拒绝；请清理环境变量 {ENV} 后重试",
        path.display()
    );
    Error::new("nested", text).with(json!({
        "lock": name,
        "path": path.to_string_lossy(),
        "pid": std::process::id(),
        "reason": reason,
    }))
}

/// Fail immediately with `nested` if `path` is currently held by the current
/// call chain or by a live ancestor process listed in `AIGIT_LOCKS` (or if the
/// lock context itself was lost/corrupted).
pub fn check_not_held(path: &Path) -> Result<()> {
    match check_holder(path) {
        HeldCheck::Free => Ok(()),
        HeldCheck::Held(pid, held_path) => Err(nested_error(&held_path, pid)),
        HeldCheck::ContextLost(reason) => Err(context_lost_error(path, reason)),
    }
}

/// Serialize all live locks inherited from `AIGIT_LOCKS` plus inheritable locks
/// currently held in this call chain for a child external command. Returns
/// `None` when no locks need to be exported.
pub fn export_env() -> Option<String> {
    export_for(None)
}

fn export_for(extra: Option<&HeldLock>) -> Option<String> {
    let mut entries: Vec<(u32, PathBuf)> = match inherited_live() {
        Ok(live) => live,
        Err(_) => return std::env::var(ENV).ok().filter(|s| !s.trim().is_empty()),
    };
    let mut push_unique = |pid: u32, path: &Path| {
        if !entries
            .iter()
            .any(|(existing_pid, existing)| *existing_pid == pid && same_path(existing, path))
        {
            entries.push((pid, path.to_path_buf()));
        }
    };
    let _ = CONTEXT.try_with(|ctx| {
        for held in ctx.borrow_mut().live_locks() {
            if held.inherit_child {
                push_unique(held.pid, &held.path);
            }
        }
    });
    if let Some(held) = extra {
        push_unique(held.pid, &held.path);
    }
    if entries.is_empty() {
        return None;
    }
    let array: Vec<Value> = entries
        .into_iter()
        .map(|(pid, p)| json!({"pid": pid, "path": p.to_string_lossy()}))
        .collect();
    serde_json::to_string(&array).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Barrier;

    fn temp_lock_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "aigit-locks-{tag}-{}-{}",
            std::process::id(),
            NEXT_TOKEN.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn guard_registers_exports_blocks_reentry_and_clears_on_drop() {
        let dir = temp_lock_dir("unit");
        let lock_path = dir.join("sample.lock");

        let guard = LockGuard::take(&lock_path).unwrap();
        let exported = export_env().expect("exported while held");
        let parsed = parse_live(&exported).unwrap();
        let norm = normalize(&lock_path);
        assert!(
            parsed
                .iter()
                .any(|(pid, p)| *pid == std::process::id() && same_path(p, &norm)),
            "missing held lock in {exported}"
        );

        let err = LockGuard::take(&lock_path).err().expect("re-entry");
        assert_eq!(err.code, "nested");
        assert!(err.message.contains("sample.lock"), "{}", err.message);
        assert!(
            err.message.contains(&std::process::id().to_string()),
            "{}",
            err.message
        );
        let timeout_err = LockGuard::take_timeout(&lock_path, Duration::from_secs(5))
            .err()
            .expect("same-chain take_timeout must fail fast");
        assert_eq!(timeout_err.code, "nested");
        assert!(LockGuard::try_take(&lock_path).unwrap().is_none());

        drop(guard);
        assert!(check_not_held(&lock_path).is_ok());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn private_locks_belong_to_one_callback_and_still_detect_reentry() {
        let dir = temp_lock_dir("private");
        let path = dir.join("first.lock");
        let a = LockGuard::try_take_private(&path).unwrap().unwrap();
        let b = LockGuard::try_take_private(&dir.join("second.lock"))
            .unwrap()
            .unwrap();
        assert_eq!(check_not_held(&path).unwrap_err().code, "nested");
        let contains = |env: Option<String>| {
            parse_live(&env.unwrap_or_default())
                .unwrap()
                .into_iter()
                .any(|(_, p)| same_path(&p, &normalize(&path)))
        };
        assert!(contains(a.child_env()));
        assert!(!contains(b.child_env()));
        assert!(!contains(export_env()));
        drop((a, b));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn sibling_take_timeout_waits_or_times_out_instead_of_nested() {
        let dir = temp_lock_dir("sibling-timeout");
        let lock_path = dir.join("shared.lock");
        let (held, release) = (Barrier::new(2), Barrier::new(2));
        std::thread::scope(|s| {
            let h1 = s.spawn(|| {
                let guard = LockGuard::take(&lock_path).unwrap();
                held.wait();
                release.wait();
                drop(guard);
            });
            let h2 = s.spawn(|| {
                held.wait();
                assert!(
                    LockGuard::take_timeout(&lock_path, Duration::from_millis(20))
                        .unwrap()
                        .is_none()
                );
                release.wait();
                let acquired = LockGuard::take_timeout(&lock_path, Duration::from_secs(2))
                    .unwrap()
                    .expect("must acquire after sibling releases");
                drop(acquired);
            });
            h1.join().unwrap();
            h2.join().unwrap();
        });
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn parse_live_filters_dead_pids_and_rejects_corrupt_context() {
        assert!(parse_live("").unwrap().is_empty());
        assert!(parse_live("   ").unwrap().is_empty());
        let raw = json!([
            {"pid": std::process::id(), "path": "/tmp/a.lock"},
            {"pid": 0, "path": "/tmp/zero.lock"},
            {"pid": 999_999_999u32, "path": "/tmp/dead.lock"},
        ])
        .to_string();
        let live = parse_live(&raw).unwrap();
        assert_eq!(live.len(), 1, "{live:?}");
        assert_eq!(live[0].0, std::process::id());
        for bad in ["not-json", "{}", "[{\"pid\":1}]", "[{\"path\":\"/tmp/x\"}]"] {
            assert!(parse_live(bad).is_err(), "must reject corrupt `{bad}`");
        }
    }
}
