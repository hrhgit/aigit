//! 服务器上的信箱：给别的机器上的目录的 aigit 命令，每台机器一个。
//!
//! 存在服务器数据目录的 `upstream/mail.db` 里。每封有编号；那台机器跑完回报，
//! 这里记成 `done`（跑成了）、`failed`（跑失败）、`aborted`（跑时被停掉）或 `dir_gone`（目录没了）。

use crate::Result;
pub use crate::db::open_db;
use crate::db::{has_column, open_db_readonly, truncate_utf8};
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use serde_json::{Value, json};
use std::path::Path;

/// 摘要视图（`status`、`mail ls`）里 `result` 的字节上限；完整内容用 `mail show <号>` 查看（S17/M11）。
pub const MAX_SUMMARY_RESULT_BYTES: usize = 4096;
/// 警报文字（`alarms[].text`）里附带的信件 `result` 字节上限，避免单封大输出撑破 4 MiB 限制（S17）。
pub const MAX_ALARM_RESULT_BYTES: usize = 512;
/// `mail_done` 接受的合法终态（S22）。
pub const TERMINAL_STATES: [&str; 4] = ["done", "failed", "aborted", "dir_gone"];

pub struct MailBox {
    db: Connection,
    has_stdin: bool,
    has_dismissed: bool,
}

/// 一封信。
#[derive(Debug, Clone)]
pub struct Mail {
    pub id: i64,
    pub machine: String,
    pub change: String,
    pub path: String,
    pub args: Vec<String>,
    /// 可选标准输入文本（透传给目标目录里的 aigit 命令，如 `agent tell --paths-from -`）。
    pub stdin: Option<String>,
    pub state: String,
    pub result: String,
    pub created: i64,
    pub updated: i64,
    pub dismissed: i64,
}

/// 列出信箱时的筛选条件（`aigit upstream mail ls`）。
#[derive(Debug, Default, Clone)]
pub struct MailFilter {
    pub all: bool,
    pub state: Option<String>,
    pub machine: Option<String>,
    pub change: Option<String>,
    pub limit: Option<usize>,
}

impl Mail {
    /// 完整信件 JSON（含原样 `stdin` 与完整 `result`）：只供 `op:"mail"` 投递与 `mail show <号>` 使用。
    pub fn to_full_json(&self) -> Value {
        json!({
            "id": self.id, "machine": self.machine, "change": self.change, "dir": self.path,
            "args": self.args, "stdin": self.stdin, "state": self.state, "result": self.result,
            "created": self.created, "updated": self.updated,
            "dismissed": (self.dismissed != 0).then_some(self.dismissed),
        })
    }

    /// 摘要信件 JSON（省略完整 `stdin`、附 `stdin_bytes`、截断 `result` 并标 `result_truncated`）：
    /// 供 `status` 与 `mail ls` 使用，避免大标准输入或大输出撑爆 `aigit status`（S17/M11）。
    pub fn to_summary_json(&self) -> Value {
        let (result, truncated) = truncate_utf8(&self.result, MAX_SUMMARY_RESULT_BYTES);
        json!({
            "id": self.id, "machine": self.machine, "change": self.change, "dir": self.path,
            "args": self.args, "stdin_bytes": self.stdin.as_ref().map(String::len),
            "state": self.state, "result": result, "result_truncated": truncated,
            "created": self.created, "updated": self.updated,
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
            stdin: v["stdin"].as_str().map(String::from),
            state: v["state"].as_str().unwrap_or("new").to_string(),
            result: v["result"].as_str().unwrap_or("").to_string(),
            created: v["created"].as_i64().unwrap_or(0),
            updated: v["updated"].as_i64().unwrap_or(0),
            dismissed: v["dismissed"].as_i64().unwrap_or(0),
        })
    }
}

/// 已完成的信保留这么久（30 天），之后在回报完成时自动清理（未完成或出错的信不删）。
pub const MAIL_KEEP_SECS: i64 = 30 * 86400;

const BOX_ID_KEY: &str = "box_id";

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS meta(key TEXT PRIMARY KEY, value TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS mail(
    id INTEGER PRIMARY KEY AUTOINCREMENT, machine TEXT NOT NULL, change TEXT NOT NULL,
    path TEXT NOT NULL, args TEXT NOT NULL, stdin TEXT, state TEXT NOT NULL DEFAULT 'new',
    result TEXT NOT NULL DEFAULT '', created INTEGER NOT NULL, updated INTEGER NOT NULL,
    dismissed INTEGER NOT NULL DEFAULT 0, claim TEXT NOT NULL DEFAULT '');
CREATE INDEX IF NOT EXISTS mail_done_old ON mail(updated) WHERE state = 'done';";

/// 过渡兼容：旧版 `mail.db` 缺 `dismissed`/`claim`/`stdin` 列、旧 `mail_pending` 索引或 `meta.box_id` 时
/// 在线补齐（集中在一处）；确认不再兼容 2026-12-09 之前创建的旧版 `mail.db` 后可删除加列和删旧索引分支。
/// 依赖新增列的部分索引放在加列之后建，避免旧库打开时先报 `no such column`。
fn migrate(db: &Connection) -> Result<()> {
    let mut stmt = db.prepare("PRAGMA table_info(mail)")?;
    let cols = stmt
        .query_map([], |r| r.get::<_, String>(1))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    drop(stmt);
    let need_dismissed = !cols.iter().any(|c| c == "dismissed");
    let need_claim = !cols.iter().any(|c| c == "claim");
    let need_stdin = !cols.iter().any(|c| c == "stdin");
    let has_box: Option<String> = db
        .query_row("SELECT value FROM meta WHERE key=?1", [BOX_ID_KEY], |r| {
            r.get(0)
        })
        .optional()?;
    if need_dismissed || need_claim || need_stdin || has_box.is_none() {
        let tx = Transaction::new_unchecked(db, TransactionBehavior::Immediate)?;
        if need_dismissed {
            tx.execute(
                "ALTER TABLE mail ADD COLUMN dismissed INTEGER NOT NULL DEFAULT 0",
                [],
            )?;
        }
        if need_claim {
            tx.execute(
                "ALTER TABLE mail ADD COLUMN claim TEXT NOT NULL DEFAULT ''",
                [],
            )?;
        }
        if need_stdin {
            tx.execute("ALTER TABLE mail ADD COLUMN stdin TEXT", [])?;
        }
        tx.execute(
            "INSERT OR IGNORE INTO meta(key, value) VALUES(?1, lower(hex(randomblob(16))))",
            [BOX_ID_KEY],
        )?;
        tx.commit()?;
    }
    db.execute("DROP INDEX IF EXISTS mail_pending", [])?;
    db.execute(
        "CREATE INDEX IF NOT EXISTS mail_pending_active ON mail(machine, id) WHERE state IN ('new', 'taken')",
        [],
    )?;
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
        Ok(Self {
            db,
            has_stdin: true,
            has_dismissed: true,
        })
    }

    /// 严格只读地打开已存在的 `mail.db`（不建文件、不切 WAL、不跑迁移 DDL，M1）。
    pub fn open_readonly(data_dir: &Path) -> Result<Option<Self>> {
        let Some(db) = open_db_readonly(&data_dir.join("upstream").join("mail.db"))? else {
            return Ok(None);
        };
        let has_stdin = has_column(&db, "mail", "stdin").unwrap_or(false);
        let has_dismissed = has_column(&db, "mail", "dismissed").unwrap_or(false);
        Ok(Some(Self {
            db,
            has_stdin,
            has_dismissed,
        }))
    }

    /// 仅当 `mail.db` 已存在时按读写打开。
    pub fn open_existing(data_dir: &Path) -> Result<Option<Self>> {
        if !data_dir.join("upstream").join("mail.db").is_file() {
            return Ok(None);
        }
        Self::open(data_dir).map(Some)
    }

    fn select_cols(&self) -> String {
        let stdin_col = if self.has_stdin { "stdin" } else { "NULL" };
        let dis_col = if self.has_dismissed { "dismissed" } else { "0" };
        format!(
            "id, machine, change, path, args, {stdin_col}, state, result, created, updated, {dis_col}"
        )
    }

    /// 这个信箱的持久随机标识（重建 `mail.db` 后会换一个，客户端按 `(box_id, id)` 防重）。
    pub fn box_id(&self) -> Result<String> {
        Ok(self
            .db
            .query_row("SELECT value FROM meta WHERE key=?1", [BOX_ID_KEY], |r| {
                r.get(0)
            })?)
    }

    /// 原子把 `new` 信标为 `taken` 并记下 `claim` 口令（`synchronous=FULL` 落盘）：
    /// - 同口令重试/重包：仍返回 `(true, "taken")`；
    /// - 不同口令（上次取走后客户端 `state.db` 丢失）：返回 `(false, "taken")`，客户端绝不重跑；
    /// - 已终结或不存在：返回 `(false, state)`。
    pub fn take(&self, id: i64, claim: &str) -> Result<(bool, String)> {
        let tx = Transaction::new_unchecked(&self.db, TransactionBehavior::Immediate)?;
        let found: Option<(String, String)> = tx
            .query_row("SELECT state, claim FROM mail WHERE id=?1", [id], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .optional()?;
        let Some((state, old_claim)) = found else {
            return Ok((false, String::new()));
        };
        let out = match state.as_str() {
            "new" => {
                let now = aigit_plugin_kit::now();
                tx.execute(
                    "UPDATE mail SET state='taken', claim=?2, updated=?3 WHERE id=?1 AND state='new'",
                    params![id, claim, now],
                )?;
                (true, "taken".to_string())
            }
            "taken" if !old_claim.is_empty() && old_claim == claim => (true, "taken".to_string()),
            _ => (false, state),
        };
        tx.commit()?;
        Ok(out)
    }

    pub fn put(&self, machine: &str, change: &str, path: &str, args: &[String]) -> Result<i64> {
        self.put_with_stdin(machine, change, path, args, None)
    }

    pub fn put_with_stdin(
        &self,
        machine: &str,
        change: &str,
        path: &str,
        args: &[String],
        stdin: Option<&str>,
    ) -> Result<i64> {
        let now = aigit_plugin_kit::now();
        self.db.execute(
            "INSERT INTO mail(machine, change, path, args, stdin, created, updated) VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?6)",
            params![machine, change, path, json!(args).to_string(), stdin, now],
        )?;
        Ok(self.db.last_insert_rowid())
    }

    fn select(&self, filter: &str, params: impl rusqlite::Params) -> Result<Vec<Mail>> {
        let cols = self.select_cols();
        let sql = format!("SELECT {cols} FROM mail {filter} ORDER BY id");
        let mut stmt = self.db.prepare(&sql)?;
        let rows = stmt.query_map(params, read_mail)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// 按信件号查完整记录（不论状态是否 `done` 或是否被 `dismiss`）。
    pub fn show(&self, id: i64) -> Result<Option<Mail>> {
        let cols = self.select_cols();
        let sql = format!("SELECT {cols} FROM mail WHERE id=?1");
        Ok(self.db.query_row(&sql, [id], read_mail).optional()?)
    }

    /// 按筛选条件列出信件（默认未完成且未清除；`--all` 含 `done` 与 `dismissed`；指定 `--state` 时按精确状态查）。
    pub fn list(&self, f: &MailFilter) -> Result<Vec<Mail>> {
        let mut conds: Vec<String> = vec![];
        let mut vals: Vec<rusqlite::types::Value> = vec![];
        if let Some(st) = &f.state {
            vals.push(st.clone().into());
            conds.push(format!("state = ?{}", vals.len()));
        } else if !f.all {
            if self.has_dismissed {
                conds.push("state != 'done' AND dismissed = 0".into());
            } else {
                conds.push("state != 'done'".into());
            }
        }
        if let Some(m) = &f.machine {
            vals.push(m.clone().into());
            let idx = vals.len();
            conds.push(format!("substr(machine, 1, length(?{idx})) = ?{idx}"));
        }
        if let Some(c) = &f.change {
            vals.push(c.clone().into());
            let idx = vals.len();
            conds.push(format!("substr(change, 1, length(?{idx})) = ?{idx}"));
        }
        let where_sql = if conds.is_empty() {
            String::new()
        } else {
            format!("WHERE {}", conds.join(" AND "))
        };
        let limit_sql = match f.limit {
            Some(n) => format!(" LIMIT {n}"),
            None => String::new(),
        };
        let cols = self.select_cols();
        let sql = format!("SELECT {cols} FROM mail {where_sql} ORDER BY id{limit_sql}");
        let mut stmt = self.db.prepare(&sql)?;
        let rows = stmt.query_map(rusqlite::params_from_iter(vals), read_mail)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// 还没回报的信，给 `machine` 的（含 `new` 和已取走未回报的 `taken`）。
    pub fn pending(&self, machine: &str) -> Result<Vec<Mail>> {
        self.select("WHERE machine=?1 AND state IN ('new', 'taken')", [machine])
    }

    /// 还没跑完且未清除的信（`new`、`taken`、`failed`、`aborted`、`dir_gone`），`status` 用。
    pub fn undone(&self) -> Result<Vec<Mail>> {
        if self.has_dismissed {
            self.select("WHERE state != 'done' AND dismissed = 0", [])
        } else {
            self.select("WHERE state != 'done'", [])
        }
    }

    /// 回报了但不是好好跑完、且未清除的（`dir_gone`、`failed`、`aborted`）。
    pub fn troubles(&self) -> Result<Vec<Mail>> {
        if self.has_dismissed {
            self.select(
                "WHERE state NOT IN ('new', 'taken', 'done') AND dismissed = 0",
                [],
            )
        } else {
            self.select("WHERE state NOT IN ('new', 'taken', 'done')", [])
        }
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
        if state == "new" || state == "taken" {
            return crate::err(
                "cannot_dismiss",
                format!(
                    "信 {id} 还在等待本机执行或回报（{state}），不能清除：等对方跑完回报，或排查对方为什么没连上"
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

    /// 那台机器回报了：记下结果。非法终态显式报错（S22）；已经回报过的不改（重复的回报）。
    pub fn done(&self, id: i64, state: &str, result: &str) -> Result<bool> {
        if !TERMINAL_STATES.contains(&state) {
            return crate::err(
                "usage",
                format!(
                    "不认识的信件终态：{state}（支持：{}）",
                    TERMINAL_STATES.join("、")
                ),
            );
        }
        let now = aigit_plugin_kit::now();
        let n = self.db.execute(
            "UPDATE mail SET state=?2, result=?3, updated=?4 WHERE id=?1 AND state IN ('new', 'taken')",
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
        stdin: r.get(5)?,
        state: r.get(6)?,
        result: r.get(7)?,
        created: r.get(8)?,
        updated: r.get(9)?,
        dismissed: r.get(10)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mem_mailbox() -> MailBox {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(SCHEMA).unwrap();
        migrate(&db).unwrap();
        MailBox {
            db,
            has_stdin: true,
            has_dismissed: true,
        }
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
            "SELECT id, machine, change, path, args, state, result, created, dismissed FROM mail WHERE machine=?1 AND state IN ('new', 'taken') ORDER BY id",
            ["m0"],
        );
        assert!(
            plan_pending.contains("mail_pending_active"),
            "pending 应命中部分索引 mail_pending_active：{plan_pending}"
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
        assert_eq!(mb.box_id().unwrap().len(), 32, "旧库迁移应补齐持久 box_id");
        let undone = mb.undone().unwrap();
        assert_eq!(undone.len(), 2);
        assert_eq!(undone[0].dismissed, 0);
        assert_eq!(mb.dismiss(1, "failed").unwrap(), "mail:failed:1");
        assert_eq!(mb.undone().unwrap().len(), 1);
        let all = mb.all().unwrap();
        assert_eq!(all.len(), 2, "审计记录必须保留");
        assert!(all[0].dismissed > 0);
        assert!(all[0].stdin.is_none());
        let id3 = mb
            .put_with_stdin("m1", "eeeeeeee", "/wt", &["status".into()], Some("a.rs\n"))
            .unwrap();
        let m3 = mb.show(id3).unwrap().unwrap();
        assert_eq!(m3.stdin.as_deref(), Some("a.rs\n"));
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
