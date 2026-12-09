//! 本机 `state.db` 里的待报信箱记录（按 `(box_id, id)` 隔离不同服务器或重建后的信箱）。
//!
//! 客户端只记服务器那边拿不到的两件事：
//! - 自己正在跑哪封信（`new` 待领口令 / `taken` 执行中口令），好在崩溃后接着办或报 `aborted`；
//! - 跑完了（`done`/`failed`/`aborted`/`dir_gone`）、还没报给服务器的结果。
//!
//! 服务器确认收到后立即删行；状态名统一使用服务器 `MailState`。

use super::State;
use crate::Result;
use crate::mail::MailState;
use rusqlite::{OptionalExtension, params};

/// 本机库里记着的一封待报信件。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalMail {
    pub box_id: String,
    pub id: i64,
    pub state: String,
    pub claim: String,
    pub result: String,
    pub updated: i64,
}

fn normalize_legacy_state(state: String) -> String {
    match state.as_str() {
        "claiming" => MailState::New.as_str().to_string(),
        "running" => MailState::Taken.as_str().to_string(),
        _ => state,
    }
}

impl State {
    pub fn mail_entry(&self, box_id: &str, id: i64) -> Result<Option<LocalMail>> {
        let where_extra = if self.has_mail_reported {
            " AND reported = 0"
        } else {
            ""
        };
        let box_col = if self.has_mail_box { "box_id" } else { "''" };
        let claim_col = if self.has_mail_claim { "claim" } else { "''" };
        let upd_col = if self.has_mail_box { "updated" } else { "0" };
        let sql = if self.has_mail_box {
            format!(
                "SELECT {box_col}, id, state, {claim_col}, result, {upd_col}
                 FROM mail WHERE box_id=?1 AND id=?2{where_extra}"
            )
        } else {
            format!(
                "SELECT {box_col}, id, state, {claim_col}, result, {upd_col}
                 FROM mail WHERE ''=?1 AND id=?2{where_extra}"
            )
        };
        Ok(self
            .db
            .query_row(&sql, params![box_id, id], read_local_mail)
            .optional()?)
    }

    /// 在向服务器发 `mail_take` 前先持久化一个 `new` 记录与随机口令 `claim`：
    /// 若该信已有口令，复用原口令以便 `mail_take` 丢包/丢回答后幂等重试。
    pub fn prepare_mail(&self, box_id: &str, id: i64) -> Result<String> {
        let tx = self.write_tx()?;
        let existing: Option<String> = tx
            .query_row(
                "SELECT claim FROM mail WHERE box_id=?1 AND id=?2",
                params![box_id, id],
                |r| r.get(0),
            )
            .optional()?;
        if let Some(claim) = existing.filter(|c| !c.is_empty()) {
            tx.commit()?;
            return Ok(claim);
        }
        let claim: String = tx.query_row("SELECT lower(hex(randomblob(16)))", [], |r| r.get(0))?;
        let now = aigit_plugin_kit::now();
        tx.execute(
            "INSERT INTO mail(box_id, id, state, claim, result, updated)
             VALUES(?1, ?2, 'new', ?3, '', ?4)
             ON CONFLICT(box_id, id) DO UPDATE SET claim=excluded.claim, updated=excluded.updated",
            params![box_id, id, &claim, now],
        )?;
        tx.commit()?;
        Ok(claim)
    }

    /// 服务器 `mail_take` 确认成功后，在执行命令前把本机记录迁到 `taken`（`synchronous=FULL` 落盘）。
    pub fn mark_mail_taken(&self, box_id: &str, id: i64) -> Result<()> {
        self.db.execute(
            "INSERT INTO mail(box_id, id, state, claim, result, updated)
             VALUES(?1, ?2, 'taken', '', '', ?3)
             ON CONFLICT(box_id, id) DO UPDATE SET state='taken', updated=excluded.updated",
            params![box_id, id, aigit_plugin_kit::now()],
        )?;
        Ok(())
    }

    /// 记下跑完但尚未回报给服务器的结果（`done`/`failed`/`aborted`/`dir_gone`）。
    pub fn finish_mail(&self, box_id: &str, id: i64, state: &str, result: &str) -> Result<()> {
        self.db.execute(
            "INSERT INTO mail(box_id, id, state, claim, result, updated)
             VALUES(?1, ?2, ?3, '', ?4, ?5)
             ON CONFLICT(box_id, id) DO UPDATE SET state=excluded.state, result=excluded.result, updated=excluded.updated",
            params![box_id, id, state, result, aigit_plugin_kit::now()],
        )?;
        Ok(())
    }

    /// 服务器确认收到回报（或确认该信已结束）后，立即删除本机待报记录。
    pub fn delete_mail(&self, box_id: &str, id: i64) -> Result<bool> {
        Ok(self.db.execute(
            "DELETE FROM mail WHERE box_id=?1 AND id=?2",
            params![box_id, id],
        )? > 0)
    }

    /// 按统一规则清理超过 30 天保留期的已结束记录（与服务器 `MailBox::prune_ended` 同一规则）。
    pub fn prune_mail(&self, before: i64) -> Result<usize> {
        Ok(self.db.execute(
            "DELETE FROM mail WHERE state IN ('done', 'failed', 'aborted', 'dir_gone') AND updated > 0 AND updated < ?1",
            [before],
        )?)
    }

    /// 服务器重建信箱后清掉旧信箱的待报记录（返回清理条数）。
    pub fn clear_mail_for_box(&self, box_id: &str) -> Result<usize> {
        Ok(self
            .db
            .execute("DELETE FROM mail WHERE box_id = ?1", [box_id])?)
    }

    /// 切换信箱后清掉不属于 `box_id` 的旧待报记录。
    pub fn clear_mail_except(&self, box_id: &str) -> Result<usize> {
        Ok(self
            .db
            .execute("DELETE FROM mail WHERE box_id != ?1", [box_id])?)
    }

    /// 本机还没回报给服务器的 `taken`（正在跑/曾中断）/ `aborted` 信件（供本机 `status` 报警）。
    pub fn unreported_trouble_mail(&self) -> Result<Vec<LocalMail>> {
        let box_col = if self.has_mail_box { "box_id" } else { "''" };
        let upd_col = if self.has_mail_box { "updated" } else { "0" };
        let claim_col = if self.has_mail_claim { "claim" } else { "''" };
        let reported_filter = if self.has_mail_reported {
            "reported = 0 AND "
        } else {
            ""
        };
        let sql = format!(
            "SELECT {box_col}, id, state, {claim_col}, result, {upd_col} FROM mail
             WHERE {reported_filter}state IN ('taken', 'running', 'aborted') ORDER BY id"
        );
        let mut stmt = self.db.prepare(&sql)?;
        let rows = stmt.query_map([], read_local_mail)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// 给定信箱里本机所有尚未确认回报的记录（供 `down::mail` 补报服务器已经不在 pending 里的滞留行，S21）。
    pub fn unreported_mail(&self, box_id: &str) -> Result<Vec<LocalMail>> {
        let reported_filter = if self.has_mail_reported {
            " AND reported = 0"
        } else {
            ""
        };
        let sql = format!(
            "SELECT box_id, id, state, claim, result, updated FROM mail
             WHERE box_id = ?1{reported_filter} ORDER BY id"
        );
        let mut stmt = self.db.prepare(&sql)?;
        let rows = stmt.query_map([box_id], read_local_mail)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }
}

fn read_local_mail(r: &rusqlite::Row) -> rusqlite::Result<LocalMail> {
    Ok(LocalMail {
        box_id: r.get(0)?,
        id: r.get(1)?,
        state: normalize_legacy_state(r.get(2)?),
        claim: r.get(3)?,
        result: r.get(4)?,
        updated: r.get(5)?,
    })
}
