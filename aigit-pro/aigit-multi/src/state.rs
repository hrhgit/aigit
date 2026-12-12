//! `<数据目录>/multi/state.json`：可随时丢弃重算的运行记录。
//!
//! 丢掉这份文件不影响主干与版本正确性；唯一特例是 `synced_shared` 丢了会回退到远端本机现状单，
//! 若两处都没有则退到 `merge-base`（此时认不出刚发生过的强推改写）。

use crate::Result;
use aigit_plugin_kit::fsutil;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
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
    #[serde(default)]
    pub site: String,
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

/// 上一轮的摘要记录（只记真实同步轮与中心连不上的结果，不被配置写坏覆写；
/// 供 `status.last_round` 与按远端过滤的 `auth`/`refs_refused`/`remote_error`/`peer_error`/`center` 警报使用）。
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

/// 主干这一步停下时记下的阻断警报（`main_conflict`；`remote_rewritten` 改为 `status` 现算；版本照推照收）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrunkAlarm {
    pub remote: String,
    pub kind: String,
    pub text: String,
    pub since: i64,
}

/// 常驻运行中读配置失败的记录（独立于 `last_round`，不覆盖真实同步轮的结果）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConfigError {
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
    /// 按远端名记下连续离线的起点（Unix 秒；该远端成功连上或非离线失败后清空）。
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub offline_since: BTreeMap<String, i64>,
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
    /// 主干这一步停下时挂出的 `main_conflict` 警报。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trunk_alarm: Option<TrunkAlarm>,
    /// 常驻运行中读配置失败的记录（独立于 `last_round`，供 `alarms` 现算 `config` 警报）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub config_error: Option<ConfigError>,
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

/// 过渡兼容旧版 `state.json` 读取（全包唯一兼容入口）：
/// 1. 旧版顶层 `offline_since` 为单值整数或 `null`（而非按远端分桶的映射）时，挂到 `last_round.remote` 下或清空；
/// 2. 旧版没有 `config_error` 字段而复用 `last_round.error_code == "config"` 时，提取为独立 `config_error`；
/// 3. 旧版 `fingerprint` 缺少 `site` 时按默认空串读入，下一轮自然刷新。
///
/// 删除条件：所有机器升级到本版本并至少写盘过一次新版 `state.json`（或下一大版本清理兼容层）后删除。
fn parse_state_json(text: &str) -> std::result::Result<State, serde_json::Error> {
    let mut val: Value = serde_json::from_str(text)?;
    if let Some(obj) = val.as_object_mut() {
        migrate_legacy_offline_since(obj);
        migrate_legacy_config_error(obj);
    }
    serde_json::from_value(val)
}

fn migrate_legacy_offline_since(obj: &mut Map<String, Value>) {
    match obj.get("offline_since") {
        Some(Value::Null) => {
            obj.insert("offline_since".to_string(), Value::Object(Map::new()));
        }
        Some(Value::Number(n)) if n.is_i64() => {
            let ts = n.clone();
            let remote = obj
                .get("last_round")
                .and_then(|lr| lr.get("remote"))
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            let mut map = Map::new();
            if let Some(r) = remote {
                map.insert(r, Value::Number(ts));
            }
            obj.insert("offline_since".to_string(), Value::Object(map));
        }
        _ => {}
    }
}

fn migrate_legacy_config_error(obj: &mut Map<String, Value>) {
    if obj.get("config_error").is_some_and(|v| !v.is_null()) {
        return;
    }
    let Some(lr) = obj.get("last_round").and_then(Value::as_object) else {
        return;
    };
    if lr.get("error_code").and_then(Value::as_str) != Some("config") {
        return;
    }
    let text = lr
        .get("error")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let since = lr
        .get("error_since")
        .and_then(Value::as_i64)
        .or_else(|| lr.get("at").and_then(Value::as_i64))
        .unwrap_or(0);
    obj.insert(
        "config_error".to_string(),
        serde_json::json!({"text": text, "since": since}),
    );
}

impl State {
    /// 只读读取；文件不存在返回 `Ok(None)`；内容损坏按“可随时丢弃的状态文件”返回 `Ok(None)` 以便下一轮重建。
    pub fn read(path: &Path) -> Result<Option<Self>> {
        match fs::read_to_string(path) {
            Ok(text) => match parse_state_json(&text) {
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
        self.offline_since.remove(remote);
        self.round_started_at = None;
    }

    /// 记录一次成功的一轮：清掉离线、进行中标记与远端错误（保留对端机器单独出错列表）。
    pub fn record_ok(&mut self, remote: &str, at: i64, ms: u64, peer_errors: Vec<PeerError>) {
        let synced = self.synced_shared_for(remote).map(str::to_string);
        let prev_shared = self
            .last_round_for(remote)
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
        self.record_failure(remote, at, ms, code, message, true);
    }

    /// 记录一次离线失败：按远端保留原有 `offline_since`，切换远端互不覆盖。
    pub fn record_offline(&mut self, remote: &str, at: i64, ms: u64, message: String) {
        self.record_unreachable(remote, at, ms, "offline", message);
    }

    /// 记录一次非离线的失败（如 `auth`、`refs_refused`、`remote_error`、`center`、`changed`）。
    pub fn record_error(&mut self, remote: &str, at: i64, ms: u64, code: &str, message: String) {
        self.record_failure(remote, at, ms, code, message, false);
    }

    fn record_failure(
        &mut self,
        remote: &str,
        at: i64,
        ms: u64,
        code: &str,
        message: String,
        unreachable: bool,
    ) {
        let prev = self.last_round_for(remote);
        let (prev_shared, prev_synced) = prev
            .map(|lr| (lr.shared_main.clone(), lr.synced_shared.clone()))
            .unwrap_or((None, None));
        if unreachable {
            self.offline_since.entry(remote.to_string()).or_insert(at);
        } else {
            self.offline_since.remove(remote);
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

    fn same_error_since(&self, remote: &str, code: &str) -> Option<i64> {
        let prev = self.last_round_for(remote)?;
        if prev.error_code.as_deref() == Some(code) {
            prev.error_since.or(Some(prev.at))
        } else {
            None
        }
    }

    /// 取属于指定远端的上一轮记录（切换远端后旧远端记录不串过来）。
    pub fn last_round_for(&self, remote: &str) -> Option<&LastRound> {
        self.last_round.as_ref().filter(|lr| lr.remote == remote)
    }

    /// 取属于指定远端的连续离线起点。
    pub fn offline_since_for(&self, remote: &str) -> Option<i64> {
        self.offline_since.get(remote).copied()
    }

    /// 记下运行中读配置失败的错误（已存在时保留最初 `since`，不动 `last_round`）。
    pub fn set_config_error(&mut self, text: String, at: i64) {
        let since = self.config_error.as_ref().map_or(at, |c| c.since);
        self.config_error = Some(ConfigError { text, since });
    }

    /// 清除运行中读配置失败的错误，返回之前是否存在。
    pub fn clear_config_error(&mut self) -> bool {
        self.config_error.take().is_some()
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn offline_since_is_tracked_per_remote_across_switches() {
        let mut st = State::default();
        st.record_offline("origin", 100, 10, "down".into());
        assert_eq!(st.offline_since_for("origin"), Some(100));
        assert_eq!(st.offline_since_for("backup"), None);

        // 切到 backup 跑通一轮：只清 backup，保留 origin 的离线起点。
        st.record_ok("backup", 200, 5, Vec::new());
        assert_eq!(st.offline_since_for("backup"), None);
        assert_eq!(st.offline_since_for("origin"), Some(100));

        // 切回 origin 再次超时：保留最初的 100。
        st.record_unreachable("origin", 300, 20, "timeout", "timed out".into());
        assert_eq!(st.offline_since_for("origin"), Some(100));

        // origin 恢复后清空。
        st.record_ok("origin", 400, 8, Vec::new());
        assert_eq!(st.offline_since_for("origin"), None);
    }

    #[test]
    fn config_error_is_independent_of_last_round_and_preserves_since() {
        let mut st = State::default();
        st.record_ok("origin", 100, 42, Vec::new());
        st.set_config_error("bad pollInterval".into(), 110);
        st.set_config_error("still bad".into(), 150);
        assert_eq!(
            st.config_error,
            Some(ConfigError {
                text: "still bad".into(),
                since: 110,
            })
        );
        // 真实同步轮成功写入 last_round 时不冲掉 config_error。
        st.record_ok("origin", 200, 33, Vec::new());
        assert_eq!(st.last_round_for("origin").unwrap().ms, 33);
        assert!(st.last_round_for("origin").unwrap().ok);
        assert_eq!(st.config_error.as_ref().unwrap().since, 110);

        assert!(st.clear_config_error());
        assert!(!st.clear_config_error());
        assert_eq!(st.config_error, None);
    }

    #[test]
    fn legacy_state_json_migrates_offline_since_config_error_and_missing_site() {
        let old_offline = r#"{
            "last_round": {"remote": "origin", "at": 500, "ms": 12, "ok": false, "error_code": "offline", "error": "net"},
            "offline_since": 450,
            "fingerprint": {
                "last_event": 3, "branch": "main", "main": "aaa", "merge_rules": "r",
                "machine_name": "m1", "remote": "origin", "versions": true, "keep_days": 14,
                "remote_main": "aaa", "remote_machines": {}
            }
        }"#;
        let st1 = parse_state_json(old_offline).expect("parse legacy offline_since");
        assert_eq!(st1.offline_since_for("origin"), Some(450));
        assert_eq!(st1.offline_since_for("other"), None);
        assert_eq!(st1.config_error, None);
        assert_eq!(st1.fingerprint.as_ref().unwrap().site, "");

        let old_null_and_cfg = r#"{
            "last_round": {"remote": "origin", "at": 600, "ms": 0, "ok": false, "error_code": "config", "error": "bad key", "error_since": 580},
            "offline_since": null
        }"#;
        let st2 = parse_state_json(old_null_and_cfg).expect("parse legacy config + null offline");
        assert!(st2.offline_since.is_empty());
        assert_eq!(
            st2.config_error,
            Some(ConfigError {
                text: "bad key".into(),
                since: 580,
            })
        );
    }
}
