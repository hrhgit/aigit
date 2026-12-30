//! Single integration-test entry for `aigit-agent`.
//!
//! Keeps each test file separate for readability while letting Cargo link one
//! test binary instead of 96 separate executables (faster links, less disk, and
//! far less macOS `syspolicyd` / Spotlight scanning).
//!
//! Run one group with: `cargo test -p aigit-agent --test all core_conflict::`

mod common;
#[path = "host_extensions/fixture.rs"]
mod fixture;
#[cfg(unix)]
mod origin_explain;
#[path = "common/wake_server.rs"]
mod wake_server;
#[path = "host_extensions/wire.rs"]
mod wire;

mod agent_w16_w21;
mod agents_registry;
mod agy_e2e;
mod agy_events;
mod agy_reply;
mod agy_tools;
mod agy_wake;
mod before_tool;
mod caught_up_scope;
mod claude_e2e;
mod claude_wake;
#[cfg(unix)]
mod claude_wsl;
mod codex_e2e;
mod codex_events;
mod codex_reply;
mod codex_tools;
mod codex_wake;
mod compiler_hint;
mod config_cache;
mod core_anywhere;
mod core_caught_lines;
mod core_caught_up;
mod core_conflict;
mod core_deliver;
mod core_help;
mod core_main;
mod core_queue_alarm;
mod core_reads;
mod core_session;
mod core_session_deferred;
mod core_speed;
mod core_state;
mod core_status_speed;
mod core_subagent;
mod core_tell;
mod core_turn;
mod core_turns;
mod core_version;
mod core_where;
mod deliver_words;
mod dsh_e2e;
mod dsh_events;
mod dsh_reply;
mod dsh_subagent_e2e;
mod dsh_tools;
mod dsh_wake;
mod file_origin;
mod git_diff;
mod holds;
mod holds_codex_replay;
mod holds_codex_unpolled;
mod holds_command_dir;
mod holds_edges;
mod holds_open_task;
mod holds_replay;
mod holds_task_isolation;
mod host_contract_replay;
mod host_extensions;
mod host_parity_replay;
#[path = "host_receipts.rs"]
mod host_receipts;
mod host_rules;
mod host_wake;
mod host_wake_external;
mod host_wake_replay;
mod host_wire;
mod host_wire_io;
mod inherited;
mod inherited_junit;
mod kit_center;
mod landing_check_failed;
mod landing_check_kinds;
mod landing_commit;
mod landing_env_fault;
mod landing_external_hold;
mod landing_merge_finalize;
mod landing_outcomes;
mod landing_reverted;
mod landing_session_switch;
mod landing_signals;
mod landing_turn_end;
mod log_concurrency;
mod missing_paths;
mod on_event;
mod peer_notes;
mod platform;
mod prop_premise_and_place;
mod prune_errors;
mod record_backfill;
mod repo_discover;
mod rev5_fixes;
mod reverted_hosts;
mod reverted_priority;
mod session_end_lock;
mod shared_context;
mod state_files;
mod state_sidecar;
mod status;
mod subagent_turn;
#[cfg(unix)]
mod test_queue;
mod turn_holds;
#[cfg(unix)]
mod turn_start;
mod turn_wait_lock;
mod wake;
mod wake_concurrency;
mod wake_token_lock;
mod who;
mod whole_file_guard;

/// Architecture / hygiene check: ensures every top-level `tests/*.rs` file
/// (other than `all.rs`) is registered as a `mod <stem>;` entry in `all.rs`,
/// so `autotests = false` never silently skips a newly added test file.
#[test]
fn all_integration_test_files_are_registered() {
    use std::collections::BTreeSet;
    use std::fs;
    use std::path::Path;

    let tests_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests");
    let all_src = fs::read_to_string(tests_dir.join("all.rs")).expect("read tests/all.rs");

    let on_disk: BTreeSet<String> = fs::read_dir(&tests_dir)
        .expect("read tests dir")
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| p.is_file() && p.extension().and_then(|s| s.to_str()) == Some("rs"))
        .filter_map(|p| p.file_stem().and_then(|s| s.to_str()).map(String::from))
        .filter(|s| s != "all")
        .collect();

    let registered: BTreeSet<String> = all_src
        .lines()
        .filter_map(|line| line.strip_prefix("mod ")?.strip_suffix(';'))
        .map(String::from)
        .filter(|s| s != "common" && s != "wake_server" && s != "fixture" && s != "wire")
        .collect();

    let missing: Vec<_> = on_disk.difference(&registered).collect();
    let extra: Vec<_> = registered.difference(&on_disk).collect();
    assert!(
        missing.is_empty() && extra.is_empty(),
        "tests/all.rs out of sync with tests/*.rs; missing={missing:?}, extra={extra:?}"
    );
}

mod multiple_sessions;
