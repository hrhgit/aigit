//! 服务器上的信箱：给别的机器上的目录的 aigit 命令，每台机器一个。
//!
//! 存在服务器数据目录的 `upstream/mail.db` 里。每封有编号；那台机器跑完回报，
//! 这里记成 `done`（跑成了）、`failed`（跑失败）、`aborted`（跑时被停掉）或 `dir_gone`（目录没了）。

use crate::Result;
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};
use std::path::Path;

pub struct MailBox {
    db: Connection,
}

/// 一封信。
#[derive(Debug, Clone)]
pub struct Mail {
    pub id: i64,
    pub machine: String,
    pub change: String,
    pub path: String,
    pub args: Vec<String>,
    pub state: String,
    pub result: String,
    pub created: i64,
}

impl Mail {
    pub fn to_json(&self) -> Value {
        json!({
            "id": self.id, "machine": self.machine, "change": self.change, "dir": self.path,
            "args": self.args, "state": self.state, "result": self.result, "created": self.created,
        })
    }

    pub fn from_json(v: &Value) -> Option<Self> {
        let args = v["args"].as_array()?;
        Some(Self {
            id: v["id"].as_i64()?,
            machine: v["machine"].as_str()?.to_string(),
            change: v["change"].as_str()?.to_string(),
            path: v["dir"].as_str()?.to_string(),
            args: args
                .iter()
                .filter_map(|a| a.as_str().map(String::from))
                .collect(),
            state: v["state"].as_str().unwrap_or("new").to_string(),
            result: v["result"].as_str().unwrap_or("").to_string(),
            created: v["created"].as_i64().unwrap_or(0),
        })
    }
}

/// 打开一个 SQLite 库，几个进程同时用时等一等。
pub fn open_db(path: &Path, schema: &str) -> Result<Connection> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let db = Connection::open(path)?;
    db.execute_batch("PRAGMA busy_timeout = 10000; PRAGMA journal_mode = WAL;")?;
    db.execute_batch(schema)?;
    Ok(db)
}

/// 已完成的信保留这么久（30 天），之后在回报完成时自动清理（未完成或出错的信不删）。
pub const MAIL_KEEP_SECS: i64 = 30 * 86400;

const SCHEMA: &str = "CREATE TABLE IF NOT EXISTS mail(
    id INTEGER PRIMARY KEY AUTOINCREMENT, machine TEXT NOT NULL, change TEXT NOT NULL,
    path TEXT NOT NULL, args TEXT NOT NULL, state TEXT NOT NULL DEFAULT 'new',
    result TEXT NOT NULL DEFAULT '', created INTEGER NOT NULL, updated INTEGER NOT NULL);
CREATE INDEX IF NOT EXISTS mail_undone ON mail(id) WHERE state != 'done';
CREATE INDEX IF NOT EXISTS mail_pending ON mail(machine, id) WHERE state = 'new';
CREATE INDEX IF NOT EXISTS mail_done_old ON mail(updated) WHERE state = 'done';";

impl MailBox {
    pub fn open(data_dir: &Path) -> Result<Self> {
        let db = open_db(&data_dir.join("upstream").join("mail.db"), SCHEMA)?;
        Ok(Self { db })
    }

    pub fn put(&self, machine: &str, change: &str, path: &str, args: &[String]) -> Result<i64> {
        let now = aigit_plugin_kit::now();
        self.db.execute(
            "INSERT INTO mail(machine, change, path, args, created, updated) VALUES(?1, ?2, ?3, ?4, ?5, ?5)",
            params![machine, change, path, json!(args).to_string(), now],
        )?;
        Ok(self.db.last_insert_rowid())
    }

    fn select(&self, filter: &str, params: impl rusqlite::Params) -> Result<Vec<Mail>> {
        let sql = format!(
            "SELECT id, machine, change, path, args, state, result, created FROM mail {filter} ORDER BY id"
        );
        let mut stmt = self.db.prepare(&sql)?;
        let rows = stmt.query_map(params, read_mail)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// 还没回报的信，给 `machine` 的。
    pub fn pending(&self, machine: &str) -> Result<Vec<Mail>> {
        self.select("WHERE machine=?1 AND state='new'", [machine])
    }

    /// 还没跑完的信（`new`、`failed`、`aborted`、`dir_gone`），`status` 用。
    pub fn undone(&self) -> Result<Vec<Mail>> {
        self.select("WHERE state != 'done'", [])
    }

    /// 回报了但不是好好跑完的（`dir_gone`、`failed`、`aborted`）。
    pub fn troubles(&self) -> Result<Vec<Mail>> {
        self.select("WHERE state NOT IN ('new', 'done')", [])
    }

    pub fn all(&self) -> Result<Vec<Mail>> {
        self.select("", [])
    }

    /// 那台机器回报了：记下结果。已经回报过的不改（重复的回报）。
    pub fn done(&self, id: i64, state: &str, result: &str) -> Result<bool> {
        let state = match state {
            "dir_gone" | "failed" | "aborted" => state,
            _ => "done",
        };
        let now = aigit_plugin_kit::now();
        let n = self.db.execute(
            "UPDATE mail SET state=?2, result=?3, updated=?4 WHERE id=?1 AND state='new'",
            params![id, state, result, now],
        )?;
        if n > 0 && state == "done" {
            let _ = self.prune_done(now - MAIL_KEEP_SECS);
        }
        Ok(n > 0)
    }

    /// 清理超过保留期且已正常跑完（`done`）的信件记录；`new`/`failed`/`aborted`/`dir_gone` 永不自动删。
    pub fn prune_done(&self, before: i64) -> Result<usize> {
        Ok(self.db.execute(
            "DELETE FROM mail WHERE state = 'done' AND updated < ?1",
            [before],
        )?)
    }

    pub fn get(&self, id: i64) -> Result<Option<String>> {
        let sql = "SELECT state FROM mail WHERE id=?1";
        Ok(self.db.query_row(sql, [id], |r| r.get(0)).optional()?)
    }
}

fn read_mail(r: &rusqlite::Row) -> rusqlite::Result<Mail> {
    let args: String = r.get(4)?;
    Ok(Mail {
        id: r.get(0)?,
        machine: r.get(1)?,
        change: r.get(2)?,
        path: r.get(3)?,
        args: serde_json::from_str(&args).unwrap_or_default(),
        state: r.get(5)?,
        result: r.get(6)?,
        created: r.get(7)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mem_mailbox() -> MailBox {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(SCHEMA).unwrap();
        MailBox { db }
    }

    fn query_plan(db: &Connection, sql: &str, params: impl rusqlite::Params) -> String {
        let mut stmt = db.prepare(&format!("EXPLAIN QUERY PLAN {sql}")).unwrap();
        let rows = stmt
            .query_map(params, |r| r.get::<_, String>(3))
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap();
        rows.join(" | ")
    }

    /// 回归 #54：`undone()` 和 `pending()` 走部分索引，不随历史 `done` 信件数全表扫描。
    #[test]
    fn undone_and_pending_use_partial_indexes_over_many_done_mails() {
        let mb = mem_mailbox();
        let plan_undone = query_plan(
            &mb.db,
            "SELECT id, machine, change, path, args, state, result, created FROM mail WHERE state != 'done' ORDER BY id",
            [],
        );
        assert!(
            plan_undone.contains("mail_undone"),
            "undone 应命中部分索引 mail_undone：{plan_undone}"
        );
        let plan_pending = query_plan(
            &mb.db,
            "SELECT id, machine, change, path, args, state, result, created FROM mail WHERE machine=?1 AND state='new' ORDER BY id",
            ["m0"],
        );
        assert!(
            plan_pending.contains("mail_pending"),
            "pending 应命中部分索引 mail_pending：{plan_pending}"
        );

        let args = json!(["agent", "tell", "--key", "aigit-test", "--text", "fix"]).to_string();
        let tx = mb.db.unchecked_transaction().unwrap();
        {
            let mut ins = tx
                .prepare("INSERT INTO mail(machine, change, path, args, state, result, created, updated) VALUES(?1, ?2, ?3, ?4, ?5, ?6, 1, 1)")
                .unwrap();
            for i in 0..5_000 {
                ins.execute(params![
                    format!("m{}", i % 4),
                    format!("{i:032x}"),
                    "/wt",
                    &args,
                    "done",
                    "ok"
                ])
                .unwrap();
            }
            for state in ["new", "failed", "aborted"] {
                ins.execute(params!["m0", "a".repeat(32), "/wt", &args, state, "err"])
                    .unwrap();
            }
        }
        tx.commit().unwrap();

        let t0 = std::time::Instant::now();
        let undone = mb.undone().unwrap();
        let dt_undone = t0.elapsed();
        assert_eq!(undone.len(), 3);
        assert_eq!(
            undone.iter().map(|m| m.state.as_str()).collect::<Vec<_>>(),
            vec!["new", "failed", "aborted"]
        );
        assert_eq!(mb.pending("m0").unwrap().len(), 1);
        assert!(
            dt_undone < std::time::Duration::from_millis(200),
            "5000 条已完成信下 undone() 不应全表扫描：{dt_undone:?}"
        );
    }
}
