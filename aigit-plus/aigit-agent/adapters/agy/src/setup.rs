//! Antigravity (`agy`) v1 setup handler for both project (`.agents/plugins/aigit-agent/`)
//! and user-global (`~/.gemini/config/plugins/aigit-agent/`) scopes.

mod global;
mod package;
mod project;

use aigit_host_agy::Agy;
use aigit_host_kit::setup::{self, Report, Request, Scope, SetupError};

pub fn run() -> Result<i32, String> {
    setup::run(
        &Agy,
        "Antigravity",
        &[Scope::Project, Scope::Global],
        execute,
    )
}

fn execute(request: &Request) -> Result<Report, SetupError> {
    let package = package::Package::new(&request.program)?;
    if request.global() {
        global::execute(request, &package)
    } else {
        project::execute(request, &package)
    }
}
