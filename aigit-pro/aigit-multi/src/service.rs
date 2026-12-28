use crate::{Repo, Result};

pub(crate) fn configure(repo: &Repo, remove: bool) -> Result<bool> {
    aigit_plugin_kit::resume::service::configure(repo, "multi", "run --login", remove)
}
