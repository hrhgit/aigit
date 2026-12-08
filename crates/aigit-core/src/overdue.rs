//! Requests that stay too long: asked again when a program told them to wait
//! and nobody came back (`aigit.reaskAfter`), said when they have been in
//! line too long (`aigit.queueAlarm`).
//!
//! Nothing stays up to watch the clock. A command that ends looks once in
//! the database (`look`); only when something may be due does it read the
//! configuration, and only when something is due does it write.
use crate::error::Result;
use crate::queue;
use crate::store::{Store, event, now, parsed, rows};
use rusqlite::{Connection, OpenFlags, params};
use serde_json::{Value, json};
use std::path::Path;

/// Not asked again for so long after a program said to wait (seconds).
pub const REASK_KEY: &str = "aigit.reaskAfter";
pub const REASK_DEFAULT: u64 = 600;
/// Said when a request has been in line for so long (seconds).
pub const ALARM_KEY: &str = "aigit.queueAlarm";
pub const ALARM_DEFAULT: u64 = 1800;

/// How long, in seconds; 0: never.
#[derive(Clone, Copy, Debug)]
pub struct Limits {
    pub reask: i64,
    pub alarm: i64,
}

impl Limits {
    pub fn of(store: &Store) -> Limits {
        let secs = |key, default| store.config_secs(key, default).as_secs() as i64;
        Limits {
            reask: secs(REASK_KEY, REASK_DEFAULT),
            alarm: secs(ALARM_KEY, ALARM_DEFAULT),
        }
    }
}

/// What one look at the queue found, before any configuration is read.
#[derive(Clone, Copy, Debug, Default)]
pub struct Look {
    /// Something is queued, being asked about, or landing.
    pub work: bool,
    /// When the earliest request told to wait was told so.
    pub waiting_since: Option<i64>,
    /// When the earliest request in line that has not been alarmed about
    /// was put there.
    pub unsaid_since: Option<i64>,
}

impl Look {
    /// Whether a request told to wait is due to be asked again.
    pub fn reask_due(&self, limits: Limits, at: i64) -> bool {
        due(self.waiting_since, limits.reask, at)
    }

    /// Whether some request is due to be alarmed about.
    pub fn alarm_due(&self, limits: Limits, at: i64) -> bool {
        due(self.unsaid_since, limits.alarm, at)
    }

    /// Whether the configuration has to be read to know.
    pub fn maybe_due(&self) -> bool {
        self.waiting_since.is_some() || self.unsaid_since.is_some()
    }
}

fn due(since: Option<i64>, limit: i64, at: i64) -> bool {
    limit > 0 && since.is_some_and(|since| since <= at - limit)
}

/// One query: an empty queue costs what it cost before.
pub fn look(db: &Connection) -> Result<Look> {
    let (in_line, worked_on) = (
        queue::listed(queue::IN_LINE),
        queue::listed(queue::WORKED_ON),
    );
    let sql = format!(
        "SELECT COALESCE(MAX(state IN {worked_on}), 0),
                MIN(CASE WHEN state='waiting' THEN updated END),
                MIN(CASE WHEN alarmed IS NULL THEN enqueued END)
         FROM queue WHERE state IN {in_line}"
    );
    Ok(db.query_row(&sql, [], |r| {
        Ok(Look {
            work: r.get(0)?,
            waiting_since: r.get(1)?,
            unsaid_since: r.get(2)?,
        })
    })?)
}

/// The same from a command that has not opened the center: the database
/// only, read-only, no git.
pub fn look_at(data_dir: &Path) -> Result<Look> {
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY;
    let db = Connection::open_with_flags(data_dir.join("state.db"), flags)?;
    let _ = db.busy_timeout(std::time::Duration::from_secs(5));
    look(&db)
}

/// Put back in line, to be asked again from the first program, every
/// request told to wait longer ago than `aigit.reaskAfter`. Said as `queue
/// retry` says it, with `reask: true`: nobody asked, the kernel did.
/// Returns how many.
pub fn reask(store: &Store, limits: Limits) -> Result<usize> {
    if limits.reask <= 0 {
        return Ok(0);
    }
    let cutoff = now() - limits.reask;
    store.write(|db| {
        let sql = "SELECT id, change_id, version FROM queue WHERE state='waiting' AND updated <= ?1
                   ORDER BY id";
        let due: Vec<(i64, String, String)> = rows(db, sql, [cutoff])?;
        for (id, change, version) in &due {
            queue::shift(db, *id, &["waiting"], queue::To::Queued)?;
            let data = json!({"entry": id, "version": version, "retry": true, "reask": true});
            // A request that puts main back is about no one change.
            let change = Some(change.as_str()).filter(|c| !c.is_empty());
            event(db, "enqueued", change, data)?;
        }
        Ok(due.len())
    })
}

/// For the runner, before it takes up the next request: ask again what is
/// due to be asked again, say what is due to be said. One look when nothing
/// is due, no write.
pub fn tend(store: &Store, limits: Limits) -> Result<()> {
    let found = look(&store.db)?;
    let at = now();
    if found.reask_due(limits, at) {
        reask(store, limits)?;
    }
    if found.alarm_due(limits, at) {
        raise(store, limits)?;
    }
    Ok(())
}

/// Is there work for a runner: a request queued, asked about or landing,
/// or one told to wait that is due to be asked again.
pub fn has_work(store: &Store, limits: Limits) -> Result<bool> {
    let found = look(&store.db)?;
    Ok(found.work || found.reask_due(limits, now()))
}

/// Say once, as an event `queue_alarm`, of every request that has been in
/// line longer than `aigit.queueAlarm`, and note that it was said. Returns
/// how many.
pub fn raise(store: &Store, limits: Limits) -> Result<usize> {
    if limits.alarm <= 0 {
        return Ok(0);
    }
    let cutoff = now() - limits.alarm;
    let in_line = queue::listed(queue::IN_LINE);
    store.write(|db| {
        let sql = format!(
            "SELECT id FROM queue WHERE state IN {in_line} AND alarmed IS NULL AND enqueued <= ?1 ORDER BY id"
        );
        let due: Vec<(i64,)> = rows(db, &sql, [cutoff])?;
        let at = now();
        for (id,) in &due {
            let Some(alarm) = one_alarm(db, *id, at)? else {
                continue;
            };
            db.execute("UPDATE queue SET alarmed=?2 WHERE id=?1", params![id, at])?;
            let change = alarm["change"].as_str().map(str::to_string);
            event(db, "queue_alarm", change.as_deref(), alarm)?;
        }
        Ok(due.len())
    })
}

/// Every request in line longer than `aigit.queueAlarm`, oldest first,
/// whether or not it was said yet: for `aigit status`. Reads only.
pub fn alarms(store: &Store, limits: Limits) -> Result<Vec<Value>> {
    if limits.alarm <= 0 {
        return Ok(vec![]);
    }
    let at = now();
    let in_line = queue::listed(queue::IN_LINE);
    let sql =
        format!("SELECT id FROM queue WHERE state IN {in_line} AND enqueued <= ?1 ORDER BY id");
    let ids: Vec<(i64,)> = rows(&store.db, &sql, [at - limits.alarm])?;
    let mut found = vec![];
    for (id,) in ids {
        found.extend(one_alarm(&store.db, id, at)?);
    }
    Ok(found)
}

/// What is said of one request in line: its number, change, version, how
/// long it has been in line (`waited`, seconds), where it is held up
/// (`state`; for one that waits, `by` and `message`: which program said so
/// and why), and how many requests are ahead of it.
fn one_alarm(db: &Connection, id: i64, at: i64) -> Result<Option<Value>> {
    let in_line = queue::listed(queue::IN_LINE);
    let sql = format!(
        "SELECT change_id, version, state, detail, enqueued,
                (SELECT COUNT(*) FROM queue a WHERE a.state IN {in_line} AND a.id < q.id)
         FROM queue q WHERE id=?1 AND state IN {in_line}"
    );
    let found: Vec<(String, String, String, String, i64, i64)> = rows(db, &sql, [id])?;
    Ok(found
        .into_iter()
        .next()
        .map(|(change, version, state, detail, enqueued, ahead)| {
            let detail = parsed(detail);
            let waits = state == "waiting";
            json!({
                "entry": id,
                "change": (!change.is_empty()).then_some(change),
                "version": version,
                "state": state,
                "enqueued": enqueued,
                "waited": at - enqueued,
                "ahead": ahead,
                "by": if waits { detail["by"].clone() } else { Value::Null },
                "message": if waits { detail["message"].clone() } else { Value::Null },
            })
        }))
}
