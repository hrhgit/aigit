use crate::common::Lab;
use rusqlite::Connection;

pub fn verdict_count(lab: &Lab, commit: &str) -> i64 {
    Connection::open(lab.data().join("state.db"))
        .unwrap()
        .query_row(
            "SELECT COUNT(*) FROM verdicts WHERE commit_sha=?1",
            [commit],
            |r| r.get(0),
        )
        .unwrap()
}
