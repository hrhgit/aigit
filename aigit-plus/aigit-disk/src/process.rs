//! Process snapshot requests shared by explicit cleanup operations.

use crate::{Error, Repo, Result};
use aigit_plugin_kit::aigit;
use aigit_plugin_kit::platform::{self, ProcessTable};

/// Get a complete current-account snapshot, asking the platform helper for temporary access only
/// when the ordinary snapshot is partial.
pub(crate) fn complete_for_manual_cleanup(repo: &Repo) -> Result<ProcessTable> {
    match platform::complete_process_table() {
        Ok(table) => return Ok(table),
        Err(issue) if issue != platform::ProcessIssue::Partial => {
            return Err(Error::new(issue.code(), issue.description()));
        }
        Err(_) => {}
    }

    let start = repo.common_dir.parent().unwrap_or(&repo.common_dir);
    let mut cmd = aigit::command(start);
    cmd.args([
        "platform",
        "process-table",
        "--request-permission",
        "--json",
    ]);
    let out = aigit::output_result(&mut cmd, None)?;
    let value: serde_json::Value = serde_json::from_slice(&out.stdout)
        .map_err(|e| Error::new("process_table", format!("读取平台进程结果失败：{e}")))?;
    if out.code != 0 || value["ok"] != true {
        let code = match value["error"].as_str() {
            Some("unsupported") => "unsupported",
            Some("permission_denied") => "permission_denied",
            Some("unavailable") => "unavailable",
            Some("partial") => "partial",
            _ => "process_table",
        };
        let message = value["message"]
            .as_str()
            .filter(|text| !text.is_empty())
            .unwrap_or("没有获得完整的进程检查权限，未执行即时清理");
        return Err(Error::new(code, message));
    }
    let table: ProcessTable = serde_json::from_value(value["process_table"].clone())
        .map_err(|e| Error::new("process_table", format!("平台进程结果格式无效：{e}")))?;
    if table.skipped > 0 {
        return Err(Error::new(
            "permission_denied",
            "系统仍拒绝读取部分当前账号进程，未执行即时清理",
        ));
    }
    Ok(table)
}
