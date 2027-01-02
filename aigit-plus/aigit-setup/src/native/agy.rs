//! Antigravity (`agy`) v1 setup handler for both project (`.agents/plugins/aigit-agent/`)
//! and user-global (`~/.gemini/config/plugins/aigit-agent/`) scopes.

mod global;
mod package;
mod project;

use crate::native::setup::{Report, Request, SetupError};

pub(super) fn execute(request: &Request) -> Result<Report, SetupError> {
    let package = package::Package::new(&request.program)?;
    if request.global() {
        global::execute(request, &package)
    } else {
        project::execute(request, &package)
    }
}
