//! Inspect the database directly so observing a crash step cannot drive recovery.
use crate::observe::DbRow;
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::Path;

pub struct Db(rusqlite::Connection);

impl Db {
    pub fn open(path: &Path) -> Self {
        Self(rusqlite::Connection::open(path).unwrap())
    }

    pub fn queue(&self) -> Vec<DbRow> {
        let sql = "SELECT id, kind, change_id, version, reverts, target, upto,
                          candidate, main_at, outcome, reason, detail, attempts
                   FROM queue ORDER BY id";
        let mut stmt = self.0.prepare(sql).unwrap();
        stmt.query_map([], |r| {
            let detail_raw: String = r.get(11)?;
            Ok(DbRow {
                id: r.get(0)?,
                kind: r.get(1)?,
                change: r.get(2)?,
                version: r.get(3)?,
                reverts: r.get(4)?,
                target: r.get(5)?,
                upto: r.get(6)?,
                candidate: r.get(7)?,
                main_at: r.get(8)?,
                outcome: r.get(9)?,
                reason: r.get(10)?,
                detail: serde_json::from_str(&detail_raw).unwrap_or(Value::Null),
                attempts: r.get(12)?,
            })
        })
        .unwrap()
        .map(Result::unwrap)
        .collect()
    }

    pub fn main(&self) -> String {
        self.0
            .query_row("SELECT value FROM meta WHERE key='last_main'", [], |r| {
                r.get(0)
            })
            .unwrap()
    }

    pub fn closed(&self) -> Vec<String> {
        self.0
            .prepare("SELECT id FROM changes WHERE state='closed'")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    }

    pub fn landings(&self) -> Vec<(String, String, String, bool)> {
        self.0
            .prepare(
                "SELECT tl.main_commit, tl.change_id, tl.version, tl.reverted_by IS NOT NULL
             FROM trunk_landings tl
             JOIN versions v ON v.commit_sha=tl.version AND v.change_id=tl.change_id
             ORDER BY tl.step_no, tl.batch_ord",
            )
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    }

    pub fn verdicts(&self, commit: &str) -> BTreeMap<String, String> {
        self.0
            .prepare("SELECT by, decision FROM verdicts WHERE commit_sha=?1")
            .unwrap()
            .query_map([commit], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    }
}
