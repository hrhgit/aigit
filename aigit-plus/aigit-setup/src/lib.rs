//! `aigit-setup`：一条命令把一个仓库的中心、插件和 agent 宿主 hook 配好。
//!
//! 只经命令和 JSON 和 aigit、各插件来往，不依赖内核和其他插件的 Rust 代码。

pub mod check;
mod check_extra;
mod check_paths;
pub mod config;
pub mod exclude;
mod exclude_protect;
pub mod ext_hosts;
pub mod ext_hosts_steps;
mod ext_targets;
mod follow;
pub mod generated;
pub mod hosts;
pub mod installed;
pub mod main_hook;
pub mod multi;
mod native;
pub mod notices;
pub mod on_event;
pub mod owned;
mod owned_step;
mod parallel;
pub mod plan;
mod plan_steps;
pub mod platform;
pub mod plugins;
pub mod program;
mod program_ops;
pub mod remote;
mod remote_preflight;
pub mod remove;
pub mod render;
pub mod repo;
pub mod settings;
pub mod steps;
pub mod versions;

pub use aigit_plugin_kit::{Error, Result, err};

/// 插件名（`aigit setup`）。
pub const NAME: &str = "setup";
/// 可执行文件名。
pub const PROGRAM: &str = env!("CARGO_PKG_NAME");
/// 当前包版本。
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
