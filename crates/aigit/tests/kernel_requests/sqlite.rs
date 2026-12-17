//! Inspect committed state without running another request.
use crate::common::Lab;

pub fn change_state(lab: &Lab, change: &str) -> String {
    let db = rusqlite::Connection::open(lab.data().join("state.db")).unwrap();
    db.query_row("SELECT state FROM changes WHERE id=?1", [change], |r| {
        r.get(0)
    })
    .unwrap()
}

pub fn stale_count(lab: &Lab) -> i64 {
    rusqlite::Connection::open(lab.data().join("state.db"))
        .unwrap()
        .query_row("SELECT COUNT(*) FROM stale", [], |r| r.get(0))
        .unwrap()
}

pub fn observe_publish<T>(lab: &Lab, send: impl FnOnce() -> T) -> T {
    let db = rusqlite::Connection::open(lab.data().join("state.db")).unwrap();
    db.execute_batch(
        "CREATE TABLE observed(mark INTEGER);
         CREATE TRIGGER record_mark AFTER INSERT ON versions BEGIN
           INSERT INTO observed SELECT COALESCE((SELECT value FROM meta WHERE key='events_durable'),0);
         END;",
    ).unwrap();
    let replies = send();
    let (count, marks): (i64, i64) = db
        .query_row(
            "SELECT COUNT(*),COUNT(DISTINCT mark) FROM observed",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!((count, marks), (2, 1));
    replies
}

pub fn queue_events(lab: &Lab) -> Vec<String> {
    let db = rusqlite::Connection::open(lab.data().join("state.db")).unwrap();
    let mut stmt = db
        .prepare(
            "SELECT kind FROM events WHERE kind IN ('enqueued','candidate','landed') ORDER BY seq",
        )
        .unwrap();
    stmt.query_map([], |row| row.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
}
