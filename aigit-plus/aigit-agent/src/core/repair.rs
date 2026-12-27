//! Explicitly retire incompatible state without reading it into a new session.

use super::store::{self, ReadResult};
use super::{looklog, seen_store};
use aigit_plugin_kit::{Error, fsutil};
use std::path::{Path, PathBuf};

pub(super) fn prepare(data: &Path, repair: bool) -> Result<Vec<PathBuf>, Error> {
    let mut preserved = Vec::new();
    for entry in store::scan_all(data) {
        let ReadResult::UnsupportedFormat { reason, .. } =
            entry.result.map_err(|e| Error::new("io", e))?
        else {
            continue;
        };
        if !repair {
            return Err(Error::new("format", reason));
        }
        // Use the hook's own lock and inspect again, as another installer may have
        // already retired the old state and a hook may have started a new session.
        let _guard = fsutil::lock_exclusive_checked(&entry.path.with_extension("lock"))?;
        let current = store::read_path(&entry.path, None).map_err(|e| Error::new("io", e))?;
        if !matches!(current, ReadResult::UnsupportedFormat { .. }) {
            continue;
        }
        let mut sidecars = vec![seen_store::sidecar_path(&entry.path)];
        sidecars.extend(looklog::log_path_for_state(&entry.path));
        preserved.push(fsutil::preserve_incompatible(
            &store::home(data),
            &entry.path,
            &sidecars,
        )?);
    }
    Ok(preserved)
}
