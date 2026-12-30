//! Only the running command owns this hold. An uncatchable kill stops renewal.

use crate::Result;
use aigit_plugin_kit::{aigit, git, platform, util};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

const LEASE_SECS: u64 = 15;
const RENEW_AFTER: Duration = Duration::from_secs(LEASE_SECS / 3);

pub(super) struct ExecHold {
    root: PathBuf,
    key: String,
    renewed: Instant,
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
        aigit::hold(&root, &key, Some(LEASE_SECS))?;
        Ok(Some(Self {
            root,
            key,
            renewed: Instant::now(),
        }))
    }

    pub(super) fn renew_if_due(&mut self) -> Result<()> {
        if self.renewed.elapsed() >= RENEW_AFTER {
            aigit::hold(&self.root, &self.key, Some(LEASE_SECS))?;
            self.renewed = Instant::now();
        }
        Ok(())
    }
}

impl Drop for ExecHold {
    fn drop(&mut self) {
        if let Err(error) = aigit::hold(&self.root, &self.key, None) {
            aigit_plugin_kit::warn!(
                code = error.code,
                "aigit-test: 没能放开目录占位：{}",
                error.message
            );
        }
    }
}
