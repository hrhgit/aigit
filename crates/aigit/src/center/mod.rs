//! Center handle (`Center`), kernel request transport, and CLI-owned state DB
//! (`CliDb`).
//!
//! Command- and stream-level lifecycle orchestration (`CenterSession` /
//! `FinishOpts`) lives in [`crate::session`]; this module owns only the center
//! handle, request boundary, and CLI storage.
mod cli_db;
mod handle;

pub use cli_db::CliDb;
pub use handle::{Center, MainInfo};

use aigit_core::platform::{self, FileIdentity};
use std::path::Path;

const KERNEL_DB: &str = "state.db";

/// Whether `common` already contains an initialized aigit center.
pub fn is_initialized(common: &Path) -> bool {
    common.join("aigit").join(KERNEL_DB).is_file()
}

/// On-disk identity of this center's kernel database (`state.db`), used by
/// [`crate::session::CenterSession`] to detect center recreation/replacement.
pub fn kernel_db_identity(center: &Center) -> Option<FileIdentity> {
    platform::file_identity(&center.dir.join(KERNEL_DB))
}
