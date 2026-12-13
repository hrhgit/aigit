//! Transient dependencies. Probe only after releasing the directory lock.
use crate::center::Center;
use aigit_core::platform;
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum BusyLock {
    /// OS flock file (`aigit-work.lock`, `branch.lock`): free when `try_take` succeeds.
    Flock(PathBuf),
    /// Git dot-lock file (`index.lock`, `<ref>.lock`, `packed-refs.lock`): free when absent.
    DotLock(PathBuf),
    /// Lock had already vanished by the time the failure returned; re-check once.
    AlreadyFreed,
}

impl BusyLock {
    pub(super) fn is_free(&self) -> bool {
        match self {
            BusyLock::Flock(path) => match std::fs::File::options().write(true).open(path) {
                Ok(f) => matches!(platform::try_take(&f), Ok(true)),
                Err(e) => e.kind() == std::io::ErrorKind::NotFound,
            },
            BusyLock::DotLock(path) => !path.exists(),
            BusyLock::AlreadyFreed => true,
        }
    }

    pub(super) fn encode(&self) -> std::io::Result<Vec<u8>> {
        let (kind, path) = match self {
            Self::Flock(path) => (b'f', path),
            Self::DotLock(path) => (b'd', path),
            Self::AlreadyFreed => return Ok(Vec::new()),
        };
        let mut data = vec![kind];
        data.extend(platform::path_bytes(path.as_os_str())?);
        Ok(data)
    }

    pub(super) fn decode(bytes: &[u8]) -> Option<Self> {
        let Some((kind, path)) = bytes.split_first() else {
            return Some(Self::AlreadyFreed);
        };
        let path = PathBuf::from(platform::os_str_from_bytes(path)?);
        match kind {
            b'f' => Some(Self::Flock(path)),
            b'd' => Some(Self::DotLock(path)),
            _ => None,
        }
    }

    pub(crate) fn detect(center: &Center, gitdir: &Path, branch: Option<&str>) -> BusyLock {
        let branch_lock = center.lock_path("branch.lock");
        if platform::lock_at(&branch_lock)
            .is_ok_and(|f| matches!(platform::try_take(&f), Ok(false)))
        {
            return BusyLock::Flock(branch_lock);
        }
        let idx = gitdir.join("index.lock");
        if idx.exists() {
            return BusyLock::DotLock(idx);
        }
        if let Some(b) = branch {
            let rlock = center.git.common.join(format!("{b}.lock"));
            if rlock.exists() {
                return BusyLock::DotLock(rlock);
            }
        } else {
            let hlock = gitdir.join("HEAD.lock");
            if hlock.exists() {
                return BusyLock::DotLock(hlock);
            }
        }
        let packed = center.git.common.join("packed-refs.lock");
        if packed.exists() {
            return BusyLock::DotLock(packed);
        }
        BusyLock::AlreadyFreed
    }
}

#[cfg(test)]
mod tests {
    use super::BusyLock;
    use aigit_core::platform::LockGuard;
    use std::fs;

    #[test]
    fn busy_lock_probes_flock_dotlock_and_already_freed() {
        let dir = std::env::temp_dir().join(format!("aigit-test-busy-lock-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let flock_path = dir.join("work.lock");
        let guard = LockGuard::try_take(&flock_path).unwrap().unwrap();
        let flock = BusyLock::Flock(flock_path);
        assert!(!flock.is_free());
        drop(guard);
        assert!(flock.is_free());

        let dot_path = dir.join("index.lock");
        fs::write(&dot_path, "").unwrap();
        let dot = BusyLock::DotLock(dot_path.clone());
        assert!(!dot.is_free());
        fs::remove_file(&dot_path).unwrap();
        assert!(dot.is_free());

        assert!(BusyLock::AlreadyFreed.is_free());
        let _ = fs::remove_dir_all(&dir);
    }
}
