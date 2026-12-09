//! 本机这一边记的事：数据目录的 `upstream/state.db`。
//!
//! 排队请求、版本与关闭态均以两边内核为准，不再另建影子状态表；这里只记：
//! - `meta`：机器号、服务器身份、事件等待书签、合并规则指纹与最近同步时间；
//! - `want_cancel`：断网或抢锁失败时暂存的取消意图（本机内核对 `cancel_pending` 不另记状态）；
//! - `denials`：本轮对账从服务器收到的拒绝原因，供下一次 `pre-land(stage="land")` 交给本机内核；
//! - `mail`：待回报给服务器的信箱状态；
//! - `alarms`：客户端警报。

mod mail;

pub use mail::LocalMail;

use crate::Result;
use crate::alarms::{Store as AlarmStore, is_dismissible_in};
use crate::compat::LocalMailReadCompat;
use crate::db::{has_table, open_db, open_db_readonly, write_tx};
use rusqlite::{Connection, OptionalExtension, Transaction, params};
use std::collections::HashSet;
use std::path::Path;

/// 客户端唯一分叉警报格的两种取值（同一时间最多只存在一条）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DivergenceKind {
    /// 服务器主干退回了本机见过的提交。
    Rewound,
    /// 本机主干送不上去或接不住。
    MainConflict,
}

impl DivergenceKind {
    pub const ALL: [Self; 2] = [Self::Rewound, Self::MainConflict];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Rewound => "rewound",
            Self::MainConflict => "main_conflict",
        }
    }
}

/// `state.db:denials` 记录的拒绝种类。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Denial {
    /// 服务器因内容原因拒绝（冲突、hook 拒绝、版本过旧、已退回等）；本机应经 `retry` 结成 `rejected`。
    Rejected(String),
    /// 服务器已确认取消或撤回，不再要这个请求；本机应经 `cancel` 结成 `canceled`。
    Canceled,
}

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS meta(key TEXT PRIMARY KEY, value TEXT NOT NULL);
-- 断网或抢锁失败时暂存的取消意图（按确定请求号记）；联网对账完成后删除。
CREATE TABLE IF NOT EXISTS want_cancel(request_id TEXT PRIMARY KEY);
-- 本轮对账从服务器收到的拒绝或取消确认，供本机重问 pre-land 读取；条目离开活跃队列后清理。
CREATE TABLE IF NOT EXISTS denials(request_id TEXT PRIMARY KEY, reason TEXT NOT NULL, kind TEXT NOT NULL DEFAULT 'rejected');
-- 待报给服务器的信箱状态：发 mail_take 前落盘的口令（new）、正在跑的口令（taken）或尚未确认收到的结果，服务器确认收到即删。
CREATE TABLE IF NOT EXISTS mail(box_id TEXT NOT NULL DEFAULT '', id INTEGER NOT NULL,
    state TEXT NOT NULL, claim TEXT NOT NULL DEFAULT '', result TEXT NOT NULL DEFAULT '',
    updated INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY(box_id, id));
-- 警报。
CREATE TABLE IF NOT EXISTS alarms(kind TEXT PRIMARY KEY, text TEXT NOT NULL, since INTEGER NOT NULL);
";

pub struct State {
    pub db: Connection,
    pub(super) mail_compat: LocalMailReadCompat,
    denials_has_kind: bool,
}

impl State {
    pub fn open(data_dir: &Path) -> Result<Self> {
        let db = open_db(&data_dir.join("upstream").join("state.db"), SCHEMA)?;
        crate::compat::migrate_state_mail_table(&db)?;
        crate::compat::migrate_state_denials_table(&db)?;
        crate::compat::drop_legacy_state_tables(&db)?;
        crate::compat::migrate_state_alarms(&db)?;
        Ok(Self {
            db,
            mail_compat: LocalMailReadCompat::CURRENT,
            denials_has_kind: true,
        })
    }

    /// 严格只读地打开已存在的 `state.db`（不建文件、不切 WAL、不跑迁移 DDL，M1）。
    pub fn open_readonly(data_dir: &Path) -> Result<Option<Self>> {
        let Some(db) = open_db_readonly(&data_dir.join("upstream").join("state.db"))? else {
            return Ok(None);
        };
        let mail_compat = LocalMailReadCompat::probe(&db);
        let denials_has_kind = crate::compat::denials_has_kind(&db);
        Ok(Some(Self {
            db,
            mail_compat,
            denials_has_kind,
        }))
    }

    /// 写事务一律用 `BEGIN IMMEDIATE`。
    pub(crate) fn write_tx(&self) -> Result<Transaction<'_>> {
        write_tx(&self.db)
    }

    pub fn meta(&self, key: &str) -> Result<Option<String>> {
        let sql = "SELECT value FROM meta WHERE key=?1";
        Ok(self.db.query_row(sql, [key], |r| r.get(0)).optional()?)
    }

    pub fn set_meta(&self, key: &str, value: &str) -> Result<()> {
        self.db.execute(
            "INSERT INTO meta(key, value) VALUES(?1, ?2) ON CONFLICT(key) DO UPDATE SET value=excluded.value",
            [key, value],
        )?;
        Ok(())
    }

    pub fn delete_meta(&self, key: &str) -> Result<()> {
        self.db.execute("DELETE FROM meta WHERE key=?1", [key])?;
        Ok(())
    }

    pub fn seq(&self, key: &str) -> Result<i64> {
        Ok(self.meta(key)?.and_then(|v| v.parse().ok()).unwrap_or(0))
    }

    /// 记下某条排队请求的待确认取消意图（断网或抢锁失败时写，联网对账后删）。
    pub fn note_want_cancel(&self, request_id: &str) -> Result<()> {
        let tx = self.write_tx()?;
        tx.execute(
            "INSERT OR IGNORE INTO want_cancel(request_id) VALUES(?1)",
            [request_id],
        )?;
        tx.commit()?;
        Ok(())
    }

    pub fn has_want_cancel(&self, request_id: &str) -> Result<bool> {
        if !has_table(&self.db, "want_cancel")? {
            return Ok(false);
        }
        Ok(self
            .db
            .query_row(
                "SELECT 1 FROM want_cancel WHERE request_id=?1",
                [request_id],
                |_| Ok(()),
            )
            .optional()?
            .is_some())
    }

    pub fn clear_want_cancel(&self, request_id: &str) -> Result<()> {
        let tx = self.write_tx()?;
        tx.execute("DELETE FROM want_cancel WHERE request_id=?1", [request_id])?;
        tx.commit()?;
        Ok(())
    }

    pub fn want_cancels(&self) -> Result<Vec<String>> {
        if !has_table(&self.db, "want_cancel")? {
            return Ok(vec![]);
        }
        let mut stmt = self
            .db
            .prepare("SELECT request_id FROM want_cancel ORDER BY request_id")?;
        let rows = stmt.query_map([], |r| r.get(0))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// 记下服务器对某条排队请求的内容拒绝原因，供本机重问 `pre-land(stage="land")` 读取。
    pub fn set_denial(&self, request_id: &str, reason: &str) -> Result<()> {
        let tx = self.write_tx()?;
        tx.execute(
            "INSERT INTO denials(request_id, reason, kind) VALUES(?1, ?2, 'rejected')
             ON CONFLICT(request_id) DO UPDATE SET reason=excluded.reason, kind='rejected'",
            params![request_id, reason],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// 记下服务器已确认取消/撤回该请求，供本机 `pre-land(stage="cancel")` 放行并阻止阶段 B 重送。
    pub fn set_canceled_denial(&self, request_id: &str) -> Result<()> {
        let tx = self.write_tx()?;
        tx.execute(
            "INSERT INTO denials(request_id, reason, kind) VALUES(?1, '', 'canceled')
             ON CONFLICT(request_id) DO UPDATE SET reason='', kind='canceled'",
            [request_id],
        )?;
        tx.commit()?;
        Ok(())
    }

    pub fn denial(&self, request_id: &str) -> Result<Option<Denial>> {
        if !has_table(&self.db, "denials")? {
            return Ok(None);
        }
        if self.denials_has_kind {
            let row: Option<(String, String)> = self
                .db
                .query_row(
                    "SELECT kind, reason FROM denials WHERE request_id=?1",
                    [request_id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            return Ok(row.map(|(kind, reason)| {
                if kind == "canceled" {
                    Denial::Canceled
                } else {
                    Denial::Rejected(reason)
                }
            }));
        }
        let reason: Option<String> = self
            .db
            .query_row(
                "SELECT reason FROM denials WHERE request_id=?1",
                [request_id],
                |r| r.get(0),
            )
            .optional()?;
        Ok(reason.map(Denial::Rejected))
    }

    /// 唯一判定“这个本机排队请求是否已被服务器拒收或取消”的函数：
    /// 阶段 B、`pre-land(land)`、取消（`pre_land_cancel`）与 `status` 共用。
    pub fn denial_for(
        &self,
        machine_id: &str,
        ask: &crate::up::LocalAsk,
    ) -> Result<Option<Denial>> {
        self.denial(&ask.request_id(machine_id))
    }

    pub fn clear_denial(&self, request_id: &str) -> Result<()> {
        let tx = self.write_tx()?;
        tx.execute("DELETE FROM denials WHERE request_id=?1", [request_id])?;
        tx.commit()?;
        Ok(())
    }

    /// 清理已经离开本机活跃队列的临时 `denials` 交接行。
    pub fn prune_denials(&self, keep_rids: &HashSet<String>) -> Result<()> {
        let existing: Vec<String> = {
            let mut stmt = self.db.prepare("SELECT request_id FROM denials")?;
            let rows = stmt.query_map([], |r| r.get(0))?;
            rows.collect::<rusqlite::Result<_>>()?
        };
        let stale: Vec<&str> = existing
            .iter()
            .filter(|rid| !keep_rids.contains(rid.as_str()))
            .map(String::as_str)
            .collect();
        if stale.is_empty() {
            return Ok(());
        }
        let tx = self.write_tx()?;
        for rid in stale {
            tx.execute("DELETE FROM denials WHERE request_id=?1", [rid])?;
        }
        tx.commit()?;
        Ok(())
    }

    /// 统一作废按服务器（或本机旧中心）记下的缓存，避免身份变化后混用旧状态。
    pub fn invalidate_caches(
        &self,
        clear_local_seq: bool,
        keep_mail_box: Option<&str>,
    ) -> Result<()> {
        let tx = self.write_tx()?;
        tx.execute_batch(
            "DELETE FROM denials;
             DELETE FROM meta WHERE key IN ('server_seq', 'queue_checked', 'upstream_merge_rules');
             DELETE FROM alarms WHERE kind = 'merge_rules_mismatch' OR kind LIKE 'server_closed:%';",
        )?;
        for kind in DivergenceKind::ALL {
            tx.execute("DELETE FROM alarms WHERE kind = ?1", [kind.as_str()])?;
        }
        if clear_local_seq {
            tx.execute("DELETE FROM want_cancel", [])?;
            tx.execute("DELETE FROM meta WHERE key = 'local_seq'", [])?;
        }
        match keep_mail_box {
            Some(box_id) if !box_id.is_empty() => {
                tx.execute("DELETE FROM mail WHERE box_id != ?1", [box_id])?;
            }
            _ => {
                tx.execute("DELETE FROM mail", [])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    pub fn alarm(&self, kind: &str, text: &str, since: i64) -> Result<()> {
        self.db.execute(
            "INSERT INTO alarms(kind, text, since) VALUES(?1, ?2, ?3) ON CONFLICT(kind) DO UPDATE SET text=excluded.text",
            params![kind, text, since],
        )?;
        Ok(())
    }

    pub fn clear_alarm(&self, kind: &str) -> Result<()> {
        self.delete_alarm(kind)?;
        Ok(())
    }

    pub fn delete_alarm(&self, kind: &str) -> Result<bool> {
        Ok(self
            .db
            .execute("DELETE FROM alarms WHERE kind=?1", [kind])?
            > 0)
    }

    pub fn has_alarm(&self, kind: &str) -> Result<bool> {
        Ok(self
            .db
            .query_row("SELECT 1 FROM alarms WHERE kind=?1", [kind], |r| {
                r.get::<_, i64>(0)
            })
            .optional()?
            .is_some())
    }

    /// 记客户端分叉警报（唯一一格）：写入 `kind`，同时清掉另一种分叉警报。
    pub fn set_divergence(&self, kind: DivergenceKind, text: &str, since: i64) -> Result<()> {
        let tx = self.write_tx()?;
        for other in DivergenceKind::ALL {
            if other != kind {
                tx.execute("DELETE FROM alarms WHERE kind=?1", [other.as_str()])?;
            }
        }
        tx.execute(
            "INSERT INTO alarms(kind, text, since) VALUES(?1, ?2, ?3) ON CONFLICT(kind) DO UPDATE SET text=excluded.text",
            params![kind.as_str(), text, since],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// 清掉客户端分叉警报（不论当前是哪种）。
    pub fn clear_divergence(&self) -> Result<()> {
        let tx = self.write_tx()?;
        for kind in DivergenceKind::ALL {
            tx.execute("DELETE FROM alarms WHERE kind=?1", [kind.as_str()])?;
        }
        tx.commit()?;
        Ok(())
    }

    /// 查客户端现在有没有分叉警报、是哪种。
    pub fn divergence(&self) -> Result<Option<DivergenceKind>> {
        for kind in DivergenceKind::ALL {
            if self.has_alarm(kind.as_str())? {
                return Ok(Some(kind));
            }
        }
        Ok(None)
    }

    /// 按警报清单删掉所有本机一次性警报，返回实际清除的 `kind` 列表。
    pub fn dismiss_one_shot_all(&self) -> Result<Vec<String>> {
        let tx = self.write_tx()?;
        let kinds: Vec<String> = {
            let mut stmt = tx.prepare("SELECT kind FROM alarms ORDER BY kind")?;
            let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
            rows.collect::<rusqlite::Result<Vec<_>>>()?
                .into_iter()
                .filter(|k| is_dismissible_in(k, AlarmStore::ClientDb))
                .collect()
        };
        for kind in &kinds {
            tx.execute("DELETE FROM alarms WHERE kind=?1", [kind])?;
        }
        tx.commit()?;
        Ok(kinds)
    }

    pub fn alarms(&self) -> Result<Vec<(String, String, i64)>> {
        let mut stmt = self
            .db
            .prepare("SELECT kind, text, since FROM alarms ORDER BY kind")?;
        let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }
}
