//! aigit-test: post-landing trunk testing plugin for aigit.
//!
//! Communicates with aigit strictly via `aigit` / `git` commands and JSON.

mod attribution;
pub mod auto;
pub mod before;
pub mod bisect;
pub mod case_store;
pub mod cause;
mod changed;
pub mod compare;
pub mod config;
pub mod coverage;
pub mod engine;
pub mod evidence;
mod failed;
pub mod fast;
mod fingerprint;
pub mod git;
pub mod glob;
pub mod gone_store;
pub mod hash;
pub mod item;
pub mod judge;
pub mod junit;
pub mod launch;
pub mod local;
pub mod merge;
pub mod narrow;
pub mod notify;
mod packages;
pub mod platform;
pub mod problems;
pub mod readset;
pub mod records;
pub mod regression;
pub mod remote;
pub mod rerun;
pub mod round_commit;
pub mod runner;
pub mod schema;
pub mod settings;
pub mod shadow;
pub mod shared;
pub mod state;
pub mod status;
pub mod trim;
pub mod worker;
pub mod xml;

pub use aigit_plugin_kit::aigit::Point;
pub use aigit_plugin_kit::{Error, Result, err, now};

/// This plugin's name in aigit.
pub const NAME: &str = "test";

/// Hook points registered by `install` / `uninstall` (single source of truth for CLI and `--help`).
pub const REGISTER_POINTS: &[Point] = &[Point::OnEvent, Point::Status];

/// Every registration `install` makes in the repository's configuration.
pub fn registration(
    git: &aigit_plugin_kit::git::Git,
) -> Result<aigit_plugin_kit::aigit::RegistrationReport> {
    use aigit_plugin_kit::aigit::{RegistrationItem, RegistrationSpec, check_registration};
    let mut items: Vec<_> = REGISTER_POINTS
        .iter()
        .map(|point| RegistrationItem::Point(*point))
        .collect();
    items.push(RegistrationItem::ConfigEquals {
        key: before::POINT,
        value: "v1",
    });
    items.push(RegistrationItem::ConfigEquals {
        key: problems::POINT,
        value: "v1",
    });
    check_registration(
        git,
        &RegistrationSpec {
            plugin: NAME,
            items: &items,
            fix: "aigit test install",
        },
    )
}

/// Milliseconds since 1970.
pub(crate) fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}
