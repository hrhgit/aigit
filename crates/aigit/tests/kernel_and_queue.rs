//! Integration test entry.

mod common;
mod conflict_oracle;
mod conflict_review;
#[path = "conflict_oracle/native.rs"]
mod conflict_storage;
mod event_fields;
#[path = "kernel_events/native.rs"]
mod event_storage;
mod events_exclude_index;
mod kernel_batch;
mod kernel_conflicts;
#[path = "kernel_consolidation/main.rs"]
mod kernel_consolidation;
mod kernel_events;
mod kernel_hooks;
mod kernel_landing_facts;
mod kernel_merge_rules;
mod kernel_overdue;
mod kernel_partial;
mod kernel_queue;
mod kernel_queue_rule;
mod kernel_reads;
mod kernel_request_answers;
mod kernel_request_extensions;
mod kernel_requests;
#[path = "kernel_review2/main.rs"]
mod kernel_review2;
mod kernel_runner;
#[path = "kernel_shared/main.rs"]
mod kernel_shared;
mod kernel_single_diff;
mod kernel_verdicts;
mod merge_cache;
mod merging;
mod prop_conflict_oracle;
mod prop_queue_and_requests;
#[path = "queue_golden/main.rs"]
mod queue_golden;
mod queue_wait;
mod request_stream;
mod runner_wakeup;
