//! Integration test entry.

mod cli_and_publish_cleanup;
mod cli_single_points;
mod cli_ux_fixes;
mod common;
mod external;
mod land_default_message;
#[path = "names/main.rs"]
mod names;
mod names_dedup;
mod notes;
mod origin;
mod peer_conflict_status;
#[path = "plugin_dispatch/main.rs"]
mod plugin_dispatch;
mod plugin_events;
mod plugin_git_budget;
mod plugin_lifecycle;
mod plugin_path;
mod plugin_points;
mod plugin_pre_land;
mod plugin_subscriptions;
mod pre_land_auto_and_infra;
mod prefix_resolve;
mod status_focus;
mod status_hints;
mod status_lock;
mod status_read_only;
mod ux_cli_fixes;
