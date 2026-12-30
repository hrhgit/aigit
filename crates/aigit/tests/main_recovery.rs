//! Integration test entry.

mod branch_advance;
mod branch_advance_races;
mod catch_up_spread;
mod catch_up_tail;
mod cli_state_recovery;
mod common;
mod kernel_advance;
mod kernel_main;
#[path = "local_collaboration/main.rs"]
mod local_collaboration;
mod main_checkout_unified;
mod merge_at_theirs;
mod merge_resolution;
mod mirror_commit;
mod mirror_commit_recovery;
#[path = "mirror_follow/main.rs"]
mod mirror_follow;
mod mirror_guard;
mod mirror_races;
mod nested_locks;
mod power;
mod prop_main_and_merge;
mod recover_git_locks;
mod recover_ref_moved;
mod recover_rollback;
mod recover_unsettled;
#[path = "revert/main.rs"]
mod revert;
#[path = "revert_back/main.rs"]
mod revert_back;
mod revert_follow;
mod revert_recovery;
mod revert_steps;
mod reverted_history;
mod status_and_mirror_alarms;
mod workdir_golden;
mod write_step_recovery;
