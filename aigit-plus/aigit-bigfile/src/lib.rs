//! aigit-bigfile：大文件和热点文件。给规范、提醒 agent、列热点、出拆分任务。
//!
//! 和 aigit 只经命令、事件和 `--json` 来往，不依赖内核的代码。

pub mod aigit;
pub mod config;
pub mod events;
pub mod files;
pub mod git;
pub mod glob;
pub mod hot;
pub mod live;
pub mod outline;
pub mod remind;
pub mod rules;
pub mod state;
pub mod status;
pub mod task;

pub use aigit_plugin_kit::aigit::Point;
pub use aigit_plugin_kit::{Error, Result, err, now};
use serde_json::Value;

/// 本插件在 aigit 里的名字。
pub const NAME: &str = "bigfile";

/// `install` / `uninstall` 登记的钩子点清单（安装、卸载与 `--help` 共用）。
pub const REGISTER_POINTS: &[Point] = &[Point::OnEvent, Point::Status];

/// JSON 里的一段文字，没有是空的。
pub fn text(v: &Value) -> &str {
    v.as_str().unwrap_or("")
}

/// JSON 里的一张单子，没有是空的。
pub fn list(v: &Value) -> &[Value] {
    v.as_array().map_or(&[], Vec::as_slice)
}
