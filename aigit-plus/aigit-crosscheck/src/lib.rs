//! aigit-crosscheck：提前发现不碰同一个文件的冲突。
//!
//! 只经 `aigit` / `git` 命令和 JSON 和 aigit 来往。设计见 `docs/plus/crosscheck.md`。

pub mod aigit;
pub mod check;
pub mod code;
pub mod diff;
pub mod git;
pub mod locks;
pub mod main_uses;
pub mod names;
pub mod peer;
pub mod pkgmap;
pub mod presence;
pub mod report;
pub mod resolve;
pub mod signature;
pub mod state;
pub mod tell;
pub mod unique;
pub mod within;

pub use aigit_plugin_kit::aigit::Point;
pub use aigit_plugin_kit::{Error, Result, err, now, short_id};

/// 本插件在 aigit 里的名字。
pub const NAME: &str = "crosscheck";

/// `install` / `uninstall` 登记的钩子点清单（安装、卸载与 `--help` 共用）。
pub const REGISTER_POINTS: &[Point] = &[Point::OnEvent, Point::Status];
