//! 服务器上的信箱：给别的机器上的目录的 aigit 命令，每台机器一个。
//!
//! 存在服务器数据目录的 `upstream/mail.db` 里。信件状态、合法值与 30 天保留期统一取自
//! `aigit_plugin_kit::tell::{MailState, MAIL_KEEP_SECS}`；建表、索引与旧库迁移仅在写路径
//! `MailBox::open` 的事务内执行，只读路径一律走 `MailBox::open_readonly`。

#[cfg(test)]
mod tests;

use crate::Result;
use crate::compat::MailReadCompat;
use crate::db::{has_table, open_db, open_db_readonly, truncate_utf8, write_tx};
pub use aigit_plugin_kit::tell::{MAIL_KEEP_SECS, MailState};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// 摘要视图（`status`、`mail ls`）里 `result` 的字节上限；完整内容用 `mail show <号>` 查看（S17/M11）。
pub const MAX_SUMMARY_RESULT_BYTES: usize = 4096;
/// 警报文字（`alarms[].text`）里附带的信件 `result` 字节上限，避免单封大输出撑破 4 MiB 限制（S17）。
pub const MAX_ALARM_RESULT_BYTES: usize = 512;

/// 把一组状态常量拼成 SQL `IN (...)` 字面量列表（保持部分索引谓词可被 SQLite 查询计划命中）。
pub(crate) fn sql_in_states(states: &[&str]) -> String {
    states
        .iter()
        .map(|s| format!("'{s}'"))
        .collect::<Vec<_>>()
        .join(", ")
}

pub struct MailBox {
    db: Connection,
    compat: MailReadCompat,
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
    /// 可选结构化元信息（由 `at --input-json` 写入，如 `{"confirm_only": true}`）。
    pub meta: Option<Value>,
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
    /// 完整信件 JSON（含原样 `stdin`、`meta` 与完整 `result`）：只供 `op:"mail"` 与 `mail show <号>` 使用。
    pub fn to_full_json(&self) -> Value {
        json!({
            "id": self.id, "machine": self.machine, "change": self.change, "dir": self.path,
            "args": self.args, "stdin": self.stdin, "meta": self.meta,
            "state": self.state, "result": self.result,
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
            meta: v.get("meta").filter(|m| !m.is_null()).cloned(),
            state: v["state"]
                .as_str()
                .unwrap_or(MailState::New.as_str())
                .to_string(),
            result: v["result"].as_str().unwrap_or("").to_string(),
            created: v["created"].as_i64().unwrap_or(0),
            updated: v["updated"].as_i64().unwrap_or(0),
            dismissed: v["dismissed"].as_i64().unwrap_or(0),
        })
    }
}

const BOX_ID_KEY: &str = "box_id";

fn schema() -> String {
    format!(
        "
CREATE TABLE IF NOT EXISTS meta(key TEXT PRIMARY KEY, value TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS mail(
    id INTEGER PRIMARY KEY AUTOINCREMENT, machine TEXT NOT NULL, change TEXT NOT NULL,
    path TEXT NOT NULL, args TEXT NOT NULL, stdin TEXT, meta TEXT,
    state TEXT NOT NULL DEFAULT '{}',
    result TEXT NOT NULL DEFAULT '', created INTEGER NOT NULL, updated INTEGER NOT NULL,
    dismissed INTEGER NOT NULL DEFAULT 0, claim TEXT NOT NULL DEFAULT '');
CREATE INDEX IF NOT EXISTS mail_pending_active ON mail(machine, id) WHERE state IN ({});
CREATE INDEX IF NOT EXISTS mail_undone_active ON mail(id) WHERE state != '{}' AND dismissed = 0;
CREATE INDEX IF NOT EXISTS mail_ended_old ON mail(updated) WHERE state IN ({});
CREATE INDEX IF NOT EXISTS mail_state ON mail(state);",
        MailState::New.as_str(),
        sql_in_states(&MailState::ACTIVE_NAMES),
        MailState::Done.as_str(),
        sql_in_states(&MailState::TERMINAL_NAMES),
    )
}

/// 一封未完成/异常信件对应的警报 `kind`（不认识的状态归入 `mail:unknown:<id>`）。
pub fn mail_alarm_kind(id: i64, state: &str) -> String {
    match MailState::parse(state) {
        Some(s) if s.is_trouble() => format!("mail:{}:{id}", s.as_str()),
        None => format!("mail:unknown:{id}"),
        Some(s) => format!("mail:{}:{id}", s.as_str()),
    }
}

impl MailBox {
    fn path(data_dir: &Path) -> PathBuf {
        data_dir.join("upstream").join("mail.db")
    }

    /// 写路径打开 `mail.db`：建表、迁移与建索引全部在事务内完成。
    pub fn open(data_dir: &Path) -> Result<Self> {
        let db = open_db(&Self::path(data_dir), &schema())?;
        crate::compat::migrate_mail_db(&db, BOX_ID_KEY)?;
        Ok(Self {
            db,
            compat: MailReadCompat::CURRENT,
        })
    }

    /// 仅当 `mail.db` 已存在时按读写打开（避免在无信箱仓库上凭空建库）。
    pub fn open_existing(data_dir: &Path) -> Result<Option<Self>> {
        if !Self::path(data_dir).is_file() {
            return Ok(None);
        }
        Self::open(data_dir).map(Some)
    }

    /// 严格只读地打开已存在的 `mail.db`（不建文件、不切 WAL、不跑迁移 DDL）。
    pub fn open_readonly(data_dir: &Path) -> Result<Option<Self>> {
        let Some(db) = open_db_readonly(&Self::path(data_dir))? else {
            return Ok(None);
        };
        if !has_table(&db, "mail")? {
            return Ok(None);
        }
        let compat = MailReadCompat::probe(&db);
        Ok(Some(Self { db, compat }))
    }

    fn select_cols(&self) -> String {
        let meta_col = self.compat.meta_col_expr();
        format!(
            "id, machine, change, path, args, stdin, {meta_col}, state, result, created, updated, dismissed"
        )
    }

    /// 这个信箱的持久随机标识；只读打开缺 `meta` 表的旧库时返回 `Ok(None)`。
    pub fn box_id_opt(&self) -> Result<Option<String>> {
        if !self.compat.has_meta_table {
            return Ok(None);
        }
        Ok(self
            .db
            .query_row("SELECT value FROM meta WHERE key=?1", [BOX_ID_KEY], |r| {
                r.get(0)
            })
            .optional()?)
    }

    /// 这个信箱的持久随机标识（写路径保证已写入）。
    pub fn box_id(&self) -> Result<String> {
        self.box_id_opt()?
            .ok_or_else(|| crate::Error::new("db", "信箱缺少 box_id 元信息"))
    }

    /// 原子把 `new` 信标为 `taken` 并记下 `claim` 口令（`synchronous=FULL` 落盘）：
    /// - 同口令重试/重包：仍返回 `(true, "taken")`；
    /// - 不同口令（上次取走后客户端 `state.db` 丢失）：返回 `(false, "taken")`，客户端绝不重跑；
    /// - 已终结或不存在：返回 `(false, state)`。
    pub fn take(&self, id: i64, claim: &str) -> Result<(bool, String)> {
        self.take_inner(None, id, claim)
    }

    /// 同 [`take`](Self::take)，但校验信件归属 `machine`（不存在或属于别机时一律报 `not_found`）。
    pub fn take_for(&self, machine: &str, id: i64, claim: &str) -> Result<(bool, String)> {
        self.take_inner(Some(machine), id, claim)
    }

    fn take_inner(&self, owner: Option<&str>, id: i64, claim: &str) -> Result<(bool, String)> {
        let tx = write_tx(&self.db)?;
        let found: Option<(String, String)> = match owner {
            Some(machine) => tx
                .query_row(
                    "SELECT state, claim FROM mail WHERE id=?1 AND machine=?2",
                    params![id, machine],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?,
            None => tx
                .query_row("SELECT state, claim FROM mail WHERE id=?1", [id], |r| {
                    Ok((r.get(0)?, r.get(1)?))
                })
                .optional()?,
        };
        let Some((state, old_claim)) = found else {
            if owner.is_some() {
                return crate::err("not_found", format!("信箱里没有给本机的第 {id} 封信"));
            }
            return Ok((false, String::new()));
        };
        let out = match MailState::parse(&state) {
            Some(MailState::New) => {
                let now = aigit_plugin_kit::now();
                tx.execute(
                    "UPDATE mail SET state=?4, claim=?2, updated=?3 WHERE id=?1 AND state=?5",
                    params![
                        id,
                        claim,
                        now,
                        MailState::Taken.as_str(),
                        MailState::New.as_str()
                    ],
                )?;
                (true, MailState::Taken.as_str().to_string())
            }
            Some(MailState::Taken) if !old_claim.is_empty() && old_claim == claim => {
                (true, MailState::Taken.as_str().to_string())
            }
            _ => (false, state),
        };
        tx.commit()?;
        Ok(out)
    }

    pub fn put_with_stdin(
        &self,
        machine: &str,
        change: &str,
        path: &str,
        args: &[String],
        stdin: Option<&str>,
    ) -> Result<i64> {
        self.put_full(machine, change, path, args, stdin, None)
    }

    pub fn put_full(
        &self,
        machine: &str,
        change: &str,
        path: &str,
        args: &[String],
        stdin: Option<&str>,
        meta: Option<&Value>,
    ) -> Result<i64> {
        let now = aigit_plugin_kit::now();
        let meta_text = meta.filter(|v| !v.is_null()).map(Value::to_string);
        self.db.execute(
            "INSERT INTO mail(machine, change, path, args, stdin, meta, created, updated) VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?7)",
            params![machine, change, path, json!(args).to_string(), stdin, meta_text, now],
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
            conds.push(format!(
                "state != '{}' AND dismissed = 0",
                MailState::Done.as_str()
            ));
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
        let filter = format!(
            "WHERE machine=?1 AND state IN ({})",
            sql_in_states(&MailState::ACTIVE_NAMES)
        );
        self.select(&filter, [machine])
    }

    /// 还没跑完且未清除的信（含异常终态与不认识的状态），`status` 用。
    pub fn undone(&self) -> Result<Vec<Mail>> {
        let filter = format!(
            "WHERE state != '{}' AND dismissed = 0",
            MailState::Done.as_str()
        );
        self.select(&filter, [])
    }

    /// 按状态统计信箱里全部信件的封数（严格只读，供服务器 `status` 全局汇总使用）。
    pub fn state_counts(&self) -> Result<BTreeMap<String, i64>> {
        let mut stmt = self
            .db
            .prepare("SELECT state, COUNT(*) FROM mail GROUP BY state")?;
        let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))?;
        let mut counts = BTreeMap::new();
        for row in rows {
            let (state, count) = row?;
            counts.insert(state, count);
        }
        Ok(counts)
    }

    /// 把发往已注销机器的所有未完成（`new`/`taken`）信标成 `aborted`，不再报 `mail:stale`。
    pub fn abort_for_machine(&self, machine: &str, reason: &str) -> Result<Vec<i64>> {
        let tx = write_tx(&self.db)?;
        let active = sql_in_states(&MailState::ACTIVE_NAMES);
        let ids: Vec<i64> = {
            let sql =
                format!("SELECT id FROM mail WHERE machine=?1 AND state IN ({active}) ORDER BY id");
            let mut stmt = tx.prepare(&sql)?;
            let rows = stmt.query_map([machine], |r| r.get(0))?;
            rows.collect::<rusqlite::Result<_>>()?
        };
        if !ids.is_empty() {
            let now = aigit_plugin_kit::now();
            let sql = format!(
                "UPDATE mail SET state=?4, result=?2, updated=?3 WHERE machine=?1 AND state IN ({active})"
            );
            tx.execute(
                &sql,
                params![machine, reason, now, MailState::Aborted.as_str()],
            )?;
        }
        tx.commit()?;
        Ok(ids)
    }

    /// 把一封异常信（`failed`/`aborted`/`dir_gone` 或不认识的状态）记为已清，保留行作审计记录。
    /// 仍是 `new`/`taken` 或已 `done` 时显式拒绝。
    pub fn dismiss(&self, id: i64, expected_state: &str) -> Result<String> {
        let tx = write_tx(&self.db)?;
        let found: Option<(String, i64)> = tx
            .query_row("SELECT state, dismissed FROM mail WHERE id=?1", [id], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .optional()?;
        let Some((state, dismissed)) = found else {
            return crate::err("not_found", format!("信箱里没有第 {id} 封信"));
        };
        match MailState::parse(&state) {
            Some(s) if s.is_active() => {
                return crate::err(
                    "cannot_dismiss",
                    format!(
                        "信 {id} 还在等待本机执行或回报（{state}），不能清除：等对方跑完回报，或排查对方为什么没连上"
                    ),
                );
            }
            Some(MailState::Done) => {
                return crate::err(
                    "cannot_dismiss",
                    format!("信 {id} 已经正常跑完，不是警报，无需清除"),
                );
            }
            Some(s) => {
                if s.as_str() != expected_state {
                    return crate::err(
                        "not_found",
                        format!(
                            "信 {id} 当前状态是 {state}，不是 {expected_state}；请用 mail:{state}:{id}"
                        ),
                    );
                }
            }
            None => {
                if expected_state != "unknown" {
                    return crate::err(
                        "not_found",
                        format!("信 {id} 的状态 {state:?} 不在已知状态里，请用 mail:unknown:{id}"),
                    );
                }
            }
        }
        let kind = mail_alarm_kind(id, &state);
        if dismissed != 0 {
            return crate::err("not_found", format!("信 {id}（{kind}）的警报已经清除过了"));
        }
        let now = aigit_plugin_kit::now().max(1);
        tx.execute(
            "UPDATE mail SET dismissed=?2 WHERE id=?1 AND dismissed=0",
            params![id, now],
        )?;
        tx.commit()?;
        Ok(kind)
    }

    /// 把所有尚未清除的异常信（`failed`/`aborted`/`dir_gone` 以及不认识的状态）记为已清，
    /// 保留审计记录；`new`/`taken`/`done` 不动。
    pub fn dismiss_all(&self) -> Result<Vec<String>> {
        let tx = write_tx(&self.db)?;
        let skip = sql_in_states(&[
            MailState::New.as_str(),
            MailState::Taken.as_str(),
            MailState::Done.as_str(),
        ]);
        let items: Vec<(i64, String)> = {
            let sql = format!(
                "SELECT id, state FROM mail WHERE state NOT IN ({skip}) AND dismissed = 0 ORDER BY id"
            );
            let mut stmt = tx.prepare(&sql)?;
            let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
            rows.collect::<rusqlite::Result<_>>()?
        };
        if !items.is_empty() {
            let now = aigit_plugin_kit::now().max(1);
            let sql = format!(
                "UPDATE mail SET dismissed=?1 WHERE state NOT IN ({skip}) AND dismissed = 0"
            );
            tx.execute(&sql, [now])?;
        }
        tx.commit()?;
        Ok(items
            .into_iter()
            .map(|(id, state)| mail_alarm_kind(id, &state))
            .collect())
    }

    /// 那台机器回报了：记下结果。非法终态显式报错（S22）；已经回报过的不改（重复的回报）。
    /// 任意终态落盘后按统一规则清理 30 天前已结束的信件。
    pub fn done(&self, id: i64, state: &str, result: &str) -> Result<bool> {
        self.done_inner(None, id, state, result)
    }

    /// 同 [`done`](Self::done)，但校验信件归属 `machine`（不存在或属于别机时一律报 `not_found`）。
    pub fn done_for(&self, machine: &str, id: i64, state: &str, result: &str) -> Result<bool> {
        self.done_inner(Some(machine), id, state, result)
    }

    fn done_inner(&self, owner: Option<&str>, id: i64, state: &str, result: &str) -> Result<bool> {
        if !MailState::parse(state).is_some_and(MailState::is_terminal) {
            return crate::err(
                "usage",
                format!(
                    "不认识的信件终态：{state}（支持：{}）",
                    MailState::TERMINAL_NAMES.join("、")
                ),
            );
        }
        let now = aigit_plugin_kit::now();
        let active = sql_in_states(&MailState::ACTIVE_NAMES);
        let n = if let Some(machine) = owner {
            let tx = write_tx(&self.db)?;
            let exists: Option<i64> = tx
                .query_row(
                    "SELECT 1 FROM mail WHERE id=?1 AND machine=?2",
                    params![id, machine],
                    |r| r.get(0),
                )
                .optional()?;
            if exists.is_none() {
                return crate::err("not_found", format!("信箱里没有给本机的第 {id} 封信"));
            }
            let sql = format!(
                "UPDATE mail SET state=?2, result=?3, updated=?4 WHERE id=?1 AND machine=?5 AND state IN ({active})"
            );
            let n = tx.execute(&sql, params![id, state, result, now, machine])?;
            tx.commit()?;
            n
        } else {
            let sql = format!(
                "UPDATE mail SET state=?2, result=?3, updated=?4 WHERE id=?1 AND state IN ({active})"
            );
            self.db.execute(&sql, params![id, state, result, now])?
        };
        if n > 0 {
            let _ = self.prune_ended(now - MAIL_KEEP_SECS);
        }
        Ok(n > 0)
    }

    /// 清理超过 30 天保留期且已结束（`done`/`failed`/`aborted`/`dir_gone`）的信件；
    /// `new`/`taken` 永不自动删。与客户端 `State::prune_mail` 采用同一条规则。
    pub fn prune_ended(&self, before: i64) -> Result<usize> {
        let sql = format!(
            "DELETE FROM mail WHERE state IN ({}) AND updated < ?1",
            sql_in_states(&MailState::TERMINAL_NAMES)
        );
        Ok(self.db.execute(&sql, [before])?)
    }
}

fn read_mail(r: &rusqlite::Row) -> rusqlite::Result<Mail> {
    let args: String = r.get(4)?;
    let meta_raw: Option<String> = r.get(6)?;
    let meta = meta_raw.and_then(|s| serde_json::from_str::<Value>(&s).ok());
    Ok(Mail {
        id: r.get(0)?,
        machine: r.get(1)?,
        change: r.get(2)?,
        path: r.get(3)?,
        args: serde_json::from_str(&args).unwrap_or_default(),
        stdin: r.get(5)?,
        meta,
        state: r.get(7)?,
        result: r.get(8)?,
        created: r.get(9)?,
        updated: r.get(10)?,
        dismissed: r.get(11)?,
    })
}
