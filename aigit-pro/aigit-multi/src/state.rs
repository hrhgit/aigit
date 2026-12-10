//! `<数据目录>/multi/state.json`：仅保存给 `status` 看的上一轮记录与可随时丢弃的快路径提示。
//!
//! 丢掉这份文件不影响下一轮怎么做（下一轮照常做完并重写它）。

use crate::Result;
use aigit_plugin_kit::fsutil;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::io::ErrorKind;
use std::path::Path;

/// 上一轮的摘要记录（对外展示在 `status.last_round`）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LastRound {
    pub at: i64,
    pub ms: u64,
    pub ok: bool,
    pub error: Option<String>,
}

/// 持久化的上一轮记录与可重建提示。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct State {
    #[serde(default)]
    pub remote: Option<String>,
    #[serde(default)]
    pub versions: Option<bool>,
    #[serde(default)]
    pub last_round: Option<LastRound>,
    #[serde(default)]
    pub offline_since: Option<i64>,
    #[serde(default)]
    pub error_code: Option<String>,
    #[serde(default)]
    pub error_message: Option<String>,
    #[serde(default)]
    pub error_since: Option<i64>,
    #[serde(default)]
    pub last_push_at: Option<i64>,
    #[serde(default)]
    pub push_deferred: bool,
    /// 上一次完整同步成功时看到的本机中心状态，仅用于 Step 1 无变化快路径。
    #[serde(default)]
    pub last_event: Option<i64>,
    #[serde(default)]
    pub last_main: Option<String>,
    #[serde(default)]
    pub last_merge_rules: Option<String>,
    #[serde(default)]
    pub last_machine_name: Option<String>,
    /// 已在 `theirs` 步完整处理完毕的别的机器的现状单对象号（`machine -> oid`）。
    /// 进程在 fetch 与 publish/close 之间被杀时，这里还是旧值，重启后会重新处理。
    #[serde(default)]
    pub applied_manifests: BTreeMap<String, String>,
}

impl State {
    /// 只读读取；文件不存在或损坏时返回 `None`（不写盘、不建目录）。
    pub fn read(path: &Path) -> Result<Option<Self>> {
        match fs::read_to_string(path) {
            Ok(text) => match serde_json::from_str::<Self>(&text) {
                Ok(st) => Ok(Some(st)),
                Err(_) => Ok(None),
            },
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    /// 原子写回状态文件。
    pub fn write(&self, path: &Path) -> Result<()> {
        let bytes = serde_json::to_vec_pretty(self)?;
        fsutil::write_atomic(path, &bytes, false, false)?;
        Ok(())
    }

    /// 记录一次成功的一轮：清掉离线和错误状态。
    pub fn record_ok(&mut self, at: i64, ms: u64) {
        self.last_round = Some(LastRound {
            at,
            ms,
            ok: true,
            error: None,
        });
        self.offline_since = None;
        self.error_code = None;
        self.error_message = None;
        self.error_since = None;
    }

    /// 记录一次离线失败：记下离线起始时间，不清之前的非离线状态以外的缓存。
    pub fn record_offline(&mut self, at: i64, ms: u64, message: String) {
        self.last_round = Some(LastRound {
            at,
            ms,
            ok: false,
            error: Some(message),
        });
        if self.offline_since.is_none() {
            self.offline_since = Some(at);
        }
        // 离线不产生 auth / refs_refused 警报。
        if matches!(self.error_code.as_deref(), Some("auth" | "refs_refused")) {
            self.error_code = None;
            self.error_message = None;
            self.error_since = None;
        }
    }

    /// 记录一次非离线的失败（如 `auth`、`refs_refused`、`duplicate_machine`、`forgotten`）。
    pub fn record_error(&mut self, at: i64, ms: u64, code: &str, message: String) {
        self.last_round = Some(LastRound {
            at,
            ms,
            ok: false,
            error: Some(message.clone()),
        });
        self.offline_since = None;
        if self.error_code.as_deref() != Some(code) {
            self.error_since = Some(at);
        }
        self.error_code = Some(code.to_string());
        self.error_message = Some(message);
    }
}
