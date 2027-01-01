//! Single hold mechanism on a work directory (`aigit-hold/<key>`):
//! "someone is at work here, do not bring main in automatically" (W19).
//!
//! A hold file under `<gitdir>/aigit-hold/<key>` carries either:
//! - an expiration timestamp in Unix seconds (`<secs>`), or
//! - a process id (`pid:<pid>`), valid while that process is alive (used by
//!   `aigit land` while waiting for its landing, replacing `aigit-wait.lock`).
//!
//! Dotfiles (`.…`) are atomic-write temp files, never holds; stale dotfiles
//! older than 60s are cleaned up by `current()`.
//!
//! `aigit hold` operates purely on the local worktree's `<gitdir>/aigit-hold/`
//! without opening the center (`Center`).
use super::{LOCK, WorkDir};
use aigit_core::error::{Result, err};
use aigit_core::platform::{self, LockGuard, now};
use aigit_core::{Git, names};
use serde_json::{Value, json};
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

const DIR: &str = "aigit-hold";
/// How long a hold lasts when the holder does not say.
pub const DEFAULT_SECS: u64 = 600;
/// Stale atomic-write temp files older than this are removed by `current()`.
const TEMP_MAX_AGE: Duration = Duration::from_secs(60);

static PID_HOLD_SEQ: AtomicU64 = AtomicU64::new(0);

/// What `aigit hold` asks for.
pub struct Ask<'a> {
    pub key: Option<&'a str>,
    /// Explicit `--for <secs>`; `None` means default (when acquiring) or list.
    pub secs: Option<u64>,
    pub release: bool,
    pub list: bool,
}

/// One live hold entry parsed from `<gitdir>/aigit-hold/<key>`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct HoldEntry {
    pub key: String,
    pub until: Option<i64>,
    pub pid: Option<u32>,
}

/// RAII guard for a process-bound hold (`pid:<pid>`), removed on drop.
pub(crate) struct PidHoldGuard {
    path: PathBuf,
}

impl Drop for PidHoldGuard {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

fn write_hold_atomic(gitdir: &Path, key: &str, body: &str) -> Result<PathBuf> {
    let dir = gitdir.join(DIR);
    // A command waiting for the worktree lock must never recreate a removed gitdir.
    if let Err(e) = fs::create_dir(&dir)
        && e.kind() != ErrorKind::AlreadyExists
    {
        return Err(e.into());
    }
    let seq = PID_HOLD_SEQ.fetch_add(1, Ordering::Relaxed);
    let part = dir.join(format!(".{key}.{}.{seq}", std::process::id()));
    let file = dir.join(key);
    fs::write(&part, body)?;
    fs::rename(&part, &file)?;
    Ok(file)
}

/// Acquire a process-bound hold (`pid:<self_pid>`) while the caller already
/// holds `aigit-work.lock`. Removed automatically when the guard is dropped.
pub(crate) fn acquire_pid_hold(gitdir: &Path, prefix: &str) -> Result<PidHoldGuard> {
    let pid = std::process::id();
    let seq = PID_HOLD_SEQ.fetch_add(1, Ordering::Relaxed);
    let key = format!("{prefix}-{pid}-{seq}");
    let path = write_hold_atomic(gitdir, &key, &format!("pid:{pid}"))?;
    Ok(PidHoldGuard { path })
}

/// Remove hold `key` when the caller already holds `aigit-work.lock`
/// (used by `aigit publish --release-hold <key>`).
pub(crate) fn release_locked(gitdir: &Path, key: &str) -> Result<()> {
    names::check_plain("占位键", key)?;
    let file = gitdir.join(DIR).join(key);
    match fs::remove_file(&file) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e.into()),
    }
}

/// Active holds on `gitdir` (time-based holds not yet expired and PID holds
/// whose process is still alive). Expired/dead holds and stale `.` temp files
/// older than 60s are removed.
pub(crate) fn current(gitdir: &Path) -> Vec<HoldEntry> {
    let Ok(list) = fs::read_dir(gitdir.join(DIR)) else {
        return vec![];
    };
    let now = now();
    let mut found = vec![];
    let mut expired = Vec::new();
    for entry in list.flatten() {
        let key = entry.file_name().to_string_lossy().into_owned();
        let path = entry.path();
        if key.starts_with('.') {
            if let Ok(meta) = fs::metadata(&path)
                && let Ok(modified) = meta.modified()
                && modified.elapsed().is_ok_and(|age| age > TEMP_MAX_AGE)
            {
                let _ = fs::remove_file(&path);
            }
            continue;
        }
        let Ok(raw) = fs::read_to_string(&path) else {
            continue;
        };
        let trimmed = raw.trim();
        if let Some(pid_text) = trimmed.strip_prefix("pid:")
            && let Ok(pid) = pid_text.parse::<u32>()
        {
            if platform::process_alive(pid) {
                found.push(HoldEntry {
                    key,
                    until: None,
                    pid: Some(pid),
                });
            } else {
                expired.push((path, raw));
            }
        } else if let Ok(until) = trimmed.parse::<i64>()
            && until > now
        {
            found.push(HoldEntry {
                key,
                until: Some(until),
                pid: None,
            });
        } else {
            expired.push((path, raw));
        }
    }
    // A reader may have observed an expired key immediately before its renewal.
    // Never wait here: callers include worktree writers and cleanup holding LOCK.
    if !expired.is_empty() {
        platform::test_pause("hold_before_cleanup");
        if let Ok(Some(_lock)) = LockGuard::try_take(&gitdir.join(LOCK)) {
            for (path, old) in expired {
                if fs::read_to_string(&path).is_ok_and(|current| current == old) {
                    let _ = fs::remove_file(path);
                }
            }
        }
    }
    found.sort_by(|a, b| a.key.cmp(&b.key));
    found
}

/// Whether someone currently holds `gitdir`.
pub(crate) fn held(gitdir: &Path) -> bool {
    !current(gitdir).is_empty()
}

/// `aigit hold`: operate purely on the local work directory's `aigit-hold/`
/// without opening the center (`Center`).
/// - No key (or `--list`): list current holds without writing anything.
/// - `<key>`: acquire for `--for <secs>` (default 600s).
/// - `--release <key>`: release `<key>`.
pub fn hold(start: &Path, ask: &Ask) -> Result<Value> {
    let listing = ask.list || (ask.key.is_none() && !ask.release && ask.secs.is_none());
    let key = if listing {
        None
    } else {
        let Some(k) = ask.key else {
            let msg = if ask.release {
                "放开占位要写清键名：aigit hold --release <键>"
            } else {
                "占着目录要写清键名：aigit hold <键> [--for 秒]"
            };
            return err("usage", msg);
        };
        names::check_plain("占位键", k)?;
        Some(k)
    };

    let (root, gitdir) = WorkDir::find_at(&Git::around(start), start)?;
    if let Some(key) = key {
        let original = platform::file_identity(&gitdir);
        platform::test_pause("hold_before_lock");
        let _lock = LockGuard::take(&gitdir.join(LOCK))?;
        // A prune may have won the lock and removed this worktree while we waited.
        if original.is_none() || platform::file_identity(&gitdir) != original {
            return err(
                "not_a_workdir",
                format!("{} 的工作目录已被移除或替换", root.display()),
            );
        }
        if ask.release {
            release_locked(&gitdir, key)?;
        } else {
            let secs = ask.secs.unwrap_or(DEFAULT_SECS);
            let until = now().saturating_add(i64::try_from(secs).unwrap_or(i64::MAX));
            write_hold_atomic(&gitdir, key, &until.to_string())?;
        }
    }
    let now = now();
    let holds: Vec<Value> = current(&gitdir)
        .into_iter()
        .map(|h| match (h.until, h.pid) {
            (Some(until), None) => json!({"key": h.key, "until": until, "left": until - now}),
            (None, Some(pid)) => {
                json!({"key": h.key, "pid": pid, "until": Value::Null, "left": Value::Null})
            }
            _ => json!({"key": h.key, "until": h.until, "pid": h.pid}),
        })
        .collect();
    Ok(json!({
        "dir": root.to_string_lossy(),
        "held": !holds.is_empty(),
        "holds": holds,
    }))
}

pub fn text(r: &Value) -> String {
    let holds = r["holds"].as_array().cloned().unwrap_or_default();
    if holds.is_empty() {
        return "没有人占着这个目录：主干的新内容会照常自动并进来".to_string();
    }
    let said: Vec<String> = holds
        .iter()
        .map(|h| {
            let key = h["key"].as_str().unwrap_or("");
            if let Some(pid) = h["pid"].as_u64() {
                format!("{key}（进程 {pid}）")
            } else {
                format!("{key}（还有 {} 秒）", h["left"])
            }
        })
        .collect();
    format!(
        "这个目录被占着，主干的新内容先不自动并进来：{}",
        said.join("、")
    )
}
