//! Process snapshot requests shared by explicit cleanup operations.

use crate::{Error, Repo, Result};
use aigit_plugin_kit::aigit;
use aigit_plugin_kit::platform::{self, ProcessTable};

/// 统计、预演和实际清理使用相同的进程来源。
pub(crate) fn snapshot(repo: &Repo) -> std::result::Result<ProcessTable, platform::ProcessIssue> {
    #[cfg(debug_assertions)]
    if let Some(result) = crate::testhook::process_snapshot(repo) {
        return result;
    }
    #[cfg(not(debug_assertions))]
    let _ = repo;
    platform::read_process_table()
}

/// 只在明确要求即时清理且缺少权限时调用平台助手。
pub(crate) fn read_for_cleanup(
    repo: &Repo,
    request_permission: bool,
) -> Result<Option<ProcessTable>> {
    match snapshot(repo) {
        Ok(table) if request_permission && table.skipped > 0 => request_snapshot(repo).map(Some),
        Err(platform::ProcessIssue::Partial | platform::ProcessIssue::PermissionDenied)
            if request_permission =>
        {
            request_snapshot(repo).map(Some)
        }
        Ok(table) => Ok(Some(table)),
        Err(issue) => no_table_for_issue(issue),
    }
}

fn no_table_for_issue(issue: platform::ProcessIssue) -> Result<Option<ProcessTable>> {
    if issue == platform::ProcessIssue::Unsupported {
        Ok(None)
    } else {
        Err(Error::new(issue.code(), issue.description()))
    }
}

fn request_snapshot(repo: &Repo) -> Result<ProcessTable> {
    let start = repo.common_dir.parent().unwrap_or(&repo.common_dir);
    let mut cmd = aigit::command(start);
    let caller_pid = std::process::id().to_string();
    cmd.args([
        "platform",
        "process-table",
        "--request-permission",
        "--caller-pid",
        &caller_pid,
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
    if !table
        .procs
        .iter()
        .any(|process| process.pid == std::process::id())
    {
        return Err(Error::new(
            "unavailable",
            "系统未返回发起清理进程的信息，未执行即时清理",
        ));
    }
    if table.skipped > 0 {
        return Err(Error::new(
            "permission_denied",
            "系统仍拒绝读取部分当前账号进程，未执行即时清理",
        ));
    }
    Ok(table)
}

#[cfg(test)]
mod tests {
    use super::no_table_for_issue;
    use aigit_plugin_kit::platform::ProcessIssue;

    #[test]
    fn cleanup_only_treats_unsupported_as_an_empty_capability() {
        assert!(
            no_table_for_issue(ProcessIssue::Unsupported)
                .unwrap()
                .is_none()
        );
        for issue in [
            ProcessIssue::PermissionDenied,
            ProcessIssue::Partial,
            ProcessIssue::Unavailable,
        ] {
            let error = no_table_for_issue(issue).unwrap_err();
            assert_eq!(error.code, issue.code());
        }
    }
}
