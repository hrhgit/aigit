//! Only the running command owns this hold. An uncatchable kill stops renewal.

use crate::Result;
use aigit_plugin_kit::{aigit, git, platform, util};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

const LEASE_SECS: u64 = 15;
const RENEW_AFTER: Duration = Duration::from_secs(LEASE_SECS / 3);
const RETRY_AFTER: Duration = Duration::from_secs(1);
/// `aigit hold` counts whole seconds, so a lease can be up to one second short.
const PROTECTED_FOR: Duration = Duration::from_secs(LEASE_SECS - 1);

/// When the directory was last known to be held, and whether that ever ran out.
struct Lease {
    held_at: Instant,
    failed_at: Option<Instant>,
    lapsed: bool,
}

impl Lease {
    fn new(at: Instant) -> Self {
        Self {
            held_at: at,
            failed_at: None,
            lapsed: false,
        }
    }

    fn due(&self, now: Instant) -> bool {
        match self.failed_at {
            Some(at) => now.duration_since(at) >= RETRY_AFTER,
            None => now.duration_since(self.held_at) >= RENEW_AFTER,
        }
    }

    /// The next hold, or the end of the command, came at `now`.
    fn check(&mut self, now: Instant) {
        self.lapsed |= now.duration_since(self.held_at) > PROTECTED_FOR;
    }

    /// `asked` precedes the request, so the lease lasts at least as long as we assume.
    fn renewed(&mut self, asked: Instant, done: Instant) {
        self.check(done);
        self.held_at = asked;
        self.failed_at = None;
    }
}

pub(super) struct ExecHold {
    root: PathBuf,
    key: String,
    lease: Lease,
}

impl ExecHold {
    pub(super) fn acquire(dir: &Path, scratch: &Path) -> Result<Option<Self>> {
        let Ok(dirs) = git::discover_dirs(dir, false) else {
            return Ok(None);
        };
        // init already aligns the primary checkout before it has a directory id.
        if dirs.initialized_data_dir().is_none()
            || (dirs.git_dir != dirs.common_dir && !dirs.git_dir.join("aigit-dir-id").is_file())
            || platform::resolve_program(Path::new(&aigit::exe())).is_none()
        {
            return Ok(None);
        }
        let Some(root) = dirs.worktree else {
            return Ok(None);
        };
        // Each invocation already has a unique scratch directory, including nested execs.
        let key = aigit::exec_hold_key(util::fnv1a64(scratch.as_os_str().as_encoded_bytes()));
        let lease = Lease::new(Instant::now());
        aigit::hold(&root, &key, Some(LEASE_SECS))?;
        Ok(Some(Self { root, key, lease }))
    }

    /// The command keeps running if this fails: a missed renewal is no fault of
    /// its own, and the lease usually outlasts the retries.
    pub(super) fn renew_if_due(&mut self) {
        let asked = Instant::now();
        if !self.lease.due(asked) {
            return;
        }
        match aigit::hold(&self.root, &self.key, Some(LEASE_SECS)) {
            Ok(_) => self.lease.renewed(asked, Instant::now()),
            Err(error) => {
                if self.lease.failed_at.replace(Instant::now()).is_none() {
                    aigit_plugin_kit::warn!(
                        code = error.code,
                        "aigit-test: 目录占位没续上，命令照常跑，会接着重试：{}",
                        error.message
                    );
                }
            }
        }
    }
}

impl Drop for ExecHold {
    fn drop(&mut self) {
        self.lease.check(Instant::now());
        if self.lease.lapsed {
            aigit_plugin_kit::warn!(
                code = "hold_lapsed",
                "aigit-test: 运行期间目录占位断过，主干的新内容可能已并进 {}。结果可疑就重跑一次",
                self.root.display()
            );
        }
        if let Err(error) = aigit::hold(&self.root, &self.key, None) {
            aigit_plugin_kit::warn!(
                code = error.code,
                "aigit-test: 没能放开目录占位：{}",
                error.message
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failed_renewals_retry_soon_and_only_a_real_gap_counts() {
        let start = Instant::now();
        let at = |secs| start + Duration::from_secs(secs);
        let mut lease = Lease::new(start);
        assert!(!lease.due(at(4)));
        assert!(lease.due(at(5)));
        lease.failed_at = Some(at(5));
        assert!(!lease.due(at(5)));
        assert!(lease.due(at(6)));
        lease.renewed(at(13), at(14));
        assert!(!lease.lapsed);
        assert!(!lease.due(at(17)));
        lease.check(at(27));
        assert!(!lease.lapsed);
        // Holding again afterwards does not undo the time without one.
        lease.renewed(at(28), at(28));
        lease.check(at(29));
        assert!(lease.lapsed);
    }
}
