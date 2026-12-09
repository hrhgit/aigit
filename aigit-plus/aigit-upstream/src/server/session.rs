//! 单一连接会话状态、随机滞留会话号核对与并发双会话锁。
//!
//! 一条连接只维护一份 [`ConnSession`]（供 `server` 与 `serve` 后台事件/信箱监听线程共用），
//! `serve` 不再另维护外层 `Session` 或反解析回答 JSON。

use super::{Server, fail};
use crate::Result;
use crate::server_state::ServerState;
use aigit_plugin_kit::fsutil::{FileLock, try_lock_exclusive, wait_backoff};
use serde_json::{Value, json};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::Duration;

const SESSION_LOCK_WAIT: Duration = Duration::from_millis(90);
const SESSION_LOCK_INITIAL: Duration = Duration::from_millis(5);
const SESSION_LOCK_MAX_STEP: Duration = Duration::from_millis(30);

/// 一条服务器连接持有的唯一会话状态：由服务器 `hello` 确立，`serve` 推送线程共用。
#[derive(Debug, Default)]
pub struct ConnSession {
    pub machine: String,
    pub session_id: Option<String>,
    /// 本连接持有的机器会话独占锁（`<data_dir>/upstream/sessions/<machine>.lock`），
    /// 随连接断开自动释放，用于抓住同主机名、同路径拷贝同时开着两个会话的情形。
    session_lock: Option<FileLock>,
    /// 当前会话看到的服务器信箱标识（供 `serve::watch_mail` 感知换箱）。
    pub mail_box: Option<String>,
    /// 本连接事件监听游标（由 `hello` 与 `serve::watch_events` 单调推进）。
    pub since: Option<i64>,
    /// 已推过或客户端已读/已取的信件号（避免 `watch_mail` 重复推送导致 0ms 重跑）。
    pub told_mail: HashSet<i64>,
}

impl Clone for ConnSession {
    /// 克隆只读会话快照（仅复制 `machine`/`session_id`，不转移连接锁），供模拟测试重放迟到写。
    fn clone(&self) -> Self {
        Self {
            machine: self.machine.clone(),
            session_id: self.session_id.clone(),
            session_lock: None,
            mail_box: self.mail_box.clone(),
            since: self.since,
            told_mail: self.told_mail.clone(),
        }
    }
}

impl ConnSession {
    /// 本连接是否已通过 `hello` 建立了有效会话。
    pub fn has_session(&self) -> bool {
        self.session_id.as_deref().is_some_and(|s| !s.is_empty()) && !self.machine.is_empty()
    }

    /// 断开连接时释放会话排他锁，保留 `(machine, session_id)` 供模拟测试投递晚到包。
    pub fn disconnect(&mut self) {
        self.session_lock = None;
    }

    /// `hello` 成功建立或推进会话时一次更新全部连接状态：
    /// - `since` 单调往前走，同机 `hello` 带的旧序号不回拨（仅换机或服务器事件号倒退时重设）；
    /// - `told_mail` 只在换机器或换信箱时清空，同连接重复 `hello` 不清。
    pub(super) fn on_hello(
        &mut self,
        machine: &str,
        session_id: String,
        new_lock: Option<FileLock>,
        mail_box: Option<String>,
        req_since: Option<i64>,
        last_event: Option<i64>,
    ) {
        let switched = self.machine != machine;
        if switched {
            self.session_lock = None;
        }
        if let Some(lock) = new_lock {
            self.session_lock = Some(lock);
        }
        if switched || self.mail_box != mail_box {
            self.told_mail.clear();
        }
        self.machine = machine.to_string();
        self.session_id = Some(session_id);
        self.mail_box = mail_box;
        let asked_since = req_since.or(last_event).unwrap_or(0);
        let server_rewound = self
            .since
            .zip(last_event)
            .is_some_and(|(cur, last)| last < cur);
        self.since = Some(if switched || server_rewound {
            asked_since
        } else {
            self.since.map_or(asked_since, |cur| cur.max(asked_since))
        });
    }

    /// 记录本连接 `op:"mail"` 已返回给客户端的信件号与信箱标识。
    pub(super) fn note_mail_listed(
        &mut self,
        mail_box: Option<String>,
        ids: impl IntoIterator<Item = i64>,
    ) {
        if self.mail_box != mail_box {
            self.told_mail.clear();
            self.mail_box = mail_box;
        }
        self.told_mail.extend(ids);
    }

    /// 记录本连接已 `mail_take` 的信件号。
    pub(super) fn note_mail_taken(&mut self, id: i64) {
        self.told_mail.insert(id);
    }

    /// 释放本连接已 `mail_done` 回报完的信件号。
    pub(super) fn note_mail_done(&mut self, id: i64) {
        self.told_mail.remove(&id);
    }
}

fn safe_machine_file_stem(machine_id: &str) -> String {
    machine_id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

pub(super) fn session_lock_path(data_dir: &Path, machine_id: &str) -> PathBuf {
    data_dir
        .join("upstream")
        .join("sessions")
        .join(format!("{}.lock", safe_machine_file_stem(machine_id)))
}

/// 每台机器一把跨进程阻塞写锁：把该机器的要会话操作（从会话检查到写完）和 `hello` 换会话串行化。
pub(super) fn write_lock_path(data_dir: &Path, machine_id: &str) -> PathBuf {
    data_dir
        .join("upstream")
        .join("sessions")
        .join(format!("{}.write.lock", safe_machine_file_stem(machine_id)))
}

impl Server {
    /// 核对当前连接的随机会话号：当且仅当非空且等于 `server.db` 登记值才有效，
    /// 缺失、过期、`server.db` 丢失重建或 `machine forget` 后重连一律拒绝（Lean 第 25 条）。
    pub(super) fn check_session(&self, conn: &ConnSession) -> Result<Option<Value>> {
        let (Some(session_id), false) = (
            conn.session_id.as_deref().filter(|s| !s.is_empty()),
            conn.machine.is_empty(),
        ) else {
            return Ok(Some(fail(
                "stale_session",
                "请求缺少有效会话（请先发 hello 建立会话）",
            )));
        };
        let Some(st) = ServerState::open_readonly(&self.git.data_dir)? else {
            return Ok(Some(fail(
                "stale_session",
                "服务器会话记录不存在，请重新 hello 建立会话",
            )));
        };
        match st.current_session(&conn.machine)? {
            Some(cur) if session_id == cur => Ok(None),
            Some(cur) => {
                let mut v = fail(
                    "stale_session",
                    format!(
                        "会话已过期（当前会话 {}，收到 {}），旧连接的请求已拒绝",
                        aigit_plugin_kit::short_id(&cur),
                        aigit_plugin_kit::short_id(session_id),
                    ),
                );
                v["data"] = json!({"session": session_id, "current": cur, "machine": conn.machine});
                Ok(Some(v))
            }
            None => Ok(Some(fail(
                "stale_session",
                "服务器会话记录不存在，请重新 hello 建立会话",
            ))),
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn register_client_on_hello(
        &self,
        conn: &ConnSession,
        st: &ServerState,
        server_machine: Option<&str>,
        client_machine: &str,
        client_site: &str,
        has_daemon: bool,
        req_instance: &str,
    ) -> Result<std::result::Result<Option<FileLock>, Value>> {
        let short = aigit_plugin_kit::short_id(client_machine);
        if server_machine == Some(client_machine) {
            let srv_text = format!(
                "机器号 {short} 与服务器中心相同（来自 {client_site}），已拒绝同步；请清理重复仓库的 .git/aigit/ 并重建中心，处理后运行 aigit upstream dismiss duplicate_machine:{client_machine}"
            );
            st.alarm(
                &format!("duplicate_machine:{client_machine}"),
                &srv_text,
                aigit_plugin_kit::now(),
            )?;
            return Ok(Err(fail(
                "duplicate_machine",
                format!(
                    "本机机器号 {short} 与服务器中心相同（疑似拷贝了 .git/aigit/state.db），拒绝同步。\
                     请不要跨机拷贝 .git/aigit/；在重复的仓库删掉 .git/aigit/ 后重新 git clone 并各自运行 aigit init 重建中心"
                ),
            )));
        }
        let acquired_lock = match self.acquire_or_check_session_lock(
            conn,
            st,
            client_machine,
            client_site,
            req_instance,
        )? {
            Ok(lock) => lock,
            Err(rejected) => return Ok(Err(rejected)),
        };
        if !client_site.is_empty()
            && let Some(known_site) =
                st.check_or_record_machine(client_machine, client_site, has_daemon)?
        {
            let srv_text = format!(
                "机器号 {short} 在 {known_site} 和 {client_site} 之间来回切换，已拒绝同步；请清理重复仓库的 .git/aigit/ 并重建中心，处理后运行 aigit upstream dismiss duplicate_machine:{client_machine}"
            );
            st.alarm(
                &format!("duplicate_machine:{client_machine}"),
                &srv_text,
                aigit_plugin_kit::now(),
            )?;
            let mut v = fail(
                "duplicate_machine",
                format!(
                    "机器号 {short} 在两个仓库位置（{known_site} 与 {client_site}）之间来回切换：\
                     两台机器不能共用同一个机器号（疑似拷贝了 .git/aigit/state.db），拒绝同步。\
                     请不要跨机拷贝 .git/aigit/；在重复的仓库删掉 .git/aigit/ 后重新 git clone 并各自运行 aigit init 重建中心"
                ),
            );
            v["data"] = json!({
                "machine": client_machine,
                "known_site": known_site,
                "site": client_site,
            });
            return Ok(Err(v));
        }
        Ok(Ok(acquired_lock))
    }

    fn acquire_or_check_session_lock(
        &self,
        conn: &ConnSession,
        st: &ServerState,
        client_machine: &str,
        client_site: &str,
        req_instance: &str,
    ) -> Result<std::result::Result<Option<FileLock>, Value>> {
        if conn.machine == client_machine && conn.session_lock.is_some() {
            return Ok(Ok(None));
        }
        let lock_path = session_lock_path(&self.git.data_dir, client_machine);
        enum LockOutcome {
            Acquired(FileLock),
            SameOwner,
        }
        // 短等正在收尾退出的旧 `serve` 放锁（如 ssh 刚断），避免刚断开重连被误判并发双会话。
        let outcome = wait_backoff(
            SESSION_LOCK_WAIT,
            SESSION_LOCK_INITIAL,
            SESSION_LOCK_MAX_STEP,
            || -> Result<Option<LockOutcome>> {
                if let Some(lock) = try_lock_exclusive(&lock_path)? {
                    return Ok(Some(LockOutcome::Acquired(lock)));
                }
                let holder = st.current_session_instance(client_machine)?;
                let same_owner =
                    !req_instance.is_empty() && holder.as_deref() == Some(req_instance);
                let legacy_empty = crate::compat::allow_legacy_empty_session_instance(
                    holder.as_deref(),
                    req_instance,
                );
                if same_owner || legacy_empty {
                    return Ok(Some(LockOutcome::SameOwner));
                }
                Ok(None)
            },
        )?;
        match outcome {
            Some(LockOutcome::Acquired(lock)) => return Ok(Ok(Some(lock))),
            Some(LockOutcome::SameOwner) => return Ok(Ok(None)),
            None => {}
        }
        let short = aigit_plugin_kit::short_id(client_machine);
        let srv_text = format!(
            "机器号 {short} 同时开着两个活跃会话（来自 {client_site}），疑似拷贝了 .git/aigit/，已拒绝同步；请清理重复仓库的 .git/aigit/ 并重建中心，处理后运行 aigit upstream dismiss duplicate_machine:{client_machine}"
        );
        st.alarm(
            &format!("duplicate_machine:{client_machine}"),
            &srv_text,
            aigit_plugin_kit::now(),
        )?;
        let mut v = fail(
            "duplicate_machine",
            format!(
                "机器号 {short} 已有另一个活跃会话连着服务器（来自 {client_site}）：\
                 同一个机器号不能同时开两个会话（疑似拷贝了 .git/aigit/state.db），拒绝同步。\
                 请不要跨机拷贝 .git/aigit/；在重复的仓库删掉 .git/aigit/ 后重新 git clone 并各自运行 aigit init 重建中心"
            ),
        );
        v["data"] = json!({
            "machine": client_machine,
            "site": client_site,
            "reason": "concurrent_session",
        });
        Ok(Err(v))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn conn_session_advances_since_and_tracks_told_mail() {
        let mut conn = ConnSession::default();
        assert!(!conn.has_session());

        conn.on_hello("m1", "s3".into(), None, Some("b1".into()), None, Some(42));
        assert!(conn.has_session());
        assert_eq!(conn.machine, "m1");
        assert_eq!(conn.since, Some(42));
        conn.note_mail_listed(Some("b1".into()), [7]);
        assert!(conn.told_mail.contains(&7));

        // 模拟 watch_events 推进游标到 50，再同机同信箱 hello 带旧 since=45：
        // since 不得回拨，told_mail 不得清空。
        conn.since = Some(50);
        conn.on_hello(
            "m1",
            "s4".into(),
            None,
            Some("b1".into()),
            Some(45),
            Some(50),
        );
        assert_eq!(conn.since, Some(50), "hello 旧 since 不得把游标拨回去");
        assert!(
            conn.told_mail.contains(&7),
            "同会话同信箱 hello 不得清 told_mail"
        );

        conn.note_mail_done(7);
        assert!(!conn.told_mail.contains(&7));

        // 换信箱时清 told_mail。
        conn.note_mail_taken(9);
        assert!(conn.told_mail.contains(&9));
        conn.on_hello(
            "m1",
            "s5".into(),
            None,
            Some("b2".into()),
            Some(50),
            Some(50),
        );
        assert!(conn.told_mail.is_empty());

        // 服务器事件号倒退时重设 since。
        conn.on_hello("m1", "s6".into(), None, Some("b2".into()), Some(3), Some(5));
        assert_eq!(conn.since, Some(3));
    }
}
