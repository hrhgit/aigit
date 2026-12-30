//! Subscription batches are stored by index-pack without triggering Git's auto
//! maintenance. Merge accumulated packs before the synchronization daemon waits.

use crate::daemon_support::log_daemon;
use crate::{Repo, Result};
use aigit_plugin_kit::log::Level;
use aigit_plugin_kit::platform::{FileStamp, file_stamp};
use std::path::Path;

// Amortize the index rewrite over a group of incoming packs. Leave .keep
// packs alone, including any pack a concurrent fetch is still protecting.
const PACK_LIMIT: usize = 32;

#[derive(Default)]
pub(super) struct PackMaintenance {
    observed: Option<FileStamp>,
}

impl PackMaintenance {
    pub(super) fn idle(&mut self, repo: &Repo) {
        let objects = repo.common_dir.join("objects");
        let dir = objects.join("pack");
        let Some(stamp) = file_stamp(&dir) else {
            return;
        };
        if self.observed == Some(stamp) {
            return;
        }
        self.observed = Some(stamp);
        if [&objects, &dir]
            .iter()
            .any(|p| !std::fs::symlink_metadata(p).is_ok_and(|meta| meta.is_dir()))
        {
            return;
        }
        if let Err(error) = self.compact(repo, &dir) {
            log_daemon(repo, Level::Warn, Some("pack_maintenance"), &error.message);
        }
    }

    fn compact(&mut self, repo: &Repo, dir: &Path) -> Result<()> {
        let count = pack_count(dir)?;
        if count < PACK_LIMIT {
            return Ok(());
        }
        // Geometric repack rolls the small packs together without reachability
        // traversal. Objects that arrived before their refs are kept too.
        repo.checked(&["repack", "-d", "-l", "-q", "--geometric=2", "--write-midx"])?;
        let stamp = file_stamp(dir);
        if pack_count(dir)? == count {
            self.observed = stamp;
        }
        Ok(())
    }
}

fn pack_count(dir: &Path) -> std::io::Result<usize> {
    let mut count = 0;
    for entry in std::fs::read_dir(dir)? {
        let path = entry?.path();
        if path.extension().is_some_and(|ext| ext == "pack")
            && !path.with_extension("keep").exists()
        {
            count += 1;
        }
    }
    Ok(count)
}
