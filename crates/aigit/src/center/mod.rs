//! Center handle (`Center`), kernel request transport, and CLI-owned state DB
//! (`CliDb`).
//!
//! Command- and stream-level lifecycle orchestration (`CenterSession` /
//! `FinishMode`) lives in [`crate::session`]; this module owns only the center
//! handle, request boundary, and CLI storage.
mod cli_db;
mod handle;

pub use cli_db::CliDb;
pub(crate) use cli_db::{db_err, is_missing_table, set_in};
pub use handle::{Center, MainInfo};

use aigit_core::platform::{self, FileIdentity};
use serde_json::Value;
use std::path::Path;

const KERNEL_DB: &str = "state.db";

/// Only explicit machine identities can tie a change to a local checkout.
pub(crate) fn is_local_machine(item: &Value, machine: &str) -> bool {
    !machine.is_empty() && item["dir"]["machine"].as_str() == Some(machine)
}

/// The same identity check applies to fresh results and pre-fetched snapshots.
pub(crate) fn is_local_dir(item: &Value, dir_id: &str, machine: &str) -> bool {
    item["ok"] == true
        && item["dir"]["id"].as_str() == Some(dir_id)
        && is_local_machine(item, machine)
}

/// Whether `common` already contains an initialized aigit center.
pub fn is_initialized(common: &Path) -> bool {
    common.join("aigit").join(KERNEL_DB).is_file()
}

/// On-disk identity of this center's kernel database (`state.db`), used by
/// [`crate::session::CenterSession`] to detect center recreation/replacement.
pub fn kernel_db_identity(center: &Center) -> Option<FileIdentity> {
    platform::file_identity(&center.dir.join(KERNEL_DB))
}
