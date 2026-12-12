//! `<数据目录>/multi/state.json`：可随时丢弃重算的运行记录。
//!
//! 丢掉这份文件不影响主干与版本正确性；唯一特例是 `synced_shared` 丢了会回退到远端本机现状单，
//! 若两处都没有则退到 `merge-base`（此时认不出刚发生过的强推改写）。

use crate::Result;
use aigit_plugin_kit::fsutil;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::io::ErrorKind;
use std::path::Path;

/// 一轮开头全部输入的指纹（完整结束一轮才写入；下一轮相同且无定时任务/欠推/错误即空转跳过）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoundFingerprint {
    pub last_event: i64,
    #[serde(default)]
    pub branch: String,
    pub main: String,
    pub merge_rules: String,
    pub machine_name: String,
    pub remote: String,
    pub versions: bool,
    pub keep_days: u64,
    pub remote_main: Option<String>,
    pub remote_machines: BTreeMap<String, String>,
}

/// 一台对端机器在收/关或解析现状单时出的错（不挡其它机器，供 `status` 报警）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeerError {
    pub machine: String,
    pub text: String,
    pub since: i64,
}

/// 上一轮的摘要记录（供 `status.last_round` 与按远端过滤的 `auth`/`refs_refused`/`remote_error`/`peer_error`/`config` 警报使用）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LastRound {
    pub remote: String,
    pub at: i64,
    pub ms: u64,
    pub ok: bool,
    #[serde(default)]
    pub error_code: Option<String>,
    #[serde(default)]
    pub error: Option<String>,
    #[serde(default)]
    pub error_since: Option<i64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub peer_errors: Vec<PeerError>,
    /// 本轮写完时的共有主干提交号快照（供 `status` 在一轮进行中展示自洽的上一轮快照）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shared_main: Option<String>,
    /// 本轮写完时的 `synced_shared` 提交号快照。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub synced_shared: Option<String>,
}

/// 对端机器“上次把哪份现状单用到中心里”的记录。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppliedPeer {
    /// 已应用的现状单提交号。
    pub oid: String,
    /// 应用当时本机主干提交号。
    pub main: String,
    /// 是否完整用完（有基线未到或落地未到本机主干时为 `false`，本机主干前进后会重用）。
    pub complete: bool,
}

/// 主干这一步停下时记下的阻断警报（`main_conflict` 或 `remote_rewritten`；版本照推照收）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrunkAlarm {
    pub remote: String,
    pub kind: String,
    pub text: String,
    pub since: i64,
}

/// `<数据目录>/multi/state.json` 的运行记录（不含能从本机抄本现算的冗余缓存）。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct State {
    /// 上一次完整一轮开头读到的输入指纹。
    #[serde(default)]
    pub fingerprint: Option<RoundFingerprint>,
    /// 上一轮结果（含所属远端、耗时、错误码/消息和按机器记录的出错）。
    #[serde(default)]
    pub last_round: Option<LastRound>,
    /// 连续离线的起点（Unix 秒；成功连上远端后清空）。
    #[serde(default)]
    pub offline_since: Option<i64>,
    /// 每台对端机器上次用到中心里的是哪一份现状单、当时本机主干在哪、用完整了没有。
    #[serde(default)]
    pub applied: BTreeMap<String, AppliedPeer>,
    /// 上次尝试推送的时间（Unix 秒；用于 `pushInterval` 节流，不论条目是否被拒）。
    #[serde(default)]
    pub last_push_attempt_at: Option<i64>,
    /// 是否有因 `pushInterval` 节流而欠着的推送。
    #[serde(default)]
    pub push_deferred: bool,
    /// 上次检查 `keepDays` 过期的时间（Unix 秒；每小时检查一次，空转的轮不动它）。
    #[serde(default)]
    pub last_expire_check_at: Option<i64>,
    /// 上次清扫远端孤儿引用的时间（Unix 秒；每天一次，空转的轮不动它）。
    #[serde(default)]
    pub last_sweep_at: Option<i64>,
    /// 按远端名记下上次合上共有主干的提交号（认强推改写用）。
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub synced_shared: BTreeMap<String, String>,
    /// 主干这一步停下时挂出的警报（`main_conflict` / `remote_rewritten`）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trunk_alarm: Option<TrunkAlarm>,
    /// 当前正在跑的一轮的开始时间（Unix 秒；本轮结束即清空，供 `status` 看出是否卡在一轮里）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub round_started_at: Option<i64>,
    /// 当前在跑的常驻同步程序的版本串（`aigit-multi --version`）；启动拿锁后写入，退出时清空。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub daemon_version: Option<String>,
    /// 当前在跑的常驻同步程序的进程号（Windows 无法读被排他锁住的 `daemon.lock` 时的跨平台回退）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub daemon_pid: Option<u32>,
}

impl State {
    /// 只读读取；文件不存在返回 `Ok(None)`；内容损坏按“可随时丢弃的状态文件”返回 `Ok(None)` 以便下一轮重建。
    pub fn read(path: &Path) -> Result<Option<Self>> {
        match fs::read_to_string(path) {
            Ok(text) => match serde_json::from_str::<Self>(&text) {
                Ok(st) => Ok(Some(st)),
                // state.json 约定随时可丢弃重算，损坏时视为缺失由下一轮整份重写。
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

    /// 记录一次成功的一轮：清掉离线、进行中标记与远端错误（保留对端机器单独出错列表），
    /// 并同步写入本轮结束时的主干快照（`shared_main` 与 `synced_shared`）。
    pub fn record_ok_with_snapshot(
        &mut self,
        remote: &str,
        at: i64,
        ms: u64,
        peer_errors: Vec<PeerError>,
        shared_main: Option<String>,
        synced_shared: Option<String>,
    ) {
        self.last_round = Some(LastRound {
            remote: remote.to_string(),
            at,
            ms,
            ok: true,
            error_code: None,
            error: None,
            error_since: None,
            peer_errors,
            shared_main,
            synced_shared,
        });
        self.offline_since = None;
        self.round_started_at = None;
    }

    /// 记录一次成功的一轮：清掉离线、进行中标记与远端错误（保留对端机器单独出错列表）。
    pub fn record_ok(&mut self, remote: &str, at: i64, ms: u64, peer_errors: Vec<PeerError>) {
        let synced = self.synced_shared_for(remote).map(str::to_string);
        let prev_shared = self
            .last_round
            .as_ref()
            .filter(|lr| lr.remote == remote)
            .and_then(|lr| lr.shared_main.clone());
        self.record_ok_with_snapshot(remote, at, ms, peer_errors, prev_shared, synced);
    }

    /// 记录一次连不上或超时的失败：按 `code`（`offline` / `timeout`）记错码，同远端保留 `offline_since`。
    pub fn record_unreachable(
        &mut self,
        remote: &str,
        at: i64,
        ms: u64,
        code: &str,
        message: String,
    ) {
        let same_remote = self.last_round.as_ref().is_some_and(|r| r.remote == remote);
        let (prev_shared, prev_synced) = if same_remote {
            let lr = self.last_round.as_ref().expect("checked");
            (lr.shared_main.clone(), lr.synced_shared.clone())
        } else {
            (None, None)
        };
        if !same_remote || self.offline_since.is_none() {
            self.offline_since = Some(at);
        }
        let prev_since = self.same_error_since(remote, code).unwrap_or(at);
        self.last_round = Some(LastRound {
            remote: remote.to_string(),
            at,
            ms,
            ok: false,
            error_code: Some(code.to_string()),
            error: Some(message),
            error_since: Some(prev_since),
            peer_errors: Vec::new(),
            shared_main: prev_shared,
            synced_shared: prev_synced
                .or_else(|| self.synced_shared_for(remote).map(str::to_string)),
        });
        self.round_started_at = None;
    }

    /// 记录一次离线失败：只在同一远端保留原有 `offline_since`，切换远端则重新计时。
    pub fn record_offline(&mut self, remote: &str, at: i64, ms: u64, message: String) {
        self.record_unreachable(remote, at, ms, "offline", message);
    }

    /// 记录一次非离线的失败（如 `auth`、`refs_refused`、`remote_error`、`config`、`changed`）。
    pub fn record_error(&mut self, remote: &str, at: i64, ms: u64, code: &str, message: String) {
        let same_remote = self.last_round.as_ref().is_some_and(|r| r.remote == remote);
        let (prev_shared, prev_synced) = if same_remote {
            let lr = self.last_round.as_ref().expect("checked");
            (lr.shared_main.clone(), lr.synced_shared.clone())
        } else {
            (None, None)
        };
        let prev_since = self.same_error_since(remote, code).unwrap_or(at);
        self.offline_since = None;
        self.last_round = Some(LastRound {
            remote: remote.to_string(),
            at,
            ms,
            ok: false,
            error_code: Some(code.to_string()),
            error: Some(message),
            error_since: Some(prev_since),
            peer_errors: Vec::new(),
            shared_main: prev_shared,
            synced_shared: prev_synced
                .or_else(|| self.synced_shared_for(remote).map(str::to_string)),
        });
        self.round_started_at = None;
    }

    fn same_error_since(&self, remote: &str, code: &str) -> Option<i64> {
        let prev = self.last_round.as_ref()?;
        if prev.remote == remote && prev.error_code.as_deref() == Some(code) {
            prev.error_since.or(Some(prev.at))
        } else {
            None
        }
    }

    pub fn synced_shared_for(&self, remote: &str) -> Option<&str> {
        self.synced_shared.get(remote).map(String::as_str)
    }

    pub fn set_synced_shared(&mut self, remote: &str, commit: String) {
        self.synced_shared.insert(remote.to_string(), commit);
    }

    pub fn trunk_alarm_for(&self, remote: &str) -> Option<&TrunkAlarm> {
        self.trunk_alarm.as_ref().filter(|a| a.remote == remote)
    }

    pub fn set_trunk_alarm(&mut self, remote: &str, kind: &str, text: String, at: i64) {
        let since = self
            .trunk_alarm
            .as_ref()
            .filter(|a| a.remote == remote && a.kind == kind)
            .map_or(at, |a| a.since);
        self.trunk_alarm = Some(TrunkAlarm {
            remote: remote.to_string(),
            kind: kind.to_string(),
            text,
            since,
        });
    }

    pub fn clear_trunk_alarm(&mut self, remote: &str) {
        if self
            .trunk_alarm
            .as_ref()
            .is_some_and(|a| a.remote == remote)
        {
            self.trunk_alarm = None;
        }
    }
}
