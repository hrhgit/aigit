//! Integration test entry.

mod build_cache;
mod clean_rules;
mod common;
#[cfg(target_os = "macos")]
mod compare;
mod edge_and_events;
mod event_handoff;
mod file_declarations;
mod install_status;
mod inuse_and_space;
mod prune_demo_host;
mod prune_recovery;
mod prune_rules;
mod prune_safety;
mod prune_setup;
mod prune_shared_trunk;
mod sweep_race_guards;
mod sweep_races;
mod version;
