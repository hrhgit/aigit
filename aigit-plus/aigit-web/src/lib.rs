//! aigit-web：网页总览。一个常驻服务，把整个仓库的情况摆在一页上，有事件就推给页面。
//!
//! 只经 aigit 和各插件的命令、JSON 拿数据（`fetch`），后台经 `aigit events --wait` 监听事件（`watch`），
//! 整理成页面要的样子（`view`），用一个手写的小 HTTP 服务（`http`、`routes`、`hub`）给浏览器。
//! 网页上动手（`act`）也只调现有的命令，放不放行在 `guard` 里查。设计见 `docs/plus/web.md`。

pub mod act;
mod cmd;
pub mod config;
pub mod fetch;
pub mod guard;
pub mod http;
pub mod hub;
pub mod platform;
mod routes;
pub mod server;
pub mod view;
mod watch;

pub use aigit_plugin_kit::{Error, Result, err, now, short_id};

/// 插件名。
pub const NAME: &str = "web";
