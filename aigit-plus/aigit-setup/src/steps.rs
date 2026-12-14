//! 步骤报告的固定数据结构与通用步骤构造器（setup / `--dry-run` / `--remove` 共用）。

use crate::config::{Plugin, Role};
use crate::notices::HostSummary;
use serde::Serialize;

/// 运行模式（JSON `mode` 固定字段值）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RunMode {
    Setup,
    DryRun,
    Remove,
    RemoveDryRun,
}

/// 单个步骤的状态（JSON `steps[].status` 固定字段值）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum StepStatus {
    Done,
    Skip,
    Planned,
    Blocked,
    Failed,
    NotRun,
}

/// 单个步骤的固定结构化记录。
#[derive(Debug, Clone, Serialize)]
pub struct StepRecord {
    pub id: String,
    pub kind: String,
    pub target: String,
    pub status: StepStatus,
    pub changed: bool,
    pub command: String,
    pub affects: Vec<String>,
    pub note: Option<String>,
    pub error: Option<String>,
    pub message: Option<String>,
    pub hint: Option<String>,
    /// 额外宿主这一步里每家的结果（只有 `extra-hosts` 步骤才有）。
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub extra_hosts: Vec<crate::ext_hosts::HostResult>,
}

impl StepRecord {
    /// v1 逐目录返回 installed 和 changed。纯裸仓的全局操作只有宿主级结果。
    pub(crate) fn has_host_without_dirs(&self) -> bool {
        self.extra_hosts.iter().any(|h| h.ok && h.items.is_empty())
    }

    pub fn simple(
        id: impl Into<String>,
        kind: impl Into<String>,
        target: impl Into<String>,
        status: StepStatus,
        command: impl Into<String>,
    ) -> Self {
        Self {
            id: id.into(),
            kind: kind.into(),
            target: target.into(),
            status,
            changed: false,
            command: command.into(),
            affects: Vec::new(),
            note: None,
            error: None,
            message: None,
            hint: None,
            extra_hosts: Vec::new(),
        }
    }

    pub fn with_affects(mut self, affects: Vec<String>) -> Self {
        self.affects = affects;
        self
    }

    pub fn with_note(mut self, note: Option<String>) -> Self {
        self.note = note;
        self
    }

    pub fn with_error(
        mut self,
        error: Option<String>,
        message: Option<String>,
        hint: Option<String>,
    ) -> Self {
        self.error = error;
        self.message = message;
        self.hint = hint;
        self
    }
}

/// `aigit setup` / `--dry-run` / `--remove` 的完整结果报告。
#[derive(Debug, Clone, Serialize)]
pub struct RunReport {
    pub ok: bool,
    pub mode: RunMode,
    pub role: Role,
    pub global: bool,
    pub changed: bool,
    pub plugins: Vec<Plugin>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub only: Option<Vec<Plugin>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub skip: Option<Vec<Plugin>>,
    pub steps: Vec<StepRecord>,
    pub failed_step: Option<String>,
    pub error: Option<String>,
    pub message: Option<String>,
    pub hint: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub notices: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub host_summary: Option<HostSummary>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub remote: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub machine_name: Option<String>,
}

impl RunReport {
    pub fn new(mode: RunMode, role: Role, global: bool, plugins: Vec<Plugin>) -> Self {
        Self {
            ok: true,
            mode,
            role,
            global,
            changed: false,
            plugins,
            only: None,
            skip: None,
            steps: Vec::new(),
            failed_step: None,
            error: None,
            message: None,
            hint: None,
            data: None,
            notices: Vec::new(),
            host_summary: None,
            remote: None,
            machine_name: None,
        }
    }

    pub fn mark_failed(
        &mut self,
        step_id: String,
        code: &str,
        message: String,
        hint: Option<String>,
    ) {
        self.ok = false;
        self.failed_step = Some(step_id.clone());
        self.error = Some(code.to_string());
        self.message = Some(message);
        self.hint = hint.clone();
        self.data = Some(serde_json::json!({
            "failed_step": step_id,
            "hint": hint,
        }));
    }
}

/// 按错误码补充可执行的修复提示。
pub(crate) fn hint_for_error(code: &str, plugin: Option<Plugin>, role: Role) -> Option<String> {
    match code {
        "plugin_not_found" => {
            Some("确认已完整安装 aigit-plus 并且其 bin 目录在 PATH 中，再重跑 aigit setup".into())
        }
        "aigit_not_found" => Some("请先安装 aigit 并将其 bin 目录加入 PATH".into()),
        "taken" => Some(
            "merge.default 已被其他驱动占用：清除后再重跑，或用 aigit setup --skip mergedriver 跳过"
                .into(),
        ),
        "no_branch" => Some("请先切到一个分支，或加 --main <分支> 指定主干起始分支".into()),
        _ => plugin.map(|p| {
            format!(
                "修好 {} 的问题后，重跑 aigit setup --role {} 即可继续",
                p.program_name(),
                role.as_str()
            )
        }),
    }
}
