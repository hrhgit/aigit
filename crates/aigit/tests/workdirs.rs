//! Integration test entry.

mod common;
mod connect_existing;
mod follow_command;
mod follow_command_half;
mod follow_command_support;
mod follow_parallel_callbacks;
mod follow_staged;
mod follow_steps_merge;
mod gone;
mod ignored;
mod ignored_force_add;
mod index_stat_refresh;
mod paths_diff;
mod paths_fallback;
mod paths_resolve;
mod prop_workdir_and_mirror;
mod publish_catch_up;
mod record_gap;
mod snapshot_head_attributes;
mod snapshot_paths;
#[path = "spread_guards/main.rs"]
mod spread_guards;
mod spread_identity;
mod spread_lock_retry;
mod wdrest_fixes;
mod wdrest_resolution;
mod workdir_binding;
mod workdir_carried_and_close;
mod workdir_changes;
mod workdir_close;
mod workdir_describe;
mod workdir_edge_cases;
mod workdir_hold;
mod workdir_index_lib;
#[path = "workdir_init/main.rs"]
mod workdir_init;
mod workdir_lost_state;
mod workdir_sync;
mod workdir_w04_w26;
mod worktree_locate;
