//! 服务器上的信箱：给别的机器上的目录的 aigit 命令，每台机器一个。
//!
//! 存在服务器数据目录的 `upstream/mail.db` 里。每封有编号；那台机器跑完回报，
//! 这里记成 `done`（跑成了）、`failed`（跑失败）、`aborted`（跑时被停掉）或 `dir_gone`（目录没了）。

use crate::Result;
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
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
    pub dismissed: i64,
}

impl Mail {
    pub fn to_json(&self) -> Value {
        json!({
            "id": self.id, "machine": self.machine, "change": self.change, "dir": self.path,
            "args": self.args, "state": self.state, "result": self.result, "created": self.created,
            "dismissed": (self.dismissed != 0).then_some(self.dismissed),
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
            dismissed: v["dismissed"].as_i64().unwrap_or(0),
        })
    }
}

/// 打开一个 SQLite 库，几个进程同时用时等一等。
/// 显式设 `synchronous = FULL`：取信（`take_mail`）与发请求前记 `sending` 都属于
/// “交到外面的东西交出去之前先落盘”（见 AGENTS.md），不能因断电丢失尾部写入而重复执行或重复排队；
/// 形式化模型里的 `Cfg.dbLoss` 因此只对应手工删库。
pub fn open_db(path: &Path, schema: &str) -> Result<Connection> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let db = Connection::open(path)?;
    db.execute_batch(
        "PRAGMA busy_timeout = 10000; PRAGMA journal_mode = WAL; PRAGMA synchronous = FULL;",
    )?;
    db.execute_batch(schema)?;
    Ok(db)
}

/// 已完成的信保留这么久（30 天），之后在回报完成时自动清理（未完成或出错的信不删）。
pub const MAIL_KEEP_SECS: i64 = 30 * 86400;

const SCHEMA: &str = "CREATE TABLE IF NOT EXISTS mail(
    id INTEGER PRIMARY KEY AUTOINCREMENT, machine TEXT NOT NULL, change TEXT NOT NULL,
    path TEXT NOT NULL, args TEXT NOT NULL, state TEXT NOT NULL DEFAULT 'new',
    result TEXT NOT NULL DEFAULT '', created INTEGER NOT NULL, updated INTEGER NOT NULL,
    dismissed INTEGER NOT NULL DEFAULT 0);
CREATE INDEX IF NOT EXISTS mail_pending ON mail(machine, id) WHERE state = 'new';
CREATE INDEX IF NOT EXISTS mail_done_old ON mail(updated) WHERE state = 'done';";

/// 过渡兼容：旧版 `mail.db` 缺 `dismissed` 列时在线补齐（集中在一处）；
/// 待所有服务器 `mail.db` 升级完或格式号升级后可删除。
/// 依赖 `dismissed` 的部分索引放在加列之后建，避免旧库打开时先报 `no such column`。
fn migrate(db: &Connection) -> Result<()> {
    let mut stmt = db.prepare("PRAGMA table_info(mail)")?;
    let cols = stmt
        .query_map([], |r| r.get::<_, String>(1))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    drop(stmt);
    if !cols.iter().any(|c| c == "dismissed") {
        let tx = Transaction::new_unchecked(db, TransactionBehavior::Immediate)?;
        tx.execute(
            "ALTER TABLE mail ADD COLUMN dismissed INTEGER NOT NULL DEFAULT 0",
            [],
        )?;
        tx.commit()?;
    }
    db.execute(
        "CREATE INDEX IF NOT EXISTS mail_undone_active ON mail(id) WHERE state != 'done' AND dismissed = 0",
        [],
    )?;
    Ok(())
}

impl MailBox {
    pub fn open(data_dir: &Path) -> Result<Self> {
        let db = open_db(&data_dir.join("upstream").join("mail.db"), SCHEMA)?;
        migrate(&db)?;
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
            "SELECT id, machine, change, path, args, state, result, created, dismissed FROM mail {filter} ORDER BY id"
        );
        let mut stmt = self.db.prepare(&sql)?;
        let rows = stmt.query_map(params, read_mail)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// 还没回报的信，给 `machine` 的。
    pub fn pending(&self, machine: &str) -> Result<Vec<Mail>> {
        self.select("WHERE machine=?1 AND state='new'", [machine])
    }

    /// 还没跑完且未清除的信（`new`、`failed`、`aborted`、`dir_gone`），`status` 用。
    pub fn undone(&self) -> Result<Vec<Mail>> {
        self.select("WHERE state != 'done' AND dismissed = 0", [])
    }

    /// 回报了但不是好好跑完、且未清除的（`dir_gone`、`failed`、`aborted`）。
    pub fn troubles(&self) -> Result<Vec<Mail>> {
        self.select("WHERE state NOT IN ('new', 'done') AND dismissed = 0", [])
    }

    pub fn all(&self) -> Result<Vec<Mail>> {
        self.select("", [])
    }

    /// 把一封异常信（`failed`、`aborted`、`dir_gone`）记为已清，保留行作审计记录。
    /// 仍是 `new` 或已 `done` 时显式拒绝。
    pub fn dismiss(&self, id: i64, expected_state: &str) -> Result<String> {
        let tx = Transaction::new_unchecked(&self.db, TransactionBehavior::Immediate)?;
        let found: Option<(String, i64)> = tx
            .query_row("SELECT state, dismissed FROM mail WHERE id=?1", [id], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .optional()?;
        let Some((state, dismissed)) = found else {
            return crate::err("not_found", format!("信箱里没有第 {id} 封信"));
        };
        if state == "new" {
            return crate::err(
                "cannot_dismiss",
                format!(
                    "信 {id} 还是新的（还没送到本机），不能清除：等对方取走跑完，或排查对方为什么没连上"
                ),
            );
        }
        if state == "done" {
            return crate::err(
                "cannot_dismiss",
                format!("信 {id} 已经正常跑完，不是警报，无需清除"),
            );
        }
        if state != expected_state {
            return crate::err(
                "not_found",
                format!(
                    "信 {id} 当前状态是 {state}，不是 {expected_state}；请用 mail:{state}:{id}"
                ),
            );
        }
        if dismissed != 0 {
            return crate::err(
                "not_found",
                format!("信 {id}（mail:{state}:{id}）的警报已经清除过了"),
            );
        }
        let now = aigit_plugin_kit::now().max(1);
        tx.execute(
            "UPDATE mail SET dismissed=?2 WHERE id=?1 AND dismissed=0",
            params![id, now],
        )?;
        tx.commit()?;
        Ok(format!("mail:{state}:{id}"))
    }

    /// 把所有尚未清除的异常信（`failed`、`aborted`、`dir_gone`）记为已清，保留审计记录；
    /// `new` 的信不动。
    pub fn dismiss_all(&self) -> Result<Vec<String>> {
        let tx = Transaction::new_unchecked(&self.db, TransactionBehavior::Immediate)?;
        let items: Vec<(i64, String)> = {
            let mut stmt = tx.prepare(
                "SELECT id, state FROM mail WHERE state IN ('failed', 'aborted', 'dir_gone') AND dismissed = 0 ORDER BY id",
            )?;
            let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
            rows.collect::<rusqlite::Result<_>>()?
        };
        if !items.is_empty() {
            let now = aigit_plugin_kit::now().max(1);
            tx.execute(
                "UPDATE mail SET dismissed=?1 WHERE state IN ('failed', 'aborted', 'dir_gone') AND dismissed = 0",
                [now],
            )?;
        }
        tx.commit()?;
        Ok(items
            .into_iter()
            .map(|(id, state)| format!("mail:{state}:{id}"))
            .collect())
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
        dismissed: r.get(8)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mem_mailbox() -> MailBox {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(SCHEMA).unwrap();
        migrate(&db).unwrap();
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

    /// 回归 #54/#70：`undone()` 和 `pending()` 走部分索引，不随历史 `done`/已清除信件数全表扫描。
    #[test]
    fn undone_and_pending_use_partial_indexes_over_many_done_mails() {
        let mb = mem_mailbox();
        let plan_undone = query_plan(
            &mb.db,
            "SELECT id, machine, change, path, args, state, result, created, dismissed FROM mail WHERE state != 'done' AND dismissed = 0 ORDER BY id",
            [],
        );
        assert!(
            plan_undone.contains("mail_undone_active"),
            "undone 应命中部分索引 mail_undone_active：{plan_undone}"
        );
        let plan_pending = query_plan(
            &mb.db,
            "SELECT id, machine, change, path, args, state, result, created, dismissed FROM mail WHERE machine=?1 AND state='new' ORDER BY id",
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
        let failed_id = undone[1].id;
        mb.dismiss(failed_id, "failed").unwrap();
        assert_eq!(mb.undone().unwrap().len(), 2, "已清除的信跳过 undone");
        assert_eq!(mb.pending("m0").unwrap().len(), 1);
        assert!(
            dt_undone < std::time::Duration::from_millis(200),
            "5000 条已完成信下 undone() 不应全表扫描：{dt_undone:?}"
        );
    }

    /// 回归 #70：旧版 `mail.db` 缺少 `dismissed` 列时，`MailBox::open` 在线迁移并保留旧记录。
    #[test]
    fn old_mail_db_migrates_dismissed_column() {
        let root = std::env::temp_dir().join(format!(
            "aigit-up-mail-mig-{}-{}",
            std::process::id(),
            aigit_plugin_kit::now()
        ));
        let _ = std::fs::remove_dir_all(&root);
        let up = root.join("upstream");
        std::fs::create_dir_all(&up).unwrap();
        let db = Connection::open(up.join("mail.db")).unwrap();
        db.execute_batch(
            "CREATE TABLE mail(
                 id INTEGER PRIMARY KEY AUTOINCREMENT, machine TEXT NOT NULL, change TEXT NOT NULL,
                 path TEXT NOT NULL, args TEXT NOT NULL, state TEXT NOT NULL DEFAULT 'new',
                 result TEXT NOT NULL DEFAULT '', created INTEGER NOT NULL, updated INTEGER NOT NULL);
             CREATE INDEX mail_undone ON mail(id) WHERE state != 'done';
             INSERT INTO mail(machine, change, path, args, state, result, created, updated)
                 VALUES('m1', 'cccccccc', '/wt', '[\"status\"]', 'failed', 'boom', 100, 101);
             INSERT INTO mail(machine, change, path, args, state, result, created, updated)
                 VALUES('m1', 'dddddddd', '/wt', '[\"status\"]', 'new', '', 102, 102);",
        )
        .unwrap();
        drop(db);

        let mb = MailBox::open(&root).unwrap();
        let undone = mb.undone().unwrap();
        assert_eq!(undone.len(), 2);
        assert_eq!(undone[0].dismissed, 0);
        assert_eq!(mb.dismiss(1, "failed").unwrap(), "mail:failed:1");
        assert_eq!(mb.undone().unwrap().len(), 1);
        let all = mb.all().unwrap();
        assert_eq!(all.len(), 2, "审计记录必须保留");
        assert!(all[0].dismissed > 0);
        let _ = std::fs::remove_dir_all(&root);
    }

    // 审查“拿不准”#1：open_db 显式设 PRAGMA synchronous=FULL（数值 2），保证取信和 sending 落盘。
    #[test]
    fn open_db_sets_synchronous_full() {
        let root = std::env::temp_dir().join(format!(
            "aigit-up-sync-full-{}-{}",
            std::process::id(),
            aigit_plugin_kit::now()
        ));
        let _ = std::fs::remove_dir_all(&root);
        let st = crate::local::State::open(&root).unwrap();
        let mb = MailBox::open(&root).unwrap();
        let srv = crate::server_state::ServerState::open(&root).unwrap();
        for db in [&st.db, &mb.db] {
            let sync: i64 = db
                .query_row("PRAGMA synchronous", [], |r| r.get(0))
                .unwrap();
            assert_eq!(sync, 2, "PRAGMA synchronous 应为 FULL(2)");
        }
        drop(srv);
        let _ = std::fs::remove_dir_all(&root);
    }
}
