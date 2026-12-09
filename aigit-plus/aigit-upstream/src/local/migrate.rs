//! 过渡兼容：旧版 `state.db` 在线升级（集中在一处）。
//!
//! 删除条件：确认不再需要兼容 2026-12-09 之前创建的旧版 `upstream/state.db`
//! （缺少 `reverts`/`rollback_to`/`who`/`reopen_seq`/`updated`/`claim` 列、
//! `mail` 表仍以单列 `id` 为主键或仍带 `reported`/`claiming`/`running` 旧格式）后，
//! 可整体删除本文件及 `State::open` 中的调用。

use crate::Result;
use crate::db::has_column;
use rusqlite::{Connection, Transaction, TransactionBehavior};

/// 先只读检查，缺列或 `mail` 表仍是旧格式时在 `BEGIN IMMEDIATE` 事务内幂等补齐；
/// 依赖新增列的索引放在同一事务内建，避免旧库打开时先报 `no such column`。
pub(super) fn migrate(db: &Connection) -> Result<()> {
    const ADDED: [(&str, &str, &str); 9] = [
        ("requests", "reverts", "TEXT NOT NULL DEFAULT ''"),
        ("requests", "rollback_to", "TEXT NOT NULL DEFAULT ''"),
        ("requests", "who", "TEXT NOT NULL DEFAULT ''"),
        ("superseded", "reverts", "TEXT NOT NULL DEFAULT ''"),
        ("superseded", "rollback_to", "TEXT NOT NULL DEFAULT ''"),
        ("superseded", "local_entry", "INTEGER NOT NULL DEFAULT 0"),
        ("superseded", "created", "INTEGER NOT NULL DEFAULT 0"),
        ("sent", "reopen_seq", "INTEGER NOT NULL DEFAULT 0"),
        ("mail", "updated", "INTEGER NOT NULL DEFAULT 0"),
    ];
    let mut missing = false;
    for (table, col, _) in ADDED {
        if !has_column(db, table, col)? {
            missing = true;
            break;
        }
    }
    let has_box = has_column(db, "mail", "box_id")?;
    let has_claim = has_column(db, "mail", "claim")?;
    let has_reported = has_column(db, "mail", "reported")?;
    let need_mail_rebuild = !has_box || !has_claim || has_reported;

    if missing || need_mail_rebuild {
        let tx = Transaction::new_unchecked(db, TransactionBehavior::Immediate)?;
        let mut added_mail_updated = false;
        for (table, col, ty) in ADDED {
            if !has_column(&tx, table, col)? {
                tx.execute(&format!("ALTER TABLE {table} ADD COLUMN {col} {ty}"), [])?;
                if table == "mail" && col == "updated" {
                    added_mail_updated = true;
                }
            }
        }
        if added_mail_updated {
            tx.execute(
                "UPDATE mail SET updated=?1 WHERE updated=0",
                [aigit_plugin_kit::now()],
            )?;
        }
        if need_mail_rebuild {
            let box_expr = if has_box { "box_id" } else { "''" };
            let claim_expr = if has_claim { "claim" } else { "''" };
            let where_sql = if has_reported {
                " WHERE reported = 0"
            } else {
                ""
            };
            let sql = format!(
                "DROP INDEX IF EXISTS mail_reported_old;
                 CREATE TABLE mail_new(
                     box_id TEXT NOT NULL DEFAULT '',
                     id INTEGER NOT NULL,
                     state TEXT NOT NULL,
                     claim TEXT NOT NULL DEFAULT '',
                     result TEXT NOT NULL DEFAULT '',
                     updated INTEGER NOT NULL DEFAULT 0,
                     PRIMARY KEY(box_id, id)
                 );
                 INSERT INTO mail_new(box_id, id, state, claim, result, updated)
                     SELECT {box_expr}, id,
                         CASE state WHEN 'claiming' THEN 'new' WHEN 'running' THEN 'taken' ELSE state END,
                         {claim_expr}, result, updated
                     FROM mail{where_sql};
                 DROP TABLE mail;
                 ALTER TABLE mail_new RENAME TO mail;"
            );
            tx.execute_batch(&sql)?;
        }
        tx.commit()?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use crate::local::{Ask, State};
    use rusqlite::Connection;

    /// 回归 #38 / S8 / F-03：旧版 `state.db` 缺列且 `mail` 为单列主键并含旧状态时，
    /// `State::open` 在线迁移：已回报行删除、未回报 `running`/`claiming` 迁成 `taken`/`new`。
    #[test]
    fn old_state_db_migrates_columns_and_composite_mail_pk() {
        let root = std::env::temp_dir().join(format!(
            "aigit-up-mig-{}-{}",
            std::process::id(),
            aigit_plugin_kit::now()
        ));
        let _ = std::fs::remove_dir_all(&root);
        let up = root.join("upstream");
        std::fs::create_dir_all(&up).unwrap();
        let db = Connection::open(up.join("state.db")).unwrap();
        db.execute_batch(
            "CREATE TABLE meta(key TEXT PRIMARY KEY, value TEXT NOT NULL);
             CREATE TABLE up_dirty(change TEXT PRIMARY KEY);
             CREATE TABLE sent(change TEXT PRIMARY KEY, version TEXT NOT NULL, closed INTEGER NOT NULL DEFAULT 0);
             CREATE TABLE requests(entry INTEGER PRIMARY KEY, change TEXT NOT NULL, version TEXT NOT NULL,
                 state TEXT NOT NULL, server_entry INTEGER, reason TEXT NOT NULL DEFAULT '', updated INTEGER NOT NULL);
             CREATE TABLE superseded(id INTEGER PRIMARY KEY AUTOINCREMENT, change TEXT NOT NULL,
                 version TEXT NOT NULL, server_entry INTEGER);
             CREATE TABLE down_dirty(change TEXT PRIMARY KEY);
             CREATE TABLE imported(change TEXT PRIMARY KEY, version TEXT NOT NULL, seq INTEGER NOT NULL, closed INTEGER NOT NULL DEFAULT 0);
             CREATE TABLE mail(id INTEGER PRIMARY KEY, state TEXT NOT NULL, result TEXT NOT NULL DEFAULT '', reported INTEGER NOT NULL DEFAULT 0);
             CREATE TABLE alarms(kind TEXT PRIMARY KEY, text TEXT NOT NULL, since INTEGER NOT NULL);
             INSERT INTO requests(entry, change, version, state, server_entry, reason, updated)
                 VALUES(1, 'cccccccc', 'vvvvvvvv', 'sent', 9, '', 100);
             INSERT INTO superseded(change, version, server_entry) VALUES('cccccccc', 'oldver', 8);
             INSERT INTO mail(id, state, result, reported) VALUES(1, 'done', 'old-ok', 1);
             INSERT INTO mail(id, state, result, reported) VALUES(2, 'running', '', 0);
             INSERT INTO mail(id, state, result, reported) VALUES(3, 'claiming', '', 0);",
        )
        .unwrap();
        drop(db);

        let st = State::open(&root).unwrap();
        let old = st.request(1).unwrap().expect("旧请求行保留");
        assert_eq!(old.state, "sent");
        assert_eq!(old.reverts, "");
        assert_eq!(old.rollback_to, "");
        assert_eq!(old.who, "");
        let sup = st.superseded().unwrap();
        assert_eq!(sup.len(), 1);
        assert_eq!(sup[0].reverts, "");
        assert_eq!(sup[0].rollback_to, "");
        assert_eq!(sup[0].local_entry, 0);
        assert_eq!(sup[0].created, 0);

        // 旧的 reported=1 行应已清理；未回报的 running/claiming 分别迁成 taken/new。
        assert!(st.mail_entry("", 1).unwrap().is_none());
        assert_eq!(st.mail_entry("", 2).unwrap().unwrap().state, "taken");
        assert_eq!(st.mail_entry("", 3).unwrap().unwrap().state, "new");
        st.mark_mail_taken("box2", 1).unwrap();
        assert_eq!(st.mail_entry("box2", 1).unwrap().unwrap().state, "taken");

        let added = st
            .ask(Ask {
                entry: 2,
                change: "cccccccc",
                version: "vvvvvvvv",
                reverts: "landing123",
                rollback_to: "",
                who: r#"{"name":"beta"}"#,
            })
            .unwrap();
        assert_eq!(added.reverts, "landing123");
        assert_eq!(added.who, r#"{"name":"beta"}"#);
        let _ = std::fs::remove_dir_all(&root);
    }
}
