//! Per-subscriber locking, safe identity encoding, isolated scratch naming,
//! and shared/exclusive upgrade coordination on `event.lock`.
use super::{KEY, POINT};
use crate::center::Center;
use crate::plugin::exec;
use aigit_core::Git;
use aigit_core::error::Result;
use aigit_core::platform::{self, LockGuard};
use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Whole-center event lock: held shared (`LOCK_SH`) by new per-subscriber
/// `plugin run` processes so they run concurrently, while pre-upgrade
/// `plugin run` and `aigit init --upgrade` hold it exclusively (`LOCK_EX`).
const LEGACY_LOCK: &str = "event.lock";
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

/// Shared lock on `<data_dir>/event.lock` held by new `plugin run` processes
/// (and brief filtered-cursor updates) so concurrent new deliveries never block
/// one another while remaining strictly mutually exclusive with pre-upgrade
/// `plugin run` processes and `aigit init --upgrade` (which take `event.lock`
/// exclusively). Not exported into `AIGIT_LOCKS` because shared locks do not
/// self-deadlock across new `plugin run` calls.
pub(super) struct SharedEventLock {
    _file: File,
}

impl SharedEventLock {
    pub(super) fn try_take(data_dir: &Path) -> Result<Option<Self>> {
        let path = data_dir.join(LEGACY_LOCK);
        if platform::check_not_held(&path).is_err() {
            return Ok(None);
        }
        let file = File::options()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(&path)?;
        match file.try_lock_shared() {
            Ok(()) => Ok(Some(Self { _file: file })),
            Err(std::fs::TryLockError::WouldBlock) => Ok(None),
            Err(std::fs::TryLockError::Error(e)) => Err(e.into()),
        }
    }
}

/// Only this subscriber's callback inherits this exclusive lock.
pub(super) struct SubscriberLock(LockGuard);

impl SubscriberLock {
    pub(super) fn try_take(data_dir: &Path, name: &str) -> Result<Option<Self>> {
        fs::create_dir_all(data_dir.join(LOCKS_DIR))?;
        Ok(LockGuard::try_take_private(&lock_path(data_dir, name))?.map(Self))
    }

    pub(super) fn child_env(&self) -> Option<String> {
        self.0.child_env()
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

/// Whether `<data_dir>/event.lock` exists and is held exclusively (e.g. by a
/// pre-upgrade `plugin run` or `aigit init --upgrade`), without creating files.
/// Returns `false` when other new `plugin run` processes only hold shared locks.
pub(super) fn legacy_exclusive_busy(data_dir: &Path) -> bool {
    exclusive_locked(&data_dir.join(LEGACY_LOCK))
}

/// Fast pre-`prepare()` busy check for `aigit plugin run`: returns `true` when
/// legacy `event.lock` is held exclusively or when every configured `on-event`
/// subscriber is already being delivered by another process.
pub(crate) fn run_busy_before_prepare(dir: &Path) -> bool {
    let Ok(common) = Center::common_dir(dir) else {
        return false;
    };
    if !crate::center::is_initialized(&common) {
        return false;
    }
    let data = common.join("aigit");
    if legacy_exclusive_busy(&data) {
        return true;
    }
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
    let Ok(Some(_shared)) = SharedEventLock::try_take(data_dir) else {
        return;
    };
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
    fn shared_event_lock_allows_concurrent_new_runs_and_excludes_legacy_exclusive() {
        let dir = std::env::temp_dir().join(format!(
            "aigit-shared-evlock-{}-{}",
            std::process::id(),
            platform::now()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        // Missing file is not busy and not created by probe.
        assert!(!legacy_exclusive_busy(&dir));
        assert!(!dir.join(LEGACY_LOCK).exists());

        // Two shared locks succeed concurrently, while exclusive lock is blocked.
        let s1 = SharedEventLock::try_take(&dir).unwrap().expect("shared 1");
        let s2 = SharedEventLock::try_take(&dir).unwrap().expect("shared 2");
        assert!(!legacy_exclusive_busy(&dir));
        let probe_ex = File::options()
            .read(true)
            .write(true)
            .open(dir.join(LEGACY_LOCK))
            .unwrap();
        assert!(probe_ex.try_lock().is_err(), "shared must block exclusive");
        drop((s1, s2));

        // Exclusive lock blocks shared lock and flips `legacy_exclusive_busy`.
        probe_ex.lock().unwrap();
        assert!(legacy_exclusive_busy(&dir));
        assert!(SharedEventLock::try_take(&dir).unwrap().is_none());
        drop(probe_ex);

        let _ = fs::remove_dir_all(&dir);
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
        drop(holder);
        assert!(!is_busy(&dir, "watch"));

        let _ = fs::remove_dir_all(&dir);
    }
}
