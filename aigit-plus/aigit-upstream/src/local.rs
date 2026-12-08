//! 本机这一边记的事：数据目录的 `upstream/state.db`。
//!
//! 本机服务、一次性同步和落地前程序是不同的进程，都用这个库。每一步先记下
//! “要做什么”，做完再记“做完了”；读事件的位置在记下要做的事之后才往前移。
//! 所以进程在哪一步被杀掉，下一次都从库里接着做，不丢；做过的事做第二遍
//! 也一样（请求都带请求号）。

use crate::Result;
use crate::mail::open_db;
use rusqlite::{Connection, OptionalExtension, params};
use std::path::Path;

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS meta(key TEXT PRIMARY KEY, value TEXT NOT NULL);
-- 本机改动有了新的版本或关了，要往上送。
CREATE TABLE IF NOT EXISTS up_dirty(change TEXT PRIMARY KEY);
-- 每个本机改动上次送到服务器的那一版，关了没有。
CREATE TABLE IF NOT EXISTS sent(change TEXT PRIMARY KEY, version TEXT NOT NULL, closed INTEGER NOT NULL DEFAULT 0);
-- 本机的落地请求：本机队列的号、版本，在服务器上的号和结果。
CREATE TABLE IF NOT EXISTS requests(entry INTEGER PRIMARY KEY, change TEXT NOT NULL, version TEXT NOT NULL,
    state TEXT NOT NULL, server_entry INTEGER, reason TEXT NOT NULL DEFAULT '', updated INTEGER NOT NULL);
-- 被本机原位换掉、要到服务器上取消的旧排队请求。
CREATE TABLE IF NOT EXISTS superseded(id INTEGER PRIMARY KEY AUTOINCREMENT, change TEXT NOT NULL,
    version TEXT NOT NULL, server_entry INTEGER);
-- 别的机器的改动有了新的版本或关了，要拿进本机中心。
CREATE TABLE IF NOT EXISTS down_dirty(change TEXT PRIMARY KEY);
-- 每个别的机器的改动已经拿进本机的那一版（服务器上的第几版）。
CREATE TABLE IF NOT EXISTS imported(change TEXT PRIMARY KEY, version TEXT NOT NULL, seq INTEGER NOT NULL, closed INTEGER NOT NULL DEFAULT 0);
-- 信箱里取到过的信：跑之前记下，所以同一封只跑一次。
CREATE TABLE IF NOT EXISTS mail(id INTEGER PRIMARY KEY, state TEXT NOT NULL, result TEXT NOT NULL DEFAULT '', reported INTEGER NOT NULL DEFAULT 0);
-- 警报。
CREATE TABLE IF NOT EXISTS alarms(kind TEXT PRIMARY KEY, text TEXT NOT NULL, since INTEGER NOT NULL);
";

/// 一个落地请求。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Request {
    pub entry: i64,
    pub change: String,
    pub version: String,
    /// `new` 还没送上去，`sending` 送过、还没收到回答（服务器上可能已经排着），
    /// `sent` 在服务器上排着，`landed` 服务器落了，
    /// `denied` 服务器没落（`reason` 是它的原因），`told` 已经照抄给本机。
    pub state: String,
    pub server_entry: Option<i64>,
    pub reason: String,
}

/// 被本机原位换掉、要到服务器上取消的旧排队请求。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Superseded {
    pub id: i64,
    pub change: String,
    pub version: String,
    pub server_entry: Option<i64>,
}

pub struct State {
    pub db: Connection,
}

impl State {
    pub fn open(data_dir: &Path) -> Result<Self> {
        let db = open_db(&data_dir.join("upstream").join("state.db"), SCHEMA)?;
        Ok(Self { db })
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

    pub fn seq(&self, key: &str) -> Result<i64> {
        Ok(self.meta(key)?.and_then(|v| v.parse().ok()).unwrap_or(0))
    }

    /// 记下一批要做的事（`table` 是 `up_dirty` 或 `down_dirty`），再把读事件的位置
    /// 移到 `next`：同一个事务里。
    pub fn note_dirty(&self, table: &str, changes: &[String], key: &str, next: i64) -> Result<()> {
        let tx = self.db.unchecked_transaction()?;
        let sql = format!("INSERT OR IGNORE INTO {table}(change) VALUES(?1)");
        for c in changes {
            tx.execute(&sql, [c])?;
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

    pub fn clean(&self, table: &str, change: &str) -> Result<()> {
        let sql = format!("DELETE FROM {table} WHERE change=?1");
        self.db.execute(&sql, [change])?;
        Ok(())
    }

    /// 上次送到服务器的那一版，关了没有。
    pub fn sent(&self, change: &str) -> Result<Option<(String, bool)>> {
        let sql = "SELECT version, closed FROM sent WHERE change=?1";
        Ok(self
            .db
            .query_row(sql, [change], |r| Ok((r.get(0)?, r.get(1)?)))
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

    pub fn request(&self, entry: i64) -> Result<Option<Request>> {
        let sql = "SELECT entry, change, version, state, server_entry, reason FROM requests WHERE entry=?1";
        Ok(self.db.query_row(sql, [entry], read_request).optional()?)
    }

    pub fn requests(&self, states: &[&str]) -> Result<Vec<Request>> {
        let list = states
            .iter()
            .map(|s| format!("'{s}'"))
            .collect::<Vec<_>>()
            .join(",");
        let sql = format!(
            "SELECT entry, change, version, state, server_entry, reason FROM requests WHERE state IN ({list}) ORDER BY entry"
        );
        let mut stmt = self.db.prepare(&sql)?;
        let rows = stmt.query_map([], read_request)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// 落地前程序问到的请求：新的，或者换了版本的，记成 `new`。
    /// 换掉还在等服务器结果的旧版本时，清掉旧的 `server_entry` 并记进 `superseded`，
    /// 下次同步到服务器上取消，免得旧版还能落地。
    pub fn ask(&self, entry: i64, change: &str, version: &str) -> Result<Request> {
        let tx = self.db.unchecked_transaction()?;
        let old = tx
            .query_row(
                "SELECT entry, change, version, state, server_entry, reason FROM requests WHERE entry=?1",
                [entry],
                read_request,
            )
            .optional()?;
        let fresh = old
            .as_ref()
            .is_none_or(|r| r.version != version || r.change != change);
        if fresh {
            if let Some(old) = &old
                && matches!(old.state.as_str(), "new" | "sending" | "sent")
            {
                tx.execute(
                    "INSERT INTO superseded(change, version, server_entry) VALUES(?1, ?2, ?3)",
                    params![old.change, old.version, old.server_entry],
                )?;
            }
            tx.execute(
                "INSERT INTO requests(entry, change, version, state, server_entry, updated) VALUES(?1, ?2, ?3, 'new', NULL, ?4)
                 ON CONFLICT(entry) DO UPDATE SET change=excluded.change, version=excluded.version,
                 state='new', server_entry=NULL, reason='', updated=excluded.updated",
                params![entry, change, version, aigit_plugin_kit::now()],
            )?;
        }
        tx.commit()?;
        Ok(self.request(entry)?.expect("just written"))
    }

    pub fn note_superseded(
        &self,
        change: &str,
        version: &str,
        server_entry: Option<i64>,
    ) -> Result<()> {
        self.db.execute(
            "INSERT INTO superseded(change, version, server_entry) VALUES(?1, ?2, ?3)",
            params![change, version, server_entry],
        )?;
        Ok(())
    }

    pub fn superseded(&self) -> Result<Vec<Superseded>> {
        let mut stmt = self
            .db
            .prepare("SELECT id, change, version, server_entry FROM superseded ORDER BY id")?;
        let rows = stmt.query_map([], |r| {
            Ok(Superseded {
                id: r.get(0)?,
                change: r.get(1)?,
                version: r.get(2)?,
                server_entry: r.get(3)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn clear_superseded(&self, id: i64) -> Result<()> {
        self.db
            .execute("DELETE FROM superseded WHERE id=?1", [id])?;
        Ok(())
    }

    /// 把请求从 `from` 改成 `to`；请求已经不在 `from`（被别的进程改了）时什么也不做。
    pub fn move_request(
        &self,
        entry: i64,
        version: &str,
        from: &str,
        to: &str,
        server_entry: Option<i64>,
        reason: &str,
    ) -> Result<bool> {
        let n = self.db.execute(
            "UPDATE requests SET state=?4, server_entry=COALESCE(?5, server_entry), reason=?6, updated=?7
             WHERE entry=?1 AND version=?2 AND state=?3",
            params![entry, version, from, to, server_entry, reason, aigit_plugin_kit::now()],
        )?;
        Ok(n > 0)
    }

    /// 信 `id` 是第一次取到：记下，返回 `true`。取到过：`false`。
    pub fn take_mail(&self, id: i64) -> Result<bool> {
        let n = self.db.execute(
            "INSERT OR IGNORE INTO mail(id, state) VALUES(?1, 'running')",
            [id],
        )?;
        Ok(n > 0)
    }

    pub fn mail_result(&self, id: i64) -> Result<Option<(String, String, bool)>> {
        let sql = "SELECT state, result, reported FROM mail WHERE id=?1";
        let row = |r: &rusqlite::Row| Ok((r.get(0)?, r.get(1)?, r.get(2)?));
        Ok(self.db.query_row(sql, [id], row).optional()?)
    }

    pub fn finish_mail(&self, id: i64, state: &str, result: &str) -> Result<()> {
        self.db.execute(
            "UPDATE mail SET state=?2, result=?3 WHERE id=?1",
            params![id, state, result],
        )?;
        Ok(())
    }

    pub fn mail_reported(&self, id: i64) -> Result<()> {
        self.db
            .execute("UPDATE mail SET reported=1 WHERE id=?1", [id])?;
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
        self.db
            .execute("DELETE FROM alarms WHERE kind=?1", [kind])?;
        Ok(())
    }

    pub fn alarms(&self) -> Result<Vec<(String, String, i64)>> {
        let mut stmt = self
            .db
            .prepare("SELECT kind, text, since FROM alarms ORDER BY kind")?;
        let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }
}

fn read_request(r: &rusqlite::Row) -> rusqlite::Result<Request> {
    Ok(Request {
        entry: r.get(0)?,
        change: r.get(1)?,
        version: r.get(2)?,
        state: r.get(3)?,
        server_entry: r.get(4)?,
        reason: r.get(5)?,
    })
}
