//! 本机 `state.db` 里的信箱防重与状态记录（按 `(box_id, id)` 隔离不同服务器或重建后的信箱）。

use super::State;
use crate::Result;
use rusqlite::{OptionalExtension, params};

/// 本机库里记着的一封信的状态。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalMail {
    pub box_id: String,
    pub id: i64,
    pub state: String,
    pub result: String,
    pub reported: bool,
    pub updated: i64,
    pub claim: String,
}

impl State {
    pub fn mail_entry(&self, box_id: &str, id: i64) -> Result<Option<LocalMail>> {
        let sql = "SELECT box_id, id, state, result, reported, updated, claim FROM mail WHERE box_id=?1 AND id=?2";
        Ok(self
            .db
            .query_row(sql, params![box_id, id], read_local_mail)
            .optional()?)
    }

    /// 在向服务器发 `mail_take` 前先持久化一个 `claiming` 记录与随机口令 `claim`：
    /// 若该信已在 `claiming`，复用原口令以便 `mail_take` 丢包/丢回答后幂等重试。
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
            "INSERT INTO mail(box_id, id, state, result, reported, updated, claim)
             VALUES(?1, ?2, 'claiming', '', 0, ?3, ?4)
             ON CONFLICT(box_id, id) DO UPDATE SET claim=excluded.claim, updated=excluded.updated",
            params![box_id, id, now, &claim],
        )?;
        tx.commit()?;
        Ok(claim)
    }

    /// 服务器 `mail_take` 确认成功后，在执行命令前把本机记录迁到 `running`（`synchronous=FULL` 落盘）。
    pub fn mark_mail_running(&self, box_id: &str, id: i64) -> Result<()> {
        self.db.execute(
            "INSERT INTO mail(box_id, id, state, updated) VALUES(?1, ?2, 'running', ?3)
             ON CONFLICT(box_id, id) DO UPDATE SET state='running', updated=excluded.updated",
            params![box_id, id, aigit_plugin_kit::now()],
        )?;
        Ok(())
    }

    /// 信 `(box_id, id)` 是第一次取到：直接记成 `running`，返回 `true`。取到过：`false`。
    pub fn take_mail(&self, box_id: &str, id: i64) -> Result<bool> {
        let n = self.db.execute(
            "INSERT OR IGNORE INTO mail(box_id, id, state, updated) VALUES(?1, ?2, 'running', ?3)",
            params![box_id, id, aigit_plugin_kit::now()],
        )?;
        Ok(n > 0)
    }

    pub fn mail_result(&self, box_id: &str, id: i64) -> Result<Option<(String, String, bool)>> {
        let sql = "SELECT state, result, reported FROM mail WHERE box_id=?1 AND id=?2";
        let row = |r: &rusqlite::Row| Ok((r.get(0)?, r.get(1)?, r.get(2)?));
        Ok(self
            .db
            .query_row(sql, params![box_id, id], row)
            .optional()?)
    }

    pub fn finish_mail(&self, box_id: &str, id: i64, state: &str, result: &str) -> Result<()> {
        self.db.execute(
            "INSERT INTO mail(box_id, id, state, result, reported, updated)
             VALUES(?1, ?2, ?3, ?4, 0, ?5)
             ON CONFLICT(box_id, id) DO UPDATE SET state=excluded.state, result=excluded.result, updated=excluded.updated",
            params![box_id, id, state, result, aigit_plugin_kit::now()],
        )?;
        Ok(())
    }

    pub fn mail_reported(&self, box_id: &str, id: i64) -> Result<()> {
        self.db.execute(
            "UPDATE mail SET reported=1, updated=?3 WHERE box_id=?1 AND id=?2",
            params![box_id, id, aigit_plugin_kit::now()],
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

    /// 服务器重建信箱后清掉旧信箱的本机缓存记录。
    pub fn clear_mail_except(&self, box_id: &str) -> Result<usize> {
        Ok(self
            .db
            .execute("DELETE FROM mail WHERE box_id != ?1", [box_id])?)
    }

    /// 本机还没回报给服务器的 `running` / `aborted` 信件（供本机 `aigit upstream status` 报警）。
    pub fn unreported_trouble_mail(&self) -> Result<Vec<LocalMail>> {
        let box_col = if self.has_mail_box { "box_id" } else { "''" };
        let upd_col = if self.has_mail_box { "updated" } else { "0" };
        let claim_col = if self.has_mail_claim { "claim" } else { "''" };
        let sql = format!(
            "SELECT {box_col}, id, state, result, reported, {upd_col}, {claim_col} FROM mail
             WHERE reported = 0 AND state IN ('running', 'aborted') ORDER BY id"
        );
        let mut stmt = self.db.prepare(&sql)?;
        let rows = stmt.query_map([], read_local_mail)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// 给定信箱里本机尚未回报的所有记录（供 `down::mail` 补报服务器已经不在 pending 里的滞留行，S21）。
    pub fn unreported_mail(&self, box_id: &str) -> Result<Vec<LocalMail>> {
        let mut stmt = self.db.prepare(
            "SELECT box_id, id, state, result, reported, updated, claim FROM mail
             WHERE box_id = ?1 AND reported = 0 ORDER BY id",
        )?;
        let rows = stmt.query_map([box_id], read_local_mail)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }
}

fn read_local_mail(r: &rusqlite::Row) -> rusqlite::Result<LocalMail> {
    Ok(LocalMail {
        box_id: r.get(0)?,
        id: r.get(1)?,
        state: r.get(2)?,
        result: r.get(3)?,
        reported: r.get(4)?,
        updated: r.get(5)?,
        claim: r.get(6)?,
    })
}
