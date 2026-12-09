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
use rusqlite::{Connection, params};
use serde_json::{Value, json};

/// Not asked again for so long after a program said to wait (seconds).
pub(crate) const REASK_KEY: &str = "aigit.reaskAfter";
pub(crate) const REASK_DEFAULT: u64 = 600;
/// Said when a request has been in line for so long (seconds).
pub(crate) const ALARM_KEY: &str = "aigit.queueAlarm";
pub(crate) const ALARM_DEFAULT: u64 = 1800;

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
pub fn look(store: &Store) -> Result<Look> {
    look_db(&store.db)
}

fn look_db(db: &Connection) -> Result<Look> {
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

/// Put back in line, to be asked again from the first program, every
/// request told to wait longer ago than `aigit.reaskAfter`. Said as `queue
/// retry` says it, with `reask: true`: nobody asked, the kernel did.
/// Returns how many.
pub fn reask(store: &Store, limits: Limits) -> Result<usize> {
    if limits.reask <= 0 {
        return Ok(0);
    }
    let at = now();
    if !look_db(&store.db)?.reask_due(limits, at) {
        return Ok(0);
    }
    let cutoff = at - limits.reask;
    store.write(|db| {
        let sql = "SELECT id, kind, change_id, version FROM queue WHERE state='waiting' AND updated <= ?1
                   ORDER BY id";
        let due: Vec<(i64, String, String, String)> = rows(db, sql, [cutoff])?;
        for (id, kind, change, version) in &due {
            queue::shift(db, *id, &["waiting"], queue::To::Queued)?;
            let data = json!({"entry": id, "kind": kind, "version": version, "retry": true, "reask": true});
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
pub(crate) fn tend(store: &Store, limits: Limits) -> Result<()> {
    let found = look_db(&store.db)?;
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
    has_work_in(&store.db, Some(limits))
}

/// Same as `has_work`, reading git configuration only when a `waiting` entry
/// exists.
pub fn has_work_now(store: &Store) -> Result<bool> {
    let found = look_db(&store.db)?;
    if found.work {
        return Ok(true);
    }
    if found.waiting_since.is_none() {
        return Ok(false);
    }
    Ok(found.reask_due(Limits::of(store), now()))
}

/// Inside a read or write transaction: check whether the queue has work,
/// using `limits` (pre-read outside any write lock) to evaluate due `waiting`
/// entries.
pub(crate) fn has_work_in(db: &Connection, limits: Option<Limits>) -> Result<bool> {
    let found = look_db(db)?;
    if found.work {
        return Ok(true);
    }
    Ok(limits.is_some_and(|l| found.reask_due(l, now())))
}

/// Say once, as an event `queue_alarm`, of every request that has been in
/// line longer than `aigit.queueAlarm`, and note that it was said. Returns
/// how many.
pub fn raise(store: &Store, limits: Limits) -> Result<usize> {
    if limits.alarm <= 0 {
        return Ok(0);
    }
    let at = now();
    if !look_db(&store.db)?.alarm_due(limits, at) {
        return Ok(0);
    }
    let cutoff = at - limits.alarm;
    store.write(|db| {
        let now_at = now();
        let due = in_line_alarms(db, cutoff, now_at, true)?;
        let mut mark = db.prepare_cached("UPDATE queue SET alarmed=?2 WHERE id=?1")?;
        for alarm in &due {
            let id = alarm["entry"].as_i64().unwrap_or(0);
            mark.execute(params![id, now_at])?;
            let change = alarm["change"].as_str().map(str::to_string);
            event(db, "queue_alarm", change.as_deref(), alarm.clone())?;
        }
        Ok(due.len())
    })
}

/// Every request in line longer than `aigit.queueAlarm`, oldest first,
/// whether or not it was said yet, followed by any `pre-land` program whose
/// latest answer was an infrastructure failure: for `aigit status`. Reads only.
pub fn alarms(store: &Store, limits: Limits) -> Result<Vec<Value>> {
    let mut out = if limits.alarm > 0 {
        let at = now();
        in_line_alarms(&store.db, at - limits.alarm, at, false)?
    } else {
        vec![]
    };
    out.extend(queue::infra_alarms(store)?);
    Ok(out)
}

type QueueAlarmRow = (
    i64,
    String,
    String,
    String,
    String,
    String,
    i64,
    Option<i64>,
);

/// Single O(Q) query over all in-line queue entries (`ORDER BY id`) computing
/// each entry's `ahead` count by position instead of N+1 correlated `COUNT(*)`
/// subqueries (#25).
fn in_line_alarms(db: &Connection, cutoff: i64, at: i64, unsaid_only: bool) -> Result<Vec<Value>> {
    let in_line = queue::listed(queue::IN_LINE);
    let sql = format!(
        "SELECT id, kind, change_id, version, state, detail, enqueued, alarmed
         FROM queue WHERE state IN {in_line} ORDER BY id"
    );
    let items: Vec<QueueAlarmRow> = rows(db, &sql, [])?;
    let mut out = vec![];
    for (ahead, (id, kind, change, version, state, detail, enqueued, alarmed)) in
        items.into_iter().enumerate()
    {
        if enqueued > cutoff || (unsaid_only && alarmed.is_some()) {
            continue;
        }
        let detail = parsed(detail);
        let waits = state == "waiting";
        out.push(json!({
            "entry": id,
            "kind": kind,
            "change": (!change.is_empty()).then_some(change),
            "version": version,
            "state": state,
            "enqueued": enqueued,
            "waited": at - enqueued,
            "ahead": ahead as i64,
            "by": if waits { detail["by"].clone() } else { Value::Null },
            "message": if waits { detail["message"].clone() } else { Value::Null },
        }));
    }
    Ok(out)
}
