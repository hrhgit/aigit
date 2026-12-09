//! 服务器端插件状态：数据目录的 `upstream/server.db`。
//!
//! 存四件服务器本机内核不持久化的辅助信息：
//! - `rewound_tips`：服务器主干被 git 退回/改写时丢掉的旧主干 tip，用于拦住从未拉回过
//!   该提交的机器把它经 `main_in` 送回去（Lean `rewind_undone_if_unseen`）。
//! - `machines` / `machine_old_sites`：每台客户端机器的当前位置、搬家历史、最近同步时间与
//!   是否运行常驻服务（单次换 `site` 算搬家更新，来回换 `A->B->A` 判拷贝报 `duplicate_machine`）。
//! - `sessions`：每台客户端机器每次 `hello` 生成的随机 128 位会话号与当前活跃实例标识（防旧会话晚写、丢库撞号与双会话重号）。
//! - `server_alarms`：服务器端多机警报（`duplicate_machine:<id>`、`apart:<id>`、`client_apart:<id>`）。

use crate::Result;
use crate::alarms::{Store as AlarmStore, is_dismissible_in};
use crate::db::{has_column, open_db, open_db_readonly, write_tx};
use rusqlite::{Connection, OptionalExtension, Transaction, params};
use std::path::{Path, PathBuf};

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS meta(key TEXT PRIMARY KEY, value TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS rewound_tips(commit_sha TEXT PRIMARY KEY, dropped_at INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS machines(
    machine_id TEXT PRIMARY KEY,
    site TEXT NOT NULL,
    first_seen INTEGER NOT NULL,
    last_seen INTEGER NOT NULL,
    has_daemon INTEGER NOT NULL DEFAULT 1
);
CREATE TABLE IF NOT EXISTS machine_old_sites(
    machine_id TEXT NOT NULL,
    site TEXT NOT NULL,
    PRIMARY KEY(machine_id, site)
);
CREATE TABLE IF NOT EXISTS sessions(
    machine_id TEXT PRIMARY KEY,
    session_id TEXT NOT NULL,
    instance_id TEXT NOT NULL DEFAULT ''
);
CREATE TABLE IF NOT EXISTS server_alarms(
    kind TEXT PRIMARY KEY,
    text TEXT NOT NULL,
    since INTEGER NOT NULL
);
";

/// 服务器记下的一台已接入客户端机器。
#[derive(Debug, Clone)]
pub struct MachineRecord {
    pub machine_id: String,
    pub site: String,
    pub first_seen: i64,
    pub last_seen: i64,
    pub has_daemon: bool,
}

pub struct ServerState {
    db: Connection,
    has_daemon_col: bool,
    has_instance_col: bool,
    has_session_id_col: bool,
}

impl ServerState {
    fn path(data_dir: &Path) -> PathBuf {
        data_dir.join("upstream").join("server.db")
    }

    pub fn open(data_dir: &Path) -> Result<Self> {
        let db = open_db(&Self::path(data_dir), SCHEMA)?;
        crate::compat::migrate_server_db(&db)?;
        Ok(Self {
            db,
            has_daemon_col: true,
            has_instance_col: true,
            has_session_id_col: true,
        })
    }

    /// 严格只读地打开已存在的 `server.db`（不建文件、不切 WAL、不跑 DDL，M1）。
    pub fn open_readonly(data_dir: &Path) -> Result<Option<Self>> {
        let Some(db) = open_db_readonly(&Self::path(data_dir))? else {
            return Ok(None);
        };
        let has_daemon_col = has_column(&db, "machines", "has_daemon")?;
        let has_instance_col = has_column(&db, "sessions", "instance_id")?;
        let has_session_id_col = has_column(&db, "sessions", "session_id")?;
        Ok(Some(Self {
            db,
            has_daemon_col,
            has_instance_col,
            has_session_id_col,
        }))
    }

    /// 仅当 `server.db` 已存在时按读写打开。
    pub fn open_existing(data_dir: &Path) -> Result<Option<Self>> {
        if !Self::path(data_dir).is_file() {
            return Ok(None);
        }
        Self::open(data_dir).map(Some)
    }

    fn write_tx(&self) -> Result<Transaction<'_>> {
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

    /// 为 `machine_id` 生成全新随机 128 位会话号并记下活跃会话实例号（每次成功 `hello` 调用）。
    /// 不再使用顺序计数器，防止 `server.db` 丢失重建或 `machine forget` 后旧连接撞号（Lean 第 25 条）。
    pub fn next_session(&self, machine_id: &str, instance_id: &str) -> Result<String> {
        let tx = self.write_tx()?;
        let session_id: String =
            tx.query_row("SELECT lower(hex(randomblob(16)))", [], |r| r.get(0))?;
        tx.execute(
            "INSERT INTO sessions(machine_id, session_id, instance_id) VALUES(?1, ?2, ?3)
             ON CONFLICT(machine_id) DO UPDATE SET session_id = excluded.session_id, instance_id = excluded.instance_id",
            params![machine_id, &session_id, instance_id],
        )?;
        tx.commit()?;
        Ok(session_id)
    }

    /// 查询 `machine_id` 当前有效的随机会话号（升级遗留空值或旧表无该列均返回 `None`）。
    pub fn current_session(&self, machine_id: &str) -> Result<Option<String>> {
        if !self.has_session_id_col {
            return Ok(None);
        }
        Ok(self
            .db
            .query_row(
                "SELECT session_id FROM sessions WHERE machine_id=?1",
                [machine_id],
                |r| r.get::<_, String>(0),
            )
            .optional()?
            .filter(|s| !s.is_empty()))
    }

    /// 查询 `machine_id` 当前登记的会话实例号（供并发双会话检测判断是否为同一客户端）。
    pub fn current_session_instance(&self, machine_id: &str) -> Result<Option<String>> {
        if !self.has_instance_col {
            return Ok(None);
        }
        Ok(self
            .db
            .query_row(
                "SELECT instance_id FROM sessions WHERE machine_id=?1",
                [machine_id],
                |r| r.get(0),
            )
            .optional()?)
    }

    /// 核对或登记 `(machine_id, site, has_daemon)`：
    /// - 首次登记或同位置重连：更新 `last_seen` 与 `has_daemon`，返回 `Ok(None)`；
    /// - 换到一个从未见过的 `site`（A -> B）：视为搬家或改主机名，把旧 `site` 记入 `machine_old_sites`、
    ///   更新当前 `site`，不报警，返回 `Ok(None)`；
    /// - 切回此前离开过的 `site`（A -> B -> A）：视为两份拷贝交替同步，返回当前登记的 `site` 拒绝并报警。
    pub fn check_or_record_machine(
        &self,
        machine_id: &str,
        site: &str,
        has_daemon: bool,
    ) -> Result<Option<String>> {
        let tx = self.write_tx()?;
        let now = aigit_plugin_kit::now();
        let daemon_flag = i64::from(has_daemon);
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
                    "INSERT INTO machines(machine_id, site, first_seen, last_seen, has_daemon)
                     VALUES(?1, ?2, ?3, ?3, ?4)",
                    params![machine_id, site, now, daemon_flag],
                )?;
                tx.commit()?;
                Ok(None)
            }
            Some(old) if old == site => {
                tx.execute(
                    "UPDATE machines SET last_seen=?2, has_daemon=?3 WHERE machine_id=?1",
                    params![machine_id, now, daemon_flag],
                )?;
                tx.commit()?;
                Ok(None)
            }
            Some(old) => {
                let seen_before: bool = tx
                    .query_row(
                        "SELECT 1 FROM machine_old_sites WHERE machine_id=?1 AND site=?2 LIMIT 1",
                        params![machine_id, site],
                        |_| Ok(true),
                    )
                    .optional()?
                    .unwrap_or(false);
                if seen_before {
                    tx.commit()?;
                    return Ok(Some(old));
                }
                tx.execute(
                    "INSERT OR IGNORE INTO machine_old_sites(machine_id, site) VALUES(?1, ?2)",
                    params![machine_id, &old],
                )?;
                tx.execute(
                    "UPDATE machines SET site=?2, last_seen=?3, has_daemon=?4 WHERE machine_id=?1",
                    params![machine_id, site, now, daemon_flag],
                )?;
                tx.commit()?;
                Ok(None)
            }
        }
    }

    /// 列出所有已登记的客户端机器，按最近同步时间从旧到新排。
    pub fn machines(&self) -> Result<Vec<MachineRecord>> {
        let sql = if self.has_daemon_col {
            "SELECT machine_id, site, first_seen, last_seen, has_daemon FROM machines ORDER BY last_seen ASC, machine_id ASC"
        } else {
            "SELECT machine_id, site, first_seen, last_seen, 1 FROM machines ORDER BY last_seen ASC, machine_id ASC"
        };
        let mut stmt = self.db.prepare(sql)?;
        let rows = stmt.query_map([], |r| {
            Ok(MachineRecord {
                machine_id: r.get(0)?,
                site: r.get(1)?,
                first_seen: r.get(2)?,
                last_seen: r.get(3)?,
                has_daemon: r.get::<_, i64>(4)? != 0,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// 记一条服务器警报（同一 `kind` 已有时只更新文字、保留最早发现时间）。
    pub fn alarm(&self, kind: &str, text: &str, since: i64) -> Result<()> {
        self.db.execute(
            "INSERT INTO server_alarms(kind, text, since) VALUES(?1, ?2, ?3)
             ON CONFLICT(kind) DO UPDATE SET text=excluded.text",
            params![kind, text, since],
        )?;
        Ok(())
    }

    pub fn clear_alarm(&self, kind: &str) -> Result<()> {
        self.db
            .execute("DELETE FROM server_alarms WHERE kind=?1", [kind])?;
        Ok(())
    }

    pub fn delete_alarm(&self, kind: &str) -> Result<bool> {
        let n = self
            .db
            .execute("DELETE FROM server_alarms WHERE kind=?1", [kind])?;
        Ok(n > 0)
    }

    pub fn alarms(&self) -> Result<Vec<(String, String, i64)>> {
        let mut stmt = self
            .db
            .prepare("SELECT kind, text, since FROM server_alarms ORDER BY since, kind")?;
        let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// 注销退役或重建的客户端机器：在同一写事务里删除 `machines`、`machine_old_sites`、`sessions`
    /// 及对应的 `apart:<id>` / `client_apart:<id>` / `duplicate_machine:<id>` 服务器警报（M8）。
    pub fn forget_machine(&self, machine_id: &str) -> Result<bool> {
        let tx = self.write_tx()?;
        let n = tx.execute("DELETE FROM machines WHERE machine_id=?1", [machine_id])?;
        tx.execute(
            "DELETE FROM machine_old_sites WHERE machine_id=?1",
            [machine_id],
        )?;
        tx.execute("DELETE FROM sessions WHERE machine_id=?1", [machine_id])?;
        tx.execute(
            "DELETE FROM server_alarms WHERE kind IN (?1, ?2, ?3)",
            params![
                format!("apart:{machine_id}"),
                format!("client_apart:{machine_id}"),
                format!("duplicate_machine:{machine_id}"),
            ],
        )?;
        tx.commit()?;
        Ok(n > 0)
    }

    /// 按警报清单清除所有一次性服务器警报，返回清掉的 `kind` 列表。
    pub fn dismiss_one_shot_all(&self) -> Result<Vec<String>> {
        let tx = self.write_tx()?;
        let kinds: Vec<String> = {
            let mut stmt = tx.prepare("SELECT kind FROM server_alarms ORDER BY since, kind")?;
            let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
            rows.collect::<rusqlite::Result<Vec<_>>>()?
                .into_iter()
                .filter(|k| is_dismissible_in(k, AlarmStore::ServerDb))
                .collect()
        };
        for kind in &kinds {
            tx.execute("DELETE FROM server_alarms WHERE kind=?1", [kind])?;
        }
        tx.commit()?;
        Ok(kinds)
    }
}
