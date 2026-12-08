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

const SCHEMA: &str = "CREATE TABLE IF NOT EXISTS mail(
    id INTEGER PRIMARY KEY AUTOINCREMENT, machine TEXT NOT NULL, change TEXT NOT NULL,
    path TEXT NOT NULL, args TEXT NOT NULL, state TEXT NOT NULL DEFAULT 'new',
    result TEXT NOT NULL DEFAULT '', created INTEGER NOT NULL, updated INTEGER NOT NULL);";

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

    fn select(&self, filter: &str, arg: &str) -> Result<Vec<Mail>> {
        let sql = format!(
            "SELECT id, machine, change, path, args, state, result, created FROM mail {filter} ORDER BY id"
        );
        let mut stmt = self.db.prepare(&sql)?;
        let rows = stmt.query_map([arg], |r| {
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
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// 还没回报的信，给 `machine` 的。
    pub fn pending(&self, machine: &str) -> Result<Vec<Mail>> {
        self.select("WHERE machine=?1 AND state='new'", machine)
    }

    /// 回报了但不是好好跑完的（`dir_gone`、`failed`、`aborted`），`status` 里看。
    pub fn troubles(&self) -> Result<Vec<Mail>> {
        self.select("WHERE state NOT IN ('new', 'done') OR ?1=''", "x")
    }

    pub fn all(&self) -> Result<Vec<Mail>> {
        self.select("WHERE ?1<>''", "x")
    }

    /// 那台机器回报了：记下结果。已经回报过的不改（重复的回报）。
    pub fn done(&self, id: i64, state: &str, result: &str) -> Result<bool> {
        let state = match state {
            "dir_gone" | "failed" | "aborted" => state,
            _ => "done",
        };
        let n = self.db.execute(
            "UPDATE mail SET state=?2, result=?3, updated=?4 WHERE id=?1 AND state='new'",
            params![id, state, result, aigit_plugin_kit::now()],
        )?;
        Ok(n > 0)
    }

    pub fn get(&self, id: i64) -> Result<Option<String>> {
        let sql = "SELECT state FROM mail WHERE id=?1";
        Ok(self.db.query_row(sql, [id], |r| r.get(0)).optional()?)
    }
}
