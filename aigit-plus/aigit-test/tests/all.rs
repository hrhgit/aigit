//! Integration test entry.

mod auto_blocks;
mod basics;
mod bisect_and_notify;
mod block_evidence;
mod cause;
mod common;
mod compare;
mod coverage;
mod exit_code;
mod fast;
mod find_dir;
mod fixes;
mod fresh_and_notes;
mod ignore_and_merge;
mod judge;
mod junit;
mod local;
mod main_words;
mod merge_trunk;
#[cfg(unix)]
mod narrow;
mod owned_commands;
mod per_item;
mod per_item_deliver;
mod per_item_flow;
mod pipe;
mod records;
mod regressions;
#[cfg(unix)]
mod remote;
mod repair;
mod round_and_gone;
mod run_history;
mod run_holds;
mod scheduling;
mod snapshot;
mod suite_only_settlement;
mod tick;
#[cfg(unix)]
mod warm_entry;
mod worker_and_timeout;
