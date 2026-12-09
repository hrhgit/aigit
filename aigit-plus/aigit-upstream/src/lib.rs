//! aigit-upstream：几台机器共用一个主干（设计见 `docs/plus/upstream/README.md`）。
//!
//! 服务器上是一个普通的 aigit 中心；每台机器上的本机服务在本机中心和它之间
//! 搬东西。和 aigit 只经命令和 JSON 来往，不依赖内核的代码。
//!
//! 连服务器的那条连接（`link::Link`）和时钟（`clock::Clock`）都是可以替换的：
//! 测试在一个进程里放服务器那一端和几台机器，之间是一张假网络。

pub mod alarms;
pub mod at;
pub mod batch;
pub mod clock;
pub mod compat;
pub mod config;
pub mod daemon;
pub mod db;
pub mod dismiss;
pub mod down;
pub mod events;
pub mod identity;
pub mod install;
pub mod land;
pub mod link;
pub mod local;
pub mod machine;
pub mod machine_cmd;
pub mod mail;
pub mod mail_cmd;
pub mod mainline;
pub mod pipe;
pub mod platform;
pub mod reaction;
pub mod reset;
pub mod role;
pub mod run;
pub mod serve;
pub mod server;
pub mod server_state;
pub mod status;
pub mod up;

pub use aigit_plugin_kit::{Error, Result, err};

/// 插件名：`aigit.preLand`、`aigit.onEvent` 里登记的就是它。
pub const NAME: &str = "upstream";

/// 协议的版本：`hello` 的回答里有，对不上就不连。
pub const PROTOCOL: i64 = 1;
