//! aigit-test: post-landing trunk testing plugin for aigit.
//!
//! Communicates with aigit strictly via `aigit` / `git` commands and JSON.

pub mod auto;
pub mod bisect;
pub mod case_store;
pub mod config;
pub mod coverage;
pub mod deliver;
pub mod engine;
pub mod git;
pub mod glob;
pub mod gone_store;
pub mod hash;
pub mod junit;
pub mod notify;
pub mod platform;
pub mod readset;
pub mod regression;
pub mod round_commit;
pub mod runner;
pub mod schema;
pub mod state;
pub mod status;
pub mod worker;
pub mod xml;

pub use aigit_plugin_kit::{Error, Result, err, now};

/// This plugin's name in `aigit.onEvent`.
pub const NAME: &str = "test";
