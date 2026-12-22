//! Per-subscriber locking, safe identity encoding and isolated scratch naming.
use super::{KEY, POINT};
use crate::center::Center;
use crate::plugin::exec;
use aigit_core::Git;
use aigit_core::error::Result;
use aigit_core::platform::{self, LockGuard, LockTransfer};
use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::time::Duration;

const LOCKS_DIR: &str = "event-locks";

fn fnv1a_128(bytes: &[u8]) -> u128 {
    const OFFSET: u128 = 0x6c62_272e_07bb_0142_62b8_2175_6295_c58d;
    const PRIME: u128 = 0x0000_0000_0100_0000_0000_0000_0000_013b;
    let mut hash = OFFSET;
    for &b in bytes {
        hash ^= u128::from(b);
        hash = hash.wrapping_mul(PRIME);
    }
    hash
}

fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

fn safe_hint(name: &str) -> String {
    name.chars()
        .filter(char::is_ascii_alphanumeric)
        .take(16)
        .map(|c| c.to_ascii_lowercase())
        .collect()
}

/// Stable, filesystem-safe, case-folding-safe, prefix-free token for an
/// `on-event` subscriber (`""` for `hooks/on-event`, else plugin name).
fn subscriber_token(name: &str) -> String {
    if name.is_empty() {
        return "hook".to_string();
    }
    let hint = safe_hint(name);
    if name.len() <= 24 {
        format!("p-{hint}-{}", hex_encode(name.as_bytes()))
    } else {
        format!("h-{hint}-{:032x}", fnv1a_128(name.as_bytes()))
    }
}

/// Exclusive lock file path for one `on-event` subscriber under `<data_dir>/event-locks/`.
fn lock_path(data_dir: &Path, name: &str) -> PathBuf {
    data_dir
        .join(LOCKS_DIR)
        .join(format!("{}.event.lock", subscriber_token(name)))
}

/// Scratch filename prefix in `<data_dir>/tmp/` unique to one subscriber.
pub(super) fn scratch_prefix(name: &str) -> String {
    format!("event-{}-", subscriber_token(name))
}

/// Scratch base name for the current process's delivery to one subscriber.
pub(super) fn scratch_name(name: &str) -> String {
    format!("{}{}", scratch_prefix(name), std::process::id())
}

/// Only this subscriber's callback inherits this exclusive lock.
pub(super) struct SubscriberLock(LockGuard);

/// Detached subscriber lock transferred across a thread boundary.
pub(super) struct DetachedSubscriberLock(LockTransfer);

impl SubscriberLock {
    pub(super) fn try_take(data_dir: &Path, name: &str) -> Result<Option<Self>> {
        fs::create_dir_all(data_dir.join(LOCKS_DIR))?;
        Ok(LockGuard::try_take_private(&lock_path(data_dir, name))?.map(Self))
    }

    pub(super) fn child_env(&self) -> Option<String> {
        self.0.child_env()
    }

    pub(super) fn detach(self) -> DetachedSubscriberLock {
        DetachedSubscriberLock(self.0.detach())
    }
}

impl DetachedSubscriberLock {
    pub(super) fn attach(self) -> SubscriberLock {
        SubscriberLock(self.0.attach())
    }
}

/// Whether `path` exists and is held exclusively (by this process, a live
/// ancestor in `AIGIT_LOCKS`, or another process), without creating the file.
/// Probes with a shared lock so concurrent probes never report each other as busy.
fn exclusive_locked(path: &Path) -> bool {
    if platform::check_not_held(path).is_err() {
        return true;
    }
    let file = File::options()
        .read(true)
        .open(path)
        .or_else(|_| File::options().write(true).open(path));
    let Ok(file) = file else {
        return false;
    };
    matches!(
        file.try_lock_shared(),
        Err(std::fs::TryLockError::WouldBlock)
    )
}

/// Whether `name`'s per-subscriber lock is currently held (without creating files).
pub(super) fn is_busy(data_dir: &Path, name: &str) -> bool {
    exclusive_locked(&lock_path(data_dir, name))
}

/// Skip `prepare()` only when all configured subscribers are already busy.
pub(crate) fn run_busy_before_prepare(dir: &Path) -> bool {
    let Ok(common) = Center::common_dir(dir) else {
        return false;
    };
    if !crate::center::is_initialized(&common) {
        return false;
    }
    let data = common.join("aigit");
    let git = Git::new(&common);
    let Ok(names) = exec::names_at(&data, &git, POINT, KEY) else {
        return false;
    };
    !names.is_empty() && names.iter().all(|name| is_busy(&data, name))
}

/// Sweep orphaned scratch files for a removed subscriber when its lock is idle.
pub(in crate::plugin) fn cleanup_removed_scratch(data_dir: &Path, name: &str) {
    let prefix = scratch_prefix(name);
    let has_any = fs::read_dir(data_dir.join("tmp"))
        .ok()
        .into_iter()
        .flatten()
        .flatten()
        .any(|e| e.file_name().to_string_lossy().starts_with(&prefix));
    if !has_any {
        return;
    }
    if let Ok(Some(_lock)) = SubscriberLock::try_take(data_dir, name) {
        exec::sweep(data_dir, &prefix, Duration::ZERO);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn subscriber_tokens_are_distinct_safe_and_prefix_free() {
        let long_a = "plugin-with-a-very-long-name-exceeding-24-bytes-alpha";
        let long_b = "plugin-with-a-very-long-name-exceeding-24-bytes-beta";
        let samples = [
            "", "hook", "watch", "Watch", "a", "a-b", "a_b", "a.b", "../evil", "sub/dir", "---",
            long_a, long_b,
        ];
        let tokens: Vec<String> = samples.iter().map(|s| subscriber_token(s)).collect();
        for tok in &tokens {
            assert!(
                tok.chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-'),
                "unsafe token chars: {tok}"
            );
            assert!(tok.len() <= 68, "token too long: {tok}");
        }
        for i in 0..samples.len() {
            for j in 0..samples.len() {
                if i == j {
                    continue;
                }
                assert_ne!(
                    tokens[i], tokens[j],
                    "{:?} and {:?} collided",
                    samples[i], samples[j]
                );
                let pi = scratch_prefix(samples[i]);
                let pj = scratch_prefix(samples[j]);
                assert!(
                    !pi.starts_with(&pj),
                    "scratch prefix {pj:?} is a prefix of {pi:?}"
                );
            }
        }
    }

    #[test]
    fn independent_subscribers_only_exclude_their_own_reentry() {
        let dir = std::env::temp_dir().join(format!(
            "aigit-sub-locks-{}-{}",
            std::process::id(),
            platform::now()
        ));
        let watch = SubscriberLock::try_take(&dir, "watch").unwrap().unwrap();
        let hook = SubscriberLock::try_take(&dir, "").unwrap().unwrap();
        assert!(SubscriberLock::try_take(&dir, "watch").unwrap().is_none());
        assert!(!dir.join("event.lock").exists());
        drop(watch);
        assert!(!is_busy(&dir, "watch"));
        assert!(is_busy(&dir, ""));
        drop(hook);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn is_busy_uses_shared_probe_so_concurrent_probes_never_false_busy() {
        let dir = std::env::temp_dir().join(format!(
            "aigit-sub-probe-{}-{}",
            std::process::id(),
            platform::now()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join(LOCKS_DIR)).unwrap();
        let path = lock_path(&dir, "watch");

        // Missing file is idle and never created by probe.
        assert!(!is_busy(&dir, "watch"));
        assert!(!path.exists());

        // A concurrent shared probe must NOT cause a false busy.
        let shared_probe = File::options()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(&path)
            .unwrap();
        shared_probe.lock_shared().unwrap();
        assert!(
            !is_busy(&dir, "watch"),
            "concurrent shared probe must not falsely report subscriber busy"
        );
        drop(shared_probe);

        // An exclusive subscriber lock holder MUST report busy.
        let holder = File::options().read(true).write(true).open(&path).unwrap();
        holder.lock().unwrap();
        assert!(is_busy(&dir, "watch"));
        holder.unlock().unwrap();
        drop(holder);
        assert!(!is_busy(&dir, "watch"));

        let _ = fs::remove_dir_all(&dir);
    }
}
