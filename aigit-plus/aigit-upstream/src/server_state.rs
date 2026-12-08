//! 服务器端插件状态：数据目录的 `upstream/server.db`。
//!
//! 存两件服务器本机内核不持久化的辅助信息：
//! - `rewound_tips`：服务器主干被 git 退回/改写时丢掉的旧主干 tip，用于拦住从未拉回过
//!   该提交的机器把它经 `main_in` 送回去（Lean `rewind_undone_if_unseen`）。
//! - `queue_requests`：服务器队列记录号与原始 `request_id` 的对应关系，让 `show`/`queue`
//!   带上 `request_id`，本机 `state.db` 丢掉 `sending` 写入时也能认出自己发过的请求
//!   （Lean `queued_twice_after_db_loss`），不依赖内核 7 天请求号缓存。

use crate::Result;
use crate::mail::open_db;
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use std::path::{Path, PathBuf};

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS meta(key TEXT PRIMARY KEY, value TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS rewound_tips(commit_sha TEXT PRIMARY KEY, dropped_at INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS queue_requests(entry INTEGER PRIMARY KEY, request_id TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS machines(
    machine_id TEXT PRIMARY KEY,
    site TEXT NOT NULL,
    first_seen INTEGER NOT NULL,
    last_seen INTEGER NOT NULL
);
";

pub struct ServerState {
    db: Connection,
}

impl ServerState {
    fn path(data_dir: &Path) -> PathBuf {
        data_dir.join("upstream").join("server.db")
    }

    pub fn open(data_dir: &Path) -> Result<Self> {
        let db = open_db(&Self::path(data_dir), SCHEMA)?;
        Ok(Self { db })
    }

    /// 仅当 `server.db` 已存在时打开（只读路径不凭空建文件）。
    pub fn open_existing(data_dir: &Path) -> Result<Option<Self>> {
        if !Self::path(data_dir).is_file() {
            return Ok(None);
        }
        Self::open(data_dir).map(Some)
    }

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

    /// 在同一写事务内记下一批被退回的旧主干 tip，并推进事件扫描位置。
    pub fn note_rewound(&self, tips: &[String], seq_key: Option<(&str, i64)>) -> Result<()> {
        let tx = self.write_tx()?;
        let now = aigit_plugin_kit::now();
        for tip in tips {
            if !tip.is_empty() {
                tx.execute(
                    "INSERT OR IGNORE INTO rewound_tips(commit_sha, dropped_at) VALUES(?1, ?2)",
                    params![tip, now],
                )?;
            }
        }
        if let Some((key, next)) = seq_key {
            tx.execute(
                "INSERT INTO meta(key, value) VALUES(?1, ?2) ON CONFLICT(key) DO UPDATE SET value=excluded.value",
                params![key, next.to_string()],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    pub fn rewound_tips(&self) -> Result<Vec<String>> {
        let mut stmt = self
            .db
            .prepare("SELECT commit_sha FROM rewound_tips ORDER BY dropped_at, commit_sha")?;
        let rows = stmt.query_map([], |r| r.get(0))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn drop_rewound(&self, commit: &str) -> Result<()> {
        self.db
            .execute("DELETE FROM rewound_tips WHERE commit_sha=?1", [commit])?;
        Ok(())
    }

    pub fn note_queue_request(&self, entry: i64, request_id: &str) -> Result<()> {
        self.db.execute(
            "INSERT INTO queue_requests(entry, request_id) VALUES(?1, ?2)
             ON CONFLICT(entry) DO UPDATE SET request_id=excluded.request_id",
            params![entry, request_id],
        )?;
        Ok(())
    }

    pub fn queue_request_id(&self, entry: i64) -> Result<Option<String>> {
        let sql = "SELECT request_id FROM queue_requests WHERE entry=?1";
        Ok(self.db.query_row(sql, [entry], |r| r.get(0)).optional()?)
    }

    /// 核对或登记 `(machine_id -> site)`：同一 `machine_id` 出现在不同仓库位置（疑似拷贝了
    /// `.git/aigit/state.db`）时返回原先登记的 `site`，供 `hello` 拒绝同步并报警。
    pub fn check_or_record_machine(&self, machine_id: &str, site: &str) -> Result<Option<String>> {
        let tx = self.write_tx()?;
        let now = aigit_plugin_kit::now();
        let existing: Option<String> = tx
            .query_row(
                "SELECT site FROM machines WHERE machine_id=?1",
                [machine_id],
                |r| r.get(0),
            )
            .optional()?;
        match existing {
            None => {
                tx.execute(
                    "INSERT INTO machines(machine_id, site, first_seen, last_seen) VALUES(?1, ?2, ?3, ?3)",
                    params![machine_id, site, now],
                )?;
                tx.commit()?;
                Ok(None)
            }
            Some(old) if old == site => {
                tx.execute(
                    "UPDATE machines SET last_seen=?2 WHERE machine_id=?1",
                    params![machine_id, now],
                )?;
                tx.commit()?;
                Ok(None)
            }
            Some(old) => {
                tx.commit()?;
                Ok(Some(old))
            }
        }
    }
}
