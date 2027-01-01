//! Plugin management (`aigit plugin ls|add|remove`, external subcommands),
//! per-subscriber event delivery (`events`), `pre-land` checks (`pre_land`),
//! and shared external-program invocation (`exec`).
mod events;
pub(crate) mod exec;
mod locate;
mod manage;
pub(crate) mod pre_land;
mod unknown;

pub(crate) use events::{
    POINT, ensure_noticed, has_unfiltered, kick, notice, on_event_names, run,
    run_busy_before_prepare, run_text,
};
pub(crate) use manage::{
    Points, add, add_text, all_points, external_commands, identify_caller, list, list_text, remove,
    remove_text, run_external,
};
