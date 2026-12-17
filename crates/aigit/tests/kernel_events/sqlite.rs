use crate::common::Lab;
use rusqlite::{Connection, params};

pub struct VersionWatcher(Connection);

impl VersionWatcher {
    pub fn new(lab: &Lab) -> Self {
        Self(Connection::open(lab.data().join("state.db")).unwrap())
    }

    pub fn current(&self) -> i64 {
        self.0
            .query_row("PRAGMA data_version", [], |r| r.get(0))
            .unwrap()
    }
}

pub fn append_many(lab: &Lab, events: &[(String, Option<String>, String)], sync: bool) -> Vec<i64> {
    let mut db = Connection::open(lab.data().join("state.db")).unwrap();
    let tx = db.transaction().unwrap();
    let mut sequences = Vec::with_capacity(events.len());
    for (kind, change, data) in events {
        tx.execute(
            "INSERT INTO events(time, kind, change_id, data) VALUES(?1, ?2, ?3, ?4)",
            params![super::unix_now(), kind, change, data],
        )
        .unwrap();
        sequences.push(tx.last_insert_rowid());
    }
    if sync && let Some(last) = sequences.last() {
        tx.execute(
            "INSERT INTO meta(key, value) VALUES('events_durable', ?1)
             ON CONFLICT(key) DO UPDATE SET value=excluded.value",
            [last.to_string()],
        )
        .unwrap();
    }
    tx.commit().unwrap();
    sequences
}

pub fn seed_events(lab: &Lab, n: usize) -> (i64, i64) {
    let db = Connection::open(lab.data().join("state.db")).unwrap();
    let low = db
        .query_row(
            "SELECT COALESCE((SELECT CAST(value AS INTEGER) FROM meta WHERE key='events_durable'), 0)",
            [],
            |r| r.get(0),
        )
        .unwrap();
    drop(db);
    let notes = vec![("note".to_string(), None, "{}".to_string()); n];
    let sequences = append_many(lab, &notes, false);
    (low, sequences.last().copied().unwrap_or(low))
}

pub fn durable(lab: &Lab) -> i64 {
    Connection::open(lab.data().join("state.db"))
        .unwrap()
        .query_row(
            "SELECT CAST(value AS INTEGER) FROM meta WHERE key='events_durable'",
            [],
            |r| r.get(0),
        )
        .unwrap()
}
