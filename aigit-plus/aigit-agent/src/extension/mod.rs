//! Repository-local host adapters. Selection never starts the selected program.

mod hook;
mod process;
mod setup;
mod wake;

pub use hook::serve;
pub use process::invoke;
pub(crate) use process::query;
pub use setup::setup;
pub(crate) use wake::adapter;

use aigit_host_kit::Registry;
use aigit_plugin_kit::git;
use std::path::{Path, PathBuf};

/// Resolve exactly one local registration, without invoking an adapter or searching PATH.
pub fn selected(cwd: &Path, id: &str) -> Result<PathBuf, String> {
    Registry::read(git::command(cwd))
        .map_err(|e| e.message)?
        .program(id)
}
