//! aigit-test: post-landing trunk testing plugin for aigit.
//!
//! Communicates with aigit strictly via `aigit` / `git` commands and JSON.

pub mod auto;
pub mod bisect;
pub mod case_store;
mod changed;
pub mod compare;
pub mod config;
pub mod coverage;
pub mod deliver;
pub mod engine;
pub mod evidence;
mod failed;
mod fingerprint;
pub mod fast;
pub mod git;
pub mod glob;
pub mod gone_store;
pub mod hash;
pub mod item;
pub mod judge;
pub mod junit;
pub mod local;
pub mod merge;
pub mod narrow;
pub mod notify;
pub mod owned;
mod packages;
pub mod platform;
pub mod readset;
pub mod records;
pub mod regression;
pub mod remote;
pub mod repair;
pub mod rerun;
pub mod round_commit;
pub mod runner;
pub mod schedule;
pub mod shadow;
pub mod schema;
pub mod settings;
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
