//! 本机这一边记的事：数据目录的 `upstream/state.db`。
//!
//! 本机服务、一次性同步和落地前程序是不同的进程，都用这个库。每一步先记下
//! “要做什么”，做完再记“做完了”；读事件的位置在记下要做的事之后才往前移。
//! 所以进程在哪一步被杀掉，下一次都从库里接着做，不丢；做过的事做第二遍
//! 也一样（请求都带请求号）。

use crate::Result;
use crate::mail::open_db;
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
-- 被本机原位换掉、要到服务器上取消的旧排队请求。
CREATE TABLE IF NOT EXISTS superseded(id INTEGER PRIMARY KEY AUTOINCREMENT, change TEXT NOT NULL,
    version TEXT NOT NULL, server_entry INTEGER,
    reverts TEXT NOT NULL DEFAULT '', rollback_to TEXT NOT NULL DEFAULT '');
-- 别的机器的改动有了新的版本或关了，要拿进本机中心。
CREATE TABLE IF NOT EXISTS down_dirty(change TEXT PRIMARY KEY);
-- 每个别的机器的改动已经拿进本机的那一版（服务器上的第几版）。
CREATE TABLE IF NOT EXISTS imported(change TEXT PRIMARY KEY, version TEXT NOT NULL, seq INTEGER NOT NULL, closed INTEGER NOT NULL DEFAULT 0);
-- 信箱里取到过的信：跑之前记下，所以同一封只跑一次。
CREATE TABLE IF NOT EXISTS mail(id INTEGER PRIMARY KEY, state TEXT NOT NULL, result TEXT NOT NULL DEFAULT '', reported INTEGER NOT NULL DEFAULT 0, updated INTEGER NOT NULL DEFAULT 0);
-- 警报。
CREATE TABLE IF NOT EXISTS alarms(kind TEXT PRIMARY KEY, text TEXT NOT NULL, since INTEGER NOT NULL);
";

/// 一个落地、撤回或退回主干的请求。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Request {
    pub entry: i64,
    pub change: String,
    pub version: String,
    /// 撤回单次落地时是主干上的落地提交号，否则为空。
    pub reverts: String,
    /// `revert --to` 时是退回目标提交号，否则为空。
    pub rollback_to: String,
    /// 发起撤回/退回时的三段名字 JSON（空字符串表示未记）。
    pub who: String,
    /// `new` 还没送上去，`sending` 送过、还没收到回答（服务器上可能已经排着），
    /// `sent` 在服务器上排着，`settling` 服务器已落、等本机退回请求收尾，`landed` 服务器落了，
    /// `denied` 服务器没落（`reason` 是它的原因），`told` 已经照抄给本机，`canceled` 已取消。
    pub state: String,
    pub server_entry: Option<i64>,
    pub reason: String,
}

impl Request {
    pub fn is_revert(&self) -> bool {
        !self.reverts.is_empty()
    }

    pub fn is_rollback(&self) -> bool {
        !self.rollback_to.is_empty()
    }

    pub fn is_land(&self) -> bool {
        self.reverts.is_empty() && self.rollback_to.is_empty()
    }
}

/// 落地前程序记下一条请求时传入的参数（统一覆盖普通落地、单次撤回和退回主干）。
#[derive(Debug, Clone, Copy)]
pub struct Ask<'a> {
    pub entry: i64,
    pub change: &'a str,
    pub version: &'a str,
    pub reverts: &'a str,
    pub rollback_to: &'a str,
    pub who: &'a str,
}

/// 被本机原位换掉或送出未获答复后取消、要到服务器上取消的旧排队请求。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Superseded {
    pub id: i64,
    pub change: String,
    pub version: String,
    pub reverts: String,
    pub rollback_to: String,
    pub server_entry: Option<i64>,
}

pub struct State {
    pub db: Connection,
}

/// 已回报的信保留这么久（30 天）用于防重，过期后自动清理。
pub const MAIL_KEEP_SECS: i64 = 30 * 86400;

const REQUEST_COLS: &str =
    "entry, change, version, state, server_entry, reason, reverts, rollback_to, who";

fn has_column(db: &Connection, table: &str, col: &str) -> Result<bool> {
    let mut stmt = db.prepare(&format!("PRAGMA table_info({table})"))?;
    let cols = stmt
        .query_map([], |r| r.get::<_, String>(1))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(cols.iter().any(|c| c == col))
}

/// 旧版 `state.db` 升级加列：先只读检查，缺列时在 `BEGIN IMMEDIATE` 事务内幂等补齐；
/// 依赖新增列的索引放在加列之后建，避免旧库打开时先报 `no such column`。
fn migrate(db: &Connection) -> Result<()> {
    const ADDED: [(&str, &str, &str); 7] = [
        ("requests", "reverts", "TEXT NOT NULL DEFAULT ''"),
        ("requests", "rollback_to", "TEXT NOT NULL DEFAULT ''"),
        ("requests", "who", "TEXT NOT NULL DEFAULT ''"),
        ("superseded", "reverts", "TEXT NOT NULL DEFAULT ''"),
        ("superseded", "rollback_to", "TEXT NOT NULL DEFAULT ''"),
        ("sent", "reopen_seq", "INTEGER NOT NULL DEFAULT 0"),
        ("mail", "updated", "INTEGER NOT NULL DEFAULT 0"),
    ];
    let mut missing = false;
    for (table, col, _) in ADDED {
        if !has_column(db, table, col)? {
            missing = true;
            break;
        }
    }
    if missing {
        let tx = Transaction::new_unchecked(db, TransactionBehavior::Immediate)?;
        let mut added_mail_updated = false;
        for (table, col, ty) in ADDED {
            if !has_column(&tx, table, col)? {
                tx.execute(&format!("ALTER TABLE {table} ADD COLUMN {col} {ty}"), [])?;
                if table == "mail" && col == "updated" {
                    added_mail_updated = true;
                }
            }
        }
        if added_mail_updated {
            tx.execute(
                "UPDATE mail SET updated=?1 WHERE updated=0",
                [aigit_plugin_kit::now()],
            )?;
        }
        tx.commit()?;
    }
    db.execute(
        "CREATE INDEX IF NOT EXISTS mail_reported_old ON mail(updated) WHERE reported = 1",
        [],
    )?;
    Ok(())
}

impl State {
    pub fn open(data_dir: &Path) -> Result<Self> {
        let db = open_db(&data_dir.join("upstream").join("state.db"), SCHEMA)?;
        migrate(&db)?;
        Ok(Self { db })
    }

    /// 写事务一律用 `BEGIN IMMEDIATE`：先拿写锁再读，避免 `DEFERRED` 升级锁时绕过
    /// `busy_timeout` 直接报 `SQLITE_BUSY`。
    fn write_tx(&self) -> Result<Transaction<'_>> {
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

    pub fn request(&self, entry: i64) -> Result<Option<Request>> {
        let sql = format!("SELECT {REQUEST_COLS} FROM requests WHERE entry=?1");
        Ok(self.db.query_row(&sql, [entry], read_request).optional()?)
    }

    pub fn requests(&self, states: &[&str]) -> Result<Vec<Request>> {
        let list = states
            .iter()
            .map(|s| format!("'{s}'"))
            .collect::<Vec<_>>()
            .join(",");
        let sql =
            format!("SELECT {REQUEST_COLS} FROM requests WHERE state IN ({list}) ORDER BY entry");
        let mut stmt = self.db.prepare(&sql)?;
        let rows = stmt.query_map([], read_request)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// 落地前程序问到的请求：新的，或者换了版本的，记成 `new`。
    /// 换掉还在等服务器结果的旧版本时，清掉旧的 `server_entry` 并记进 `superseded`，
    /// 下次同步到服务器上取消，免得旧版还能落地。
    pub fn ask(&self, ask: Ask<'_>) -> Result<Request> {
        let tx = self.write_tx()?;
        let sql = format!("SELECT {REQUEST_COLS} FROM requests WHERE entry=?1");
        let old = tx.query_row(&sql, [ask.entry], read_request).optional()?;
        let fresh = old.as_ref().is_none_or(|r| {
            r.version != ask.version
                || r.change != ask.change
                || r.reverts != ask.reverts
                || r.rollback_to != ask.rollback_to
        });
        if fresh {
            if let Some(old) = &old
                && matches!(old.state.as_str(), "new" | "sending" | "sent")
            {
                tx.execute(
                    "INSERT INTO superseded(change, version, server_entry, reverts, rollback_to) VALUES(?1, ?2, ?3, ?4, ?5)",
                    params![old.change, old.version, old.server_entry, old.reverts, old.rollback_to],
                )?;
            }
            tx.execute(
                "INSERT INTO requests(entry, change, version, state, server_entry, updated, reverts, rollback_to, who)
                 VALUES(?1, ?2, ?3, 'new', NULL, ?4, ?5, ?6, ?7)
                 ON CONFLICT(entry) DO UPDATE SET change=excluded.change, version=excluded.version,
                 state='new', server_entry=NULL, reason='', updated=excluded.updated,
                 reverts=excluded.reverts, rollback_to=excluded.rollback_to, who=excluded.who",
                params![
                    ask.entry,
                    ask.change,
                    ask.version,
                    aigit_plugin_kit::now(),
                    ask.reverts,
                    ask.rollback_to,
                    ask.who,
                ],
            )?;
        }
        tx.commit()?;
        Ok(self.request(ask.entry)?.expect("just written"))
    }

    /// 从本机中心 `waiting` 队列恢复丢掉的请求记录（如 `state.db` 丢失或断电丢尾部写入）：
    /// 记为 `sending`，以便同步时既能认下服务器上已有结果，取消时也能查服务器取消；不覆写已有记录。
    pub fn recover_request(&self, ask: Ask<'_>) -> Result<bool> {
        let n = self.db.execute(
            "INSERT OR IGNORE INTO requests(entry, change, version, state, server_entry, updated, reverts, rollback_to, who)
             VALUES(?1, ?2, ?3, 'sending', NULL, ?4, ?5, ?6, ?7)",
            params![
                ask.entry,
                ask.change,
                ask.version,
                aigit_plugin_kit::now(),
                ask.reverts,
                ask.rollback_to,
                ask.who,
            ],
        )?;
        Ok(n > 0)
    }

    pub fn note_superseded(
        &self,
        change: &str,
        version: &str,
        reverts: &str,
        rollback_to: &str,
        server_entry: Option<i64>,
    ) -> Result<()> {
        self.db.execute(
            "INSERT INTO superseded(change, version, server_entry, reverts, rollback_to) VALUES(?1, ?2, ?3, ?4, ?5)",
            params![change, version, server_entry, reverts, rollback_to],
        )?;
        Ok(())
    }

    pub fn superseded(&self) -> Result<Vec<Superseded>> {
        let mut stmt = self.db.prepare(
            "SELECT id, change, version, server_entry, reverts, rollback_to FROM superseded ORDER BY id",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok(Superseded {
                id: r.get(0)?,
                change: r.get(1)?,
                version: r.get(2)?,
                server_entry: r.get(3)?,
                reverts: r.get(4)?,
                rollback_to: r.get(5)?,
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
            "INSERT OR IGNORE INTO mail(id, state, updated) VALUES(?1, 'running', ?2)",
            params![id, aigit_plugin_kit::now()],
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
            "UPDATE mail SET state=?2, result=?3, updated=?4 WHERE id=?1",
            params![id, state, result, aigit_plugin_kit::now()],
        )?;
        Ok(())
    }

    pub fn mail_reported(&self, id: i64) -> Result<()> {
        self.db.execute(
            "UPDATE mail SET reported=1, updated=?2 WHERE id=?1",
            params![id, aigit_plugin_kit::now()],
        )?;
        Ok(())
    }

    /// 清理超过保留期且已经回报给服务器的信件记录，避免 `mail` 表无限增长。
    pub fn prune_mail(&self, before: i64) -> Result<usize> {
        Ok(self.db.execute(
            "DELETE FROM mail WHERE reported = 1 AND updated > 0 AND updated < ?1",
            [before],
        )?)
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

    /// 删掉所有一次性 `cancel_late:*` 警报行，返回实际清除的 `kind` 列表。
    pub fn dismiss_cancel_late_all(&self) -> Result<Vec<String>> {
        let tx = self.write_tx()?;
        let kinds: Vec<String> = {
            let mut stmt = tx
                .prepare("SELECT kind FROM alarms WHERE kind LIKE 'cancel_late:%' ORDER BY kind")?;
            let rows = stmt.query_map([], |r| r.get(0))?;
            rows.collect::<rusqlite::Result<_>>()?
        };
        if !kinds.is_empty() {
            tx.execute("DELETE FROM alarms WHERE kind LIKE 'cancel_late:%'", [])?;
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

fn read_request(r: &rusqlite::Row) -> rusqlite::Result<Request> {
    Ok(Request {
        entry: r.get(0)?,
        change: r.get(1)?,
        version: r.get(2)?,
        state: r.get(3)?,
        server_entry: r.get(4)?,
        reason: r.get(5)?,
        reverts: r.get(6)?,
        rollback_to: r.get(7)?,
        who: r.get(8)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 回归 #38：旧版 `state.db` 缺 `reverts`/`rollback_to`/`who` 列时，`State::open` 自动迁移且保留旧行。
    #[test]
    fn old_state_db_migrates_requests_and_superseded_columns() {
        let root = std::env::temp_dir().join(format!(
            "aigit-up-mig-{}-{}",
            std::process::id(),
            aigit_plugin_kit::now()
        ));
        let _ = std::fs::remove_dir_all(&root);
        let up = root.join("upstream");
        std::fs::create_dir_all(&up).unwrap();
        let db = Connection::open(up.join("state.db")).unwrap();
        db.execute_batch(
            "CREATE TABLE meta(key TEXT PRIMARY KEY, value TEXT NOT NULL);
             CREATE TABLE up_dirty(change TEXT PRIMARY KEY);
             CREATE TABLE sent(change TEXT PRIMARY KEY, version TEXT NOT NULL, closed INTEGER NOT NULL DEFAULT 0);
             CREATE TABLE requests(entry INTEGER PRIMARY KEY, change TEXT NOT NULL, version TEXT NOT NULL,
                 state TEXT NOT NULL, server_entry INTEGER, reason TEXT NOT NULL DEFAULT '', updated INTEGER NOT NULL);
             CREATE TABLE superseded(id INTEGER PRIMARY KEY AUTOINCREMENT, change TEXT NOT NULL,
                 version TEXT NOT NULL, server_entry INTEGER);
             CREATE TABLE down_dirty(change TEXT PRIMARY KEY);
             CREATE TABLE imported(change TEXT PRIMARY KEY, version TEXT NOT NULL, seq INTEGER NOT NULL, closed INTEGER NOT NULL DEFAULT 0);
             CREATE TABLE mail(id INTEGER PRIMARY KEY, state TEXT NOT NULL, result TEXT NOT NULL DEFAULT '', reported INTEGER NOT NULL DEFAULT 0);
             CREATE TABLE alarms(kind TEXT PRIMARY KEY, text TEXT NOT NULL, since INTEGER NOT NULL);
             INSERT INTO requests(entry, change, version, state, server_entry, reason, updated)
                 VALUES(1, 'cccccccc', 'vvvvvvvv', 'sent', 9, '', 100);
             INSERT INTO superseded(change, version, server_entry) VALUES('cccccccc', 'oldver', 8);",
        )
        .unwrap();
        drop(db);

        let st = State::open(&root).unwrap();
        let old = st.request(1).unwrap().expect("旧请求行保留");
        assert_eq!(old.state, "sent");
        assert_eq!(old.reverts, "");
        assert_eq!(old.rollback_to, "");
        assert_eq!(old.who, "");
        let sup = st.superseded().unwrap();
        assert_eq!(sup.len(), 1);
        assert_eq!(sup[0].reverts, "");
        assert_eq!(sup[0].rollback_to, "");

        let added = st
            .ask(Ask {
                entry: 2,
                change: "cccccccc",
                version: "vvvvvvvv",
                reverts: "landing123",
                rollback_to: "",
                who: r#"{"name":"beta"}"#,
            })
            .unwrap();
        assert_eq!(added.reverts, "landing123");
        assert_eq!(added.who, r#"{"name":"beta"}"#);
        let _ = std::fs::remove_dir_all(&root);
    }
}
