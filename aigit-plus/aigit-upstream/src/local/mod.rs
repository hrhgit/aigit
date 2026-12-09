//! 本机这一边记的事：数据目录的 `upstream/state.db`。
//!
//! 本机服务、一次性同步和落地前程序是不同的进程，都用这个库。每一步先记下
//! “要做什么”，做完再记“做完了”；读事件的位置在记下要做的事之后才往前移。
//! 所以进程在哪一步被杀掉，下一次都从库里接着做，不丢；做过的事做第二遍
//! 也一样（请求都带请求号）。

mod mail;
mod requests;

pub use mail::LocalMail;
pub use requests::{Ask, Request, Superseded};

use crate::Result;
use crate::alarms::{Store as AlarmStore, divergence_kinds, is_dismissible_in};
use crate::db::{has_column, open_db, open_db_readonly, write_tx};
use rusqlite::{Connection, OptionalExtension, Transaction, params};
use std::path::Path;

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS meta(key TEXT PRIMARY KEY, value TEXT NOT NULL);
-- 本机的落地/撤回/退回请求：本机队列的号、改动、版本、撤回目标、发起人，在服务器上的号和结果。
CREATE TABLE IF NOT EXISTS requests(entry INTEGER PRIMARY KEY, change TEXT NOT NULL, version TEXT NOT NULL,
    state TEXT NOT NULL, server_entry INTEGER, reason TEXT NOT NULL DEFAULT '', updated INTEGER NOT NULL,
    reverts TEXT NOT NULL DEFAULT '', rollback_to TEXT NOT NULL DEFAULT '', who TEXT NOT NULL DEFAULT '');
-- 被本机原位换掉或送出未获答复后取消、要到服务器上取消的旧排队请求。
CREATE TABLE IF NOT EXISTS superseded(id INTEGER PRIMARY KEY AUTOINCREMENT, change TEXT NOT NULL,
    version TEXT NOT NULL, server_entry INTEGER,
    reverts TEXT NOT NULL DEFAULT '', rollback_to TEXT NOT NULL DEFAULT '',
    local_entry INTEGER NOT NULL DEFAULT 0, created INTEGER NOT NULL DEFAULT 0);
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
    pub(super) has_mail_reported: bool,
}

impl State {
    pub fn open(data_dir: &Path) -> Result<Self> {
        let db = open_db(&data_dir.join("upstream").join("state.db"), SCHEMA)?;
        crate::compat::migrate_state_mail_table(&db)?;
        crate::compat::drop_legacy_state_tables(&db)?;
        Ok(Self {
            db,
            has_mail_reported: false,
        })
    }

    /// 严格只读地打开已存在的 `state.db`（不建文件、不切 WAL、不跑迁移 DDL，M1）。
    pub fn open_readonly(data_dir: &Path) -> Result<Option<Self>> {
        let Some(db) = open_db_readonly(&data_dir.join("upstream").join("state.db"))? else {
            return Ok(None);
        };
        let has_mail_reported = has_column(&db, "mail", "reported").unwrap_or(false);
        Ok(Some(Self {
            db,
            has_mail_reported,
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

    /// 统一作废按服务器（或本机旧中心）记下的缓存，避免身份变化后混用旧状态。
    pub fn invalidate_caches(
        &self,
        clear_local_seq: bool,
        keep_mail_box: Option<&str>,
    ) -> Result<()> {
        let tx = self.write_tx()?;
        tx.execute_batch(
            "DELETE FROM superseded;
             UPDATE requests SET server_entry = NULL;
             UPDATE requests SET state = 'canceling', reason = '上游服务器已更换'
               WHERE state = 'cancel_pending';
             UPDATE requests SET state = 'new', reason = ''
               WHERE state IN ('sending', 'sent', 'settling', 'noop', 'canceling', 'denied')
                 AND reason != '上游服务器已更换';
             DELETE FROM meta WHERE key IN ('server_seq', 'queue_checked', 'upstream_merge_rules');
             DELETE FROM alarms WHERE kind = 'merge_rules_mismatch' OR kind LIKE 'server_closed:%';",
        )?;
        for kind in divergence_kinds() {
            tx.execute("DELETE FROM alarms WHERE kind = ?1", [kind])?;
        }
        if clear_local_seq {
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
