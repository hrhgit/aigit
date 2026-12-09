//! 本机这一边记的事：数据目录的 `upstream/state.db`。
//!
//! 本机服务、一次性同步和落地前程序是不同的进程，都用这个库。每一步先记下
//! “要做什么”，做完再记“做完了”；读事件的位置在记下要做的事之后才往前移。
//! 所以进程在哪一步被杀掉，下一次都从库里接着做，不丢；做过的事做第二遍
//! 也一样（请求都带请求号）。

mod mail;
mod migrate;
mod requests;

pub use mail::LocalMail;
pub use requests::{Ask, Request, Superseded};

use crate::Result;
use crate::db::{has_column, open_db, open_db_readonly};
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use std::path::Path;

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS meta(key TEXT PRIMARY KEY, value TEXT NOT NULL);
-- 本机改动有了新的版本或关了，要往上送。
CREATE TABLE IF NOT EXISTS up_dirty(change TEXT PRIMARY KEY);
-- 每个本机改动上次送到服务器的那一版，关了没有，最近一次因撤回重新打开的本地事件号。
CREATE TABLE IF NOT EXISTS sent(change TEXT PRIMARY KEY, version TEXT NOT NULL, closed INTEGER NOT NULL DEFAULT 0, reopen_seq INTEGER NOT NULL DEFAULT 0);
-- 本机的落地/撤回/退回请求：本机队列的号、改动、版本、撤回目标、发起人，在服务器上的号和结果。
CREATE TABLE IF NOT EXISTS requests(entry INTEGER PRIMARY KEY, change TEXT NOT NULL, version TEXT NOT NULL,
    state TEXT NOT NULL, server_entry INTEGER, reason TEXT NOT NULL DEFAULT '', updated INTEGER NOT NULL,
    reverts TEXT NOT NULL DEFAULT '', rollback_to TEXT NOT NULL DEFAULT '', who TEXT NOT NULL DEFAULT '');
-- 被本机原位换掉或送出未获答复后取消、要到服务器上取消的旧排队请求。
CREATE TABLE IF NOT EXISTS superseded(id INTEGER PRIMARY KEY AUTOINCREMENT, change TEXT NOT NULL,
    version TEXT NOT NULL, server_entry INTEGER,
    reverts TEXT NOT NULL DEFAULT '', rollback_to TEXT NOT NULL DEFAULT '',
    local_entry INTEGER NOT NULL DEFAULT 0, created INTEGER NOT NULL DEFAULT 0);
-- 别的机器的改动有了新的版本或关了，要拿进本机中心。
CREATE TABLE IF NOT EXISTS down_dirty(change TEXT PRIMARY KEY);
-- 每个别的机器的改动已经拿进本机的那一版（服务器上的第几版）。
CREATE TABLE IF NOT EXISTS imported(change TEXT PRIMARY KEY, version TEXT NOT NULL, seq INTEGER NOT NULL, closed INTEGER NOT NULL DEFAULT 0);
-- 待报给服务器的信箱状态：正在跑的口令（taken）或尚未确认收到的结果，服务器确认收到即删。
CREATE TABLE IF NOT EXISTS mail(box_id TEXT NOT NULL DEFAULT '', id INTEGER NOT NULL,
    state TEXT NOT NULL, claim TEXT NOT NULL DEFAULT '', result TEXT NOT NULL DEFAULT '',
    updated INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY(box_id, id));
-- 警报。
CREATE TABLE IF NOT EXISTS alarms(kind TEXT PRIMARY KEY, text TEXT NOT NULL, since INTEGER NOT NULL);
";

pub struct State {
    pub db: Connection,
    pub(super) has_req_extras: bool,
    pub(super) has_mail_box: bool,
    pub(super) has_mail_claim: bool,
    pub(super) has_mail_reported: bool,
}

impl State {
    pub fn open(data_dir: &Path) -> Result<Self> {
        let db = open_db(&data_dir.join("upstream").join("state.db"), SCHEMA)?;
        migrate::migrate(&db)?;
        Ok(Self {
            db,
            has_req_extras: true,
            has_mail_box: true,
            has_mail_claim: true,
            has_mail_reported: false,
        })
    }

    /// 严格只读地打开已存在的 `state.db`（不建文件、不切 WAL、不跑迁移 DDL，M1）。
    pub fn open_readonly(data_dir: &Path) -> Result<Option<Self>> {
        let Some(db) = open_db_readonly(&data_dir.join("upstream").join("state.db"))? else {
            return Ok(None);
        };
        let has_req_extras = has_column(&db, "requests", "reverts").unwrap_or(false)
            && has_column(&db, "requests", "rollback_to").unwrap_or(false)
            && has_column(&db, "requests", "who").unwrap_or(false);
        let has_mail_box = has_column(&db, "mail", "box_id").unwrap_or(false);
        let has_mail_claim = has_column(&db, "mail", "claim").unwrap_or(false);
        let has_mail_reported = has_column(&db, "mail", "reported").unwrap_or(false);
        Ok(Some(Self {
            db,
            has_req_extras,
            has_mail_box,
            has_mail_claim,
            has_mail_reported,
        }))
    }

    /// 写事务一律用 `BEGIN IMMEDIATE`：先拿写锁再读，避免 `DEFERRED` 升级锁时绕过
    /// `busy_timeout` 直接报 `SQLITE_BUSY`。
    pub(crate) fn write_tx(&self) -> Result<Transaction<'_>> {
        Ok(Transaction::new_unchecked(
            &self.db,
            TransactionBehavior::Immediate,
        )?)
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

    /// 记下一批要做的事（`table` 是 `up_dirty` 或 `down_dirty`），再把读事件的位置
    /// 移到 `next`：同一个 `IMMEDIATE` 事务里。
    pub fn note_dirty(&self, table: &str, changes: &[String], key: &str, next: i64) -> Result<()> {
        self.note_dirty_reopened(table, changes, &[], key, next)
    }

    /// 同 `note_dirty`，顺带在同一事务里清掉因 `reverted` 重新打开的改动的 `closed` 缓存：
    /// `up_dirty` 更新 `sent(closed=0, reopen_seq=MAX(reopen_seq, seq))`，`down_dirty` 更新 `imported(closed=0)`。
    pub fn note_dirty_reopened(
        &self,
        table: &str,
        changes: &[String],
        reopened: &[(String, i64)],
        key: &str,
        next: i64,
    ) -> Result<()> {
        let tx = self.write_tx()?;
        let sql = format!("INSERT OR IGNORE INTO {table}(change) VALUES(?1)");
        for c in changes {
            tx.execute(&sql, [c])?;
        }
        for (c, seq) in reopened {
            if table == "up_dirty" {
                let n = tx.execute(
                    "UPDATE sent SET closed=0, reopen_seq=MAX(reopen_seq, ?2) WHERE change=?1",
                    params![c, seq],
                )?;
                if n > 0 {
                    tx.execute(&sql, [c])?;
                }
            } else {
                tx.execute("UPDATE imported SET closed=0 WHERE change=?1", [c])?;
                tx.execute(&sql, [c])?;
            }
        }
        tx.execute(
            "INSERT INTO meta(key, value) VALUES(?1, ?2) ON CONFLICT(key) DO UPDATE SET value=excluded.value",
            params![key, next.to_string()],
        )?;
        tx.commit()?;
        Ok(())
    }

    pub fn dirty(&self, table: &str) -> Result<Vec<String>> {
        let mut stmt = self
            .db
            .prepare(&format!("SELECT change FROM {table} ORDER BY change"))?;
        let rows = stmt.query_map([], |r| r.get(0))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn mark_dirty(&self, table: &str, change: &str) -> Result<()> {
        let sql = format!("INSERT OR IGNORE INTO {table}(change) VALUES(?1)");
        self.db.execute(&sql, [change])?;
        Ok(())
    }

    pub fn clean(&self, table: &str, change: &str) -> Result<()> {
        let sql = format!("DELETE FROM {table} WHERE change=?1");
        self.db.execute(&sql, [change])?;
        Ok(())
    }

    /// 上次送到服务器的那一版，关了没有。
    pub fn sent(&self, change: &str) -> Result<Option<(String, bool)>> {
        Ok(self.sent_info(change)?.map(|(v, c, _)| (v, c)))
    }

    /// 上次送到服务器的那一版、是否已关闭、以及最近一次因撤回重新打开的本地事件号。
    pub fn sent_info(&self, change: &str) -> Result<Option<(String, bool, i64)>> {
        let sql = "SELECT version, closed, reopen_seq FROM sent WHERE change=?1";
        Ok(self
            .db
            .query_row(sql, [change], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .optional()?)
    }

    pub fn set_sent(&self, change: &str, version: &str, closed: bool) -> Result<()> {
        self.db.execute(
            "INSERT INTO sent(change, version, closed) VALUES(?1, ?2, ?3)
             ON CONFLICT(change) DO UPDATE SET version=excluded.version, closed=excluded.closed",
            params![change, version, closed],
        )?;
        Ok(())
    }

    pub fn imported(&self, change: &str) -> Result<Option<(String, i64, bool)>> {
        let sql = "SELECT version, seq, closed FROM imported WHERE change=?1";
        let row = |r: &rusqlite::Row| Ok((r.get(0)?, r.get(1)?, r.get(2)?));
        Ok(self.db.query_row(sql, [change], row).optional()?)
    }

    pub fn set_imported(&self, change: &str, version: &str, seq: i64, closed: bool) -> Result<()> {
        self.db.execute(
            "INSERT INTO imported(change, version, seq, closed) VALUES(?1, ?2, ?3, ?4)
             ON CONFLICT(change) DO UPDATE SET version=excluded.version, seq=excluded.seq, closed=excluded.closed",
            params![change, version, seq, closed],
        )?;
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
            "DELETE FROM sent;
             DELETE FROM imported;
             DELETE FROM down_dirty;
             DELETE FROM superseded;
             UPDATE requests SET server_entry = NULL;
             UPDATE requests SET state = 'canceling', reason = '上游服务器已更换'
               WHERE state = 'cancel_pending';
             UPDATE requests SET state = 'new', reason = ''
               WHERE state IN ('sending', 'sent', 'settling', 'noop', 'canceling', 'denied')
                 AND reason != '上游服务器已更换';
             DELETE FROM meta WHERE key IN ('server_seq', 'queue_checked', 'upstream_merge_rules');
             DELETE FROM alarms WHERE kind IN ('rewound', 'apart', 'main_conflict', 'merge_rules_mismatch')
               OR kind LIKE 'server_closed:%';",
        )?;
        if clear_local_seq {
            tx.execute("DELETE FROM up_dirty", [])?;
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

    /// 删掉所有本机一次性警报（`cancel_late:*`、`server_changed`、`mailbox_reset`、`machine_changed`），
    /// 返回实际清除的 `kind` 列表。
    pub fn dismiss_one_shot_all(&self) -> Result<Vec<String>> {
        let tx = self.write_tx()?;
        let filter = "kind LIKE 'cancel_late:%' OR kind IN ('server_changed', 'mailbox_reset', 'machine_changed')";
        let kinds: Vec<String> = {
            let mut stmt = tx.prepare(&format!(
                "SELECT kind FROM alarms WHERE {filter} ORDER BY kind"
            ))?;
            let rows = stmt.query_map([], |r| r.get(0))?;
            rows.collect::<rusqlite::Result<_>>()?
        };
        if !kinds.is_empty() {
            tx.execute(&format!("DELETE FROM alarms WHERE {filter}"), [])?;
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
