//! 本机 `state.db` 里的排队请求（`requests`）与被顶替/取消兜底队列（`superseded`）。

use super::State;
use crate::Result;
use rusqlite::{OptionalExtension, params};

const REQUEST_COLS: &str =
    "entry, change, version, state, server_entry, reason, reverts, rollback_to, who";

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
    /// `sent` 在服务器上排着，`cancel_pending` 已记取消意图、待向服务器确认，
    /// `settling` 服务器已落、等本机跟上主干或收尾，`landed` 服务器落了，
    /// `noop` 服务器判定没有改动，`canceling` 服务器或本机放行取消、等本机队列收尾，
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
    pub local_entry: i64,
    pub change: String,
    pub version: String,
    pub reverts: String,
    pub rollback_to: String,
    pub server_entry: Option<i64>,
    pub created: i64,
}

impl State {
    fn request_cols(&self) -> &'static str {
        if self.has_req_extras {
            REQUEST_COLS
        } else {
            "entry, change, version, state, server_entry, reason, '', '', ''"
        }
    }

    pub fn request(&self, entry: i64) -> Result<Option<Request>> {
        let sql = format!(
            "SELECT {} FROM requests WHERE entry=?1",
            self.request_cols()
        );
        Ok(self.db.query_row(&sql, [entry], read_request).optional()?)
    }

    pub fn requests(&self, states: &[&str]) -> Result<Vec<Request>> {
        let list = states
            .iter()
            .map(|s| format!("'{s}'"))
            .collect::<Vec<_>>()
            .join(",");
        let sql = format!(
            "SELECT {} FROM requests WHERE state IN ({list}) ORDER BY entry",
            self.request_cols()
        );
        let mut stmt = self.db.prepare(&sql)?;
        let rows = stmt.query_map([], read_request)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// 落地前程序问到的请求：新的，或者换了版本的，记成 `new`。
    /// 换掉还在等服务器结果的旧版本时，清掉旧的 `server_entry` 并记进 `superseded`，
    /// 下次同步到服务器上取消，免得旧版还能落地。
    pub fn ask(&self, ask: Ask<'_>) -> Result<Request> {
        self.ask_with_attempt(ask, 1)
    }

    /// 同 [`Self::ask`]，带内核传入的询问次数 `attempt`（从 1 起）：
    /// 若本地库里缺该行且 `attempt > 1`（说明 `state.db` 曾丢失、内核在重问），
    /// 按可能已送出记成 `sending`，避免后续取消走“未送出仅本地取消”而漏掉服务器上的排队（upformal3 #20）。
    pub fn ask_with_attempt(&self, ask: Ask<'_>, attempt: i64) -> Result<Request> {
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
            let now = aigit_plugin_kit::now();
            // 从没送出过（`new`）的请求被原位换掉时不写 `superseded`（M9 第 3 点）。
            if let Some(old) = &old
                && matches!(old.state.as_str(), "sending" | "sent" | "cancel_pending")
            {
                tx.execute(
                    "INSERT INTO superseded(change, version, server_entry, reverts, rollback_to, local_entry, created)
                     VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                    params![
                        old.change,
                        old.version,
                        old.server_entry,
                        old.reverts,
                        old.rollback_to,
                        old.entry,
                        now,
                    ],
                )?;
            }
            let init_state = if old.is_none() && attempt > 1 {
                "sending"
            } else {
                "new"
            };
            tx.execute(
                "INSERT INTO requests(entry, change, version, state, server_entry, updated, reverts, rollback_to, who)
                 VALUES(?1, ?2, ?3, ?4, NULL, ?5, ?6, ?7, ?8)
                 ON CONFLICT(entry) DO UPDATE SET change=excluded.change, version=excluded.version,
                 state=excluded.state, server_entry=NULL, reason='', updated=excluded.updated,
                 reverts=excluded.reverts, rollback_to=excluded.rollback_to, who=excluded.who",
                params![
                    ask.entry,
                    ask.change,
                    ask.version,
                    init_state,
                    now,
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
        local_entry: i64,
        change: &str,
        version: &str,
        reverts: &str,
        rollback_to: &str,
        server_entry: Option<i64>,
    ) -> Result<()> {
        self.db.execute(
            "INSERT INTO superseded(change, version, server_entry, reverts, rollback_to, local_entry, created)
             VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                change,
                version,
                server_entry,
                reverts,
                rollback_to,
                local_entry,
                aigit_plugin_kit::now(),
            ],
        )?;
        Ok(())
    }

    pub fn superseded(&self) -> Result<Vec<Superseded>> {
        let mut stmt = self.db.prepare(
            "SELECT id, change, version, server_entry, reverts, rollback_to, local_entry, created
             FROM superseded ORDER BY id",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok(Superseded {
                id: r.get(0)?,
                change: r.get(1)?,
                version: r.get(2)?,
                server_entry: r.get(3)?,
                reverts: r.get(4)?,
                rollback_to: r.get(5)?,
                local_entry: r.get(6)?,
                created: r.get(7)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn clear_superseded(&self, id: i64) -> Result<()> {
        self.db
            .execute("DELETE FROM superseded WHERE id=?1", [id])?;
        Ok(())
    }

    /// 记录 `superseded` 项已查到的服务器排队号（如服务器正在 `landing` 或 `cancel_pending` 需留待下轮重试，M6/S10）。
    pub fn set_superseded_server_entry(&self, id: i64, server_entry: i64) -> Result<()> {
        self.db.execute(
            "UPDATE superseded SET server_entry=?2 WHERE id=?1",
            params![id, server_entry],
        )?;
        Ok(())
    }

    /// 原子按完整目标把还在路上的请求（`sending`/`sent`）标成 `cancel_pending`，或补建缺失行；
    /// 若本机库里该 `entry` 已被不同目标占用则返回 `Ok(None)`（绝不串行取消新版，S5）。
    pub fn mark_cancel_pending_exact(&self, ask: Ask<'_>) -> Result<Option<Request>> {
        let tx = self.write_tx()?;
        let sql = format!("SELECT {REQUEST_COLS} FROM requests WHERE entry=?1");
        let existing = tx.query_row(&sql, [ask.entry], read_request).optional()?;
        let now = aigit_plugin_kit::now();
        let row = match existing {
            None => {
                tx.execute(
                    "INSERT INTO requests(entry, change, version, state, server_entry, updated, reverts, rollback_to, who)
                     VALUES(?1, ?2, ?3, 'cancel_pending', NULL, ?4, ?5, ?6, ?7)",
                    params![
                        ask.entry,
                        ask.change,
                        ask.version,
                        now,
                        ask.reverts,
                        ask.rollback_to,
                        ask.who,
                    ],
                )?;
                tx.query_row(&sql, [ask.entry], read_request).optional()?
            }
            Some(old) => {
                if old.change != ask.change
                    || old.version != ask.version
                    || old.reverts != ask.reverts
                    || old.rollback_to != ask.rollback_to
                {
                    tx.commit()?;
                    return Ok(None);
                }
                if matches!(old.state.as_str(), "sending" | "sent" | "cancel_pending") {
                    tx.execute(
                        "UPDATE requests SET state='cancel_pending', updated=?2 WHERE entry=?1",
                        params![ask.entry, now],
                    )?;
                    tx.query_row(&sql, [ask.entry], read_request).optional()?
                } else {
                    Some(old)
                }
            }
        };
        tx.commit()?;
        Ok(row)
    }

    /// 当确认内核已把 `entry` 原位换成 `ask`（还未触发 `pre-land(land)`）而用户立刻取消新版时：
    /// 把旧行（若曾送出）移入 `superseded`，并把 `entry` 换成 `ask` 的 `canceling` 行（S5）。
    pub fn replace_with_canceling(&self, ask: Ask<'_>) -> Result<()> {
        let tx = self.write_tx()?;
        let sql = format!("SELECT {REQUEST_COLS} FROM requests WHERE entry=?1");
        let old = tx.query_row(&sql, [ask.entry], read_request).optional()?;
        let now = aigit_plugin_kit::now();
        if let Some(old) = &old
            && matches!(old.state.as_str(), "sending" | "sent" | "cancel_pending")
        {
            tx.execute(
                "INSERT INTO superseded(change, version, server_entry, reverts, rollback_to, local_entry, created)
                 VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                params![
                    old.change,
                    old.version,
                    old.server_entry,
                    old.reverts,
                    old.rollback_to,
                    old.entry,
                    now,
                ],
            )?;
        }
        tx.execute(
            "INSERT INTO requests(entry, change, version, state, server_entry, reason, updated, reverts, rollback_to, who)
             VALUES(?1, ?2, ?3, 'canceling', NULL, '本机取消了', ?4, ?5, ?6, ?7)
             ON CONFLICT(entry) DO UPDATE SET change=excluded.change, version=excluded.version,
             state='canceling', server_entry=NULL, reason='本机取消了', updated=excluded.updated,
             reverts=excluded.reverts, rollback_to=excluded.rollback_to, who=excluded.who",
            params![
                ask.entry,
                ask.change,
                ask.version,
                now,
                ask.reverts,
                ask.rollback_to,
                ask.who,
            ],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// 并发取消把 `sending` 改成了 `cancel_pending` 时，把刚收到的 `server_entry` 补写回去（S4）。
    pub fn set_server_entry_if_cancel_pending(
        &self,
        entry: i64,
        version: &str,
        server_entry: Option<i64>,
    ) -> Result<bool> {
        let Some(se) = server_entry else {
            return Ok(false);
        };
        let n = self.db.execute(
            "UPDATE requests SET server_entry=COALESCE(?3, server_entry), updated=?4
             WHERE entry=?1 AND version=?2 AND state='cancel_pending'",
            params![entry, version, se, aigit_plugin_kit::now()],
        )?;
        Ok(n > 0)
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
