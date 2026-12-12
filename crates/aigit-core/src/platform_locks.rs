//! Process- and cross-process exclusive lock tracking (`AIGIT_LOCKS`) to fail
//! fast with `nested` instead of deadlocking when an external program invoked
//! by aigit (`pre-land`, `followCommand`, `on-event`, `status`) calls back into
//! aigit and hits a lock held by its caller (`docs/core/main-branch.md`).
use crate::error::{Error, Result};
use crate::platform;
use serde_json::{Value, json};
use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{LazyLock, Mutex};
use std::time::Duration;

/// Environment variable listing exclusive lock files held by calling aigit
/// processes as a JSON array of `{"pid": <u32>, "path": "<path>"}`.
pub const ENV: &str = "AIGIT_LOCKS";

static NEXT_TOKEN: AtomicU64 = AtomicU64::new(1);
struct Held {
    token: u64,
    path: PathBuf,
    private: bool,
}

static HELD: LazyLock<Mutex<Vec<Held>>> = LazyLock::new(|| Mutex::new(Vec::new()));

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

/// RAII guard for an exclusive OS file lock that is registered in-process
/// while held so spawned external programs receive it in `AIGIT_LOCKS`.
pub struct LockGuard {
    _file: File,
    token: u64,
}

impl Drop for LockGuard {
    fn drop(&mut self) {
        let mut held = HELD.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(pos) = held.iter().position(|h| h.token == self.token) {
            held.swap_remove(pos);
        }
    }
}

impl LockGuard {
    /// Acquire an exclusive blocking lock on `path`. Fails immediately with
    /// `nested` if `path` is already held by a live ancestor (`AIGIT_LOCKS`)
    /// or by this process.
    pub fn take(path: &Path) -> Result<Self> {
        check_not_held(path)?;
        let file = lock_at(path)?;
        file.lock()?;
        Ok(Self::register(file, path, false))
    }

    /// Acquire an exclusive lock on `path`, blocking up to `timeout`. Fails
    /// immediately with `nested` if `path` is already held by a live ancestor
    /// or by this process; returns `Ok(None)` if `timeout` elapsed.
    pub(crate) fn take_timeout(path: &Path, timeout: Duration) -> Result<Option<Self>> {
        check_not_held(path)?;
        let file = lock_at(path)?;
        let Some(file) = platform::lock_timeout(file, timeout)? else {
            return Ok(None);
        };
        Ok(Some(Self::register(file, path, false)))
    }

    /// Try to acquire an exclusive lock on `path` without blocking. Returns
    /// `Ok(None)` if already held; registers in `HELD` on success.
    pub fn try_take(path: &Path) -> Result<Option<Self>> {
        Self::try_take_scoped(path, false)
    }

    /// Keep this lock visible for re-entry checks, but export it to just
    /// the child explicitly chosen by the holder. Parallel callbacks must
    /// never transiently inherit a sibling's lock.
    pub fn try_take_private(path: &Path) -> Result<Option<Self>> {
        Self::try_take_scoped(path, true)
    }

    pub fn child_env(&self) -> Option<String> {
        export_for(Some(self.token))
    }

    fn try_take_scoped(path: &Path, private: bool) -> Result<Option<Self>> {
        if find_holder(path).is_some() {
            return Ok(None);
        }
        let file = lock_at(path)?;
        if !try_take(&file)? {
            return Ok(None);
        }
        Ok(Some(Self::register(file, path, private)))
    }

    /// Remove this lock from the in-process `AIGIT_LOCKS` export table while
    /// keeping the OS file lock held (used by `aigit queue run` after leaving
    /// its `pre-land` check loop so `followCommand` during `spread` can wait).
    pub fn unexport(&mut self) {
        let mut held = HELD.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(pos) = held.iter().position(|h| h.token == self.token) {
            held.swap_remove(pos);
        }
    }

    /// Re-register this still-held lock in `AIGIT_LOCKS` (no-op if already present).
    pub fn reexport(&mut self, path: &Path) {
        let norm = normalize(path);
        let mut held = HELD.lock().unwrap_or_else(|e| e.into_inner());
        if !held.iter().any(|h| h.token == self.token) {
            held.push(Held {
                token: self.token,
                path: norm,
                private: false,
            });
        }
    }

    fn register(file: File, path: &Path, private: bool) -> Self {
        let token = NEXT_TOKEN.fetch_add(1, Ordering::Relaxed);
        let norm = normalize(path);
        HELD.lock().unwrap_or_else(|e| e.into_inner()).push(Held {
            token,
            path: norm,
            private,
        });
        Self { _file: file, token }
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

fn parse_live(raw: &str) -> Vec<(u32, PathBuf)> {
    let Ok(Value::Array(items)) = serde_json::from_str::<Value>(raw) else {
        return Vec::new();
    };
    items
        .into_iter()
        .filter_map(|item| {
            let pid = u32::try_from(item.get("pid")?.as_u64()?).ok()?;
            let path = item.get("path")?.as_str()?;
            (pid > 0 && platform::process_alive(pid)).then(|| (pid, normalize(Path::new(path))))
        })
        .collect()
}

fn inherited_live() -> Vec<(u32, PathBuf)> {
    let Ok(raw) = std::env::var(ENV) else {
        return Vec::new();
    };
    parse_live(&raw)
}

fn find_holder(path: &Path) -> Option<(u32, PathBuf)> {
    let want = normalize(path);
    {
        let held = HELD.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(h) = held.iter().find(|h| same_path(&h.path, &want)) {
            return Some((std::process::id(), h.path.clone()));
        }
    }
    inherited_live()
        .into_iter()
        .find(|(_, p)| same_path(p, &want))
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

/// Fail immediately with `nested` if `path` is currently held by this process
/// or by a live ancestor process listed in `AIGIT_LOCKS`.
pub fn check_not_held(path: &Path) -> Result<()> {
    if let Some((pid, held_path)) = find_holder(path) {
        return Err(nested_error(&held_path, pid));
    }
    Ok(())
}

/// Serialize all live locks (inherited from `AIGIT_LOCKS` plus currently held
/// by this process) for `AIGIT_LOCKS` in a child external command. Returns
/// `None` when no locks are held.
pub fn export_env() -> Option<String> {
    export_for(None)
}

fn export_for(token: Option<u64>) -> Option<String> {
    let mut entries: Vec<(u32, PathBuf)> = inherited_live();
    let me = std::process::id();
    let held = HELD.lock().unwrap_or_else(|e| e.into_inner());
    for h in held.iter().filter(|h| !h.private || token == Some(h.token)) {
        let p = &h.path;
        if !entries
            .iter()
            .any(|(pid, existing)| *pid == me && same_path(existing, p))
        {
            entries.push((me, p.clone()));
        }
    }
    drop(held);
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

    #[test]
    fn guard_registers_exports_blocks_reentry_and_clears_on_drop() {
        let dir = std::env::temp_dir().join(format!(
            "aigit-locks-unit-{}-{}",
            std::process::id(),
            NEXT_TOKEN.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let lock_path = dir.join("sample.lock");

        let guard = LockGuard::take(&lock_path).unwrap();
        let exported = export_env().expect("exported while held");
        let parsed = parse_live(&exported);
        let norm = normalize(&lock_path);
        assert!(
            parsed
                .iter()
                .any(|(pid, p)| *pid == std::process::id() && same_path(p, &norm)),
            "missing held lock in {exported}"
        );

        let err = LockGuard::take(&lock_path)
            .err()
            .expect("re-entering same lock must fail fast");
        assert_eq!(err.code, "nested");
        assert!(err.message.contains("sample.lock"), "{}", err.message);
        assert!(
            err.message.contains(&std::process::id().to_string()),
            "{}",
            err.message
        );
        assert!(LockGuard::try_take(&lock_path).unwrap().is_none());

        drop(guard);
        assert!(check_not_held(&lock_path).is_ok());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn private_locks_belong_to_one_callback_and_still_detect_reentry() {
        let dir = std::env::temp_dir().join(format!("aigit-private-locks-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("first.lock");
        let a = LockGuard::try_take_private(&path).unwrap().unwrap();
        let b = LockGuard::try_take_private(&dir.join("second.lock"))
            .unwrap()
            .unwrap();
        assert_eq!(check_not_held(&path).unwrap_err().code, "nested");
        let contains = |env: Option<String>| {
            parse_live(&env.unwrap_or_default())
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
    fn parse_live_filters_dead_pids_and_keeps_live_pid() {
        let raw = json!([
            {"pid": std::process::id(), "path": "/tmp/a.lock"},
            {"pid": 0, "path": "/tmp/zero.lock"},
            {"pid": 999_999_999u32, "path": "/tmp/dead.lock"},
        ])
        .to_string();
        let live = parse_live(&raw);
        assert_eq!(live.len(), 1, "{live:?}");
        assert_eq!(live[0].0, std::process::id());
    }
}
