//! 多机程序共用的本机查询、现状单和版本交接格式。远端操作只在 aigit-multi 里。
mod center;
pub mod landed;
pub mod manifest;
pub mod notify;
pub mod refs;
#[cfg(test)]
mod samples;
pub mod versions;
pub use aigit_plugin_kit::git::Git as Repo;
#[cfg(test)]
use aigit_plugin_kit::now;
use aigit_plugin_kit::{Error, Result, err, short_id};
pub use center::{CenterConn, MainInfo};
use serde_json::Value;
pub const MANIFEST_FORMAT: u32 = 2;

/// 一个改动归哪台机器：全包唯一一处归属判定，只看中心返回的 `dir.machine`
/// （`dir` 为 `null`、缺少 `machine`、空串或等于本机机器号都归本机；别的号归那台机器）。
/// 从不查看提交上的 `Aigit-Machine`。
pub fn change_owner<'a>(ch: &'a Value, self_machine: &'a str) -> &'a str {
    match ch["dir"]["machine"].as_str() {
        None | Some("") => self_machine,
        Some(m) => m,
    }
}

/// 判断中心返回的改动是否归本机。
pub fn is_own_change(ch: &Value, self_machine: &str) -> bool {
    change_owner(ch, self_machine) == self_machine
}
