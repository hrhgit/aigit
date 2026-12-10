//! Read queries over changes, versions, landings, and batches.
use crate::conflict;
use crate::error::{Error, Result, err};
use crate::names::{Who, opt_who, who_or_name};
use crate::queue;
use crate::store::{Store, column, meta_get, one, origin_json, parsed, row, rows};
use rusqlite::{Connection, OptionalExtension, Row};
use serde_json::{Value, json};

const VERSION_COLS: &str = "commit_sha, change_id, seq, tree, base, name, email, title, labels, created, machine, machine_id, agent, head";

pub(super) struct VersionRow {
    pub(super) json: Value,
    base: String,
    pub(super) who: Value,
}

pub(super) fn version_from_row(r: &Row<'_>, off: usize) -> rusqlite::Result<VersionRow> {
    let base: String = r.get(off + 4)?;
    let name: String = r.get(off + 5)?;
    let who = Who {
        name: name.clone(),
        email: r.get(off + 6)?,
        machine: r.get(off + 10)?,
        machine_id: r.get(off + 11)?,
        agent: r.get(off + 12)?,
    }
    .to_json();
    let json = json!({
        "commit": r.get::<_, String>(off)?,
        "change": r.get::<_, String>(off + 1)?,
        "seq": r.get::<_, i64>(off + 2)?,
        "tree": r.get::<_, String>(off + 3)?,
        "base": base,
        "name": name,
        "who": who,
        "title": r.get::<_, String>(off + 7)?,
        "labels": parsed(r.get(off + 8)?),
        "created": r.get::<_, i64>(off + 9)?,
        "head": r.get::<_, Option<String>>(off + 13)?,
    });
    Ok(VersionRow { json, base, who })
}

pub(super) fn change_from_row(r: &Row<'_>, who: Value) -> rusqlite::Result<Value> {
    // `opened_seq` is filled in by `with_opened`.
    let stored_name: String = r.get(2)?;
    let name = who["name"].as_str().unwrap_or(&stored_name);
    Ok(json!({
        "id": r.get::<_, String>(0)?, "title": r.get::<_, String>(1)?, "name": name,
        "state": r.get::<_, String>(3)?, "created": r.get::<_, i64>(4)?,
        "closed": r.get::<_, Option<i64>>(5)?, "close_reason": r.get::<_, Option<String>>(6)?,
        "who": who,
    }))
}

/// The sequence number of the event that opened `change` (`opened`), if it
/// is still kept. A reader that remembers one change's place in the events
/// learns from it which of two changes began first, with no events read.
pub(super) fn opened_seq(db: &Connection, change: &str) -> Result<Option<i64>> {
    // Walks the change's events in order and stops at the first `opened`,
    // which comes first: one index step, however long its history.
    one(
        db,
        "SELECT seq FROM events WHERE change_id=?1 AND kind='opened' ORDER BY seq LIMIT 1",
        [change],
    )
}

/// `change` (a change's JSON) with its `opened_seq`.
pub(super) fn with_opened(db: &Connection, mut change: Value) -> Result<Value> {
    if let Some(id) = change["id"].as_str().map(str::to_string) {
        change["opened_seq"] = json!(opened_seq(db, &id)?);
    }
    Ok(change)
}

/// What `change` is in conflict with (`conflict::of_change`), each other
/// change with its `opened_seq` (`null` for main).
pub fn conflicts_of(db: &Connection, change: &str) -> Result<Vec<Value>> {
    let mut found = conflict::of_change(db, change)?;
    for item in &mut found {
        let other = item["with"].as_str().map(str::to_string);
        item["opened_seq"] = match other {
            Some(other) => json!(opened_seq(db, &other)?),
            None => Value::Null,
        };
    }
    Ok(found)
}

pub(super) fn fallback_who(latest_who: Option<&Value>, name: String) -> Value {
    match latest_who {
        Some(w) => w.clone(),
        None => Who {
            name,
            ..Who::default()
        }
        .to_json(),
    }
}

pub(super) fn last_entry_with_state(
    db: &Connection,
    change: &str,
) -> Result<(Option<Value>, Option<String>)> {
    let entry = queue::last_entry(db, change)?;
    let state = entry
        .as_ref()
        .and_then(|e| e["state"].as_str())
        .map(str::to_string);
    Ok((entry, state))
}

fn change_json_with_who(
    db: &Connection,
    id: &str,
    latest_who: Option<&Value>,
) -> Result<Option<Value>> {
    let sql =
        "SELECT id, title, name, state, created, closed, close_reason FROM changes WHERE id=?1";
    Ok(db
        .prepare_cached(sql)?
        .query_row([id], |r| {
            let who = fallback_who(latest_who, r.get(2)?);
            change_from_row(r, who)
        })
        .optional()?)
}

/// Minimal version metadata for work-directory recovery and adoption.
#[derive(Clone, Debug)]
pub struct VersionMeta {
    pub commit: String,
    pub tree: String,
    pub base: String,
    pub head: Option<String>,
    pub agent: Option<String>,
}

/// One change's state (`"open"` / `"closed"`) and recorded versions in sequence
/// order.
#[derive(Clone, Debug)]
pub struct ChangeVersions {
    pub state: String,
    pub versions: Vec<VersionMeta>,
}

/// Read one change's state and all versions in a single WAL snapshot, or `None`
/// if the change row is absent.
pub(crate) fn change_versions(store: &Store, change: &str) -> Result<Option<ChangeVersions>> {
    store.read_snapshot(|db| {
        let Some(state) = one::<String>(db, "SELECT state FROM changes WHERE id=?1", [change])?
        else {
            return Ok(None);
        };
        type Row = (String, String, String, Option<String>, Option<String>);
        let list = rows::<Row>(
            db,
            "SELECT commit_sha, tree, base, head, agent FROM versions WHERE change_id=?1 ORDER BY seq",
            [change],
        )?
        .into_iter()
        .map(|(commit, tree, base, head, agent)| VersionMeta {
            commit,
            tree,
            base,
            head,
            agent,
        })
        .collect();
        Ok(Some(ChangeVersions {
            state,
            versions: list,
        }))
    })
}

/// Read one change's title and latest version's `labels` JSON, or `None` if
/// the change row is absent.
pub(crate) fn change_meta(store: &Store, change: &str) -> Result<Option<(String, Value)>> {
    let sql = "SELECT c.title, lv.labels
               FROM changes c
               LEFT JOIN versions lv ON lv.change_id=c.id
                 AND lv.seq=(SELECT MAX(seq) FROM versions WHERE change_id=c.id)
               WHERE c.id=?1";
    Ok(row::<(String, Option<String>)>(&store.db, sql, [change])?
        .map(|(title, labels)| (title, labels.map(parsed).unwrap_or(Value::Null))))
}

/// Find a change by its id or a unique prefix of it.
/// Unique match returns the full id; 0 matches returns `not_found`; >1 matches
/// returns `usage` listing the candidate ids in `message` and `data.candidates`.
pub fn resolve(db: &Connection, prefix: &str) -> Result<String> {
    if prefix.is_empty() || !prefix.bytes().all(|b| b.is_ascii_hexdigit()) {
        return err("invalid", format!("改动号不合法：{prefix}"));
    }
    let lower = prefix.to_ascii_lowercase();
    let mut upper = lower.clone().into_bytes();
    // Every byte is ASCII hex ('0'..'9', 'a'..'f'), so incrementing the last byte
    // gives the exact exclusive upper bound for a PK index range seek.
    *upper.last_mut().unwrap() += 1;
    let upper = String::from_utf8(upper).unwrap();
    let sql = "SELECT id FROM changes WHERE id>=?1 AND id<?2 ORDER BY id LIMIT 11";
    let mut ids = column::<String>(db, sql, [lower, upper])?;
    match ids.len() {
        1 => Ok(ids.remove(0)),
        0 => err("not_found", format!("没有改动 {prefix}")),
        _ => {
            let more = ids.len() > 10;
            ids.truncate(10);
            let shown = ids.join("、");
            let suffix = if more { " 等" } else { "" };
            let msg = format!("{prefix} 对应不止一个改动（{shown}{suffix}），请多写几位");
            Err(Error::new("usage", msg).with(json!({"candidates": ids})))
        }
    }
}

/// Everything a work directory wants to know about its change.
pub fn status(store: &Store, change: &str) -> Result<Value> {
    let machine = store.machine_id()?;
    let merge_rules = store.policy()?.fingerprint.clone();
    status_in(&store.db, change, &machine, &merge_rules)
}

/// Pure-SQLite view of `status` for use inside write transactions (no git or
/// nested `machine_id` writes).
pub(crate) fn status_in(
    db: &Connection,
    change: &str,
    machine: &str,
    merge_rules: &str,
) -> Result<Value> {
    let main = meta_get(db, "last_main")?;
    let latest_sql =
        format!("SELECT {VERSION_COLS} FROM versions WHERE change_id=?1 ORDER BY seq DESC LIMIT 1");
    let latest = db
        .prepare_cached(&latest_sql)?
        .query_row([change], |r| version_from_row(r, 0))
        .optional()?;
    let sql = "SELECT COUNT(*) FROM versions WHERE change_id=?1";
    let count: Option<i64> = one(db, sql, [change])?;
    let sql = "SELECT l.version, l.main_commit, r.main_commit,
                      l.name, l.email, l.machine, l.machine_id, l.agent, v.head
               FROM landings l
               LEFT JOIN reverted r ON r.landing=l.main_commit
               LEFT JOIN versions v ON v.commit_sha=l.version
               WHERE l.change_id=?1 ORDER BY l.rowid";
    type LandedRow = (
        String,
        String,
        Option<String>,
        Option<String>,
        Option<String>,
        Option<String>,
        Option<String>,
        Option<String>,
        Option<String>,
    );
    let mut landed = vec![];
    let mut last_landed = Value::Null;
    for (version, at, reverted, name, email, mach, mid, agent, head) in
        rows::<LandedRow>(db, sql, [change])?
    {
        if reverted.is_none() {
            last_landed = json!({"version": &version, "head": &head, "main": &at});
        }
        let who = opt_who((name, email, mach, mid, agent)).map(|w| w.to_json());
        landed.push(
            json!({"version": version, "main": at, "reverted": reverted, "who": who, "head": head}),
        );
    }
    let change_val = change_json_with_who(db, change, latest.as_ref().map(|v| &v.who))?
        .map(|c| with_opened(db, c))
        .transpose()?;
    let behind = latest
        .as_ref()
        .is_some_and(|l| Some(&l.base) != main.as_ref());
    let (last_entry, last_entry_state) = last_entry_with_state(db, change)?;
    Ok(json!({
        "change": change_val,
        "version": latest.map(|v| v.json),
        "versions": count,
        "main": main,
        "machine": machine,
        "merge_rules": merge_rules,
        "behind": behind,
        "conflicts": conflicts_of(db, change)?,
        "queue": last_entry,
        "last_entry_state": last_entry_state,
        "landed": landed,
        "last_landed": last_landed,
    }))
}

/// The most recent unreverted landing of `change`: `{version, head, main}`, or `null`.
pub(super) fn last_landed_of(db: &Connection, change: &str) -> Result<Value> {
    let sql = concat!(
        "SELECT l.version, v.head, l.main_commit
         FROM landings l
         LEFT JOIN versions v ON v.commit_sha=l.version
         WHERE l.change_id=?1 AND ",
        crate::store::live_landing!(),
        " ORDER BY l.rowid DESC LIMIT 1"
    );
    let found = row::<(String, Option<String>, String)>(db, sql, [change])?;
    Ok(match found {
        Some((version, head, main)) => json!({"version": version, "head": head, "main": main}),
        None => Value::Null,
    })
}

pub fn changes(store: &Store, all: bool) -> Result<Value> {
    let filter = if all { "" } else { "WHERE c.state='open'" };
    let sql = format!(
        concat!(
            "SELECT c.id, c.title, c.name, c.state, c.created,
                    (SELECT COUNT(*) FROM versions v WHERE v.change_id=c.id),
                    (SELECT COUNT(*) FROM landings l WHERE l.change_id=c.id AND ",
            crate::store::live_landing!(),
            "),
                    (SELECT COUNT(*) FROM conflicts x WHERE x.a=c.id)
                      + (SELECT COUNT(*) FROM conflicts x WHERE x.b=c.id),
                    (SELECT q.state FROM queue q WHERE q.change_id=c.id AND q.kind='land'
                       ORDER BY q.id DESC LIMIT 1),
                    lv.name, lv.email, lv.machine, lv.machine_id, lv.agent
             FROM changes c
             LEFT JOIN versions lv ON lv.change_id=c.id
               AND lv.seq=(SELECT MAX(seq) FROM versions WHERE change_id=c.id)
             {filter} ORDER BY c.created, c.id"
        ),
        filter = filter
    );
    type Change = (
        String,
        String,
        String,
        String,
        i64,
        i64,
        i64,
        i64,
        Option<String>,
        Option<String>,
        Option<String>,
        Option<String>,
        Option<String>,
        Option<String>,
    );
    let mut found = vec![];
    for (
        id,
        title,
        name,
        state,
        created,
        versions,
        landed,
        conflicts,
        last_entry_state,
        vn,
        ve,
        vm,
        vmid,
        va,
    ) in rows::<Change>(&store.db, &sql, [])?
    {
        let who = who_or_name((vn, ve, vm, vmid, va), &name);
        found.push(json!({
            "id": id, "title": title, "name": who.name, "who": who.to_json(),
            "state": state, "created": created,
            "versions": versions, "landed": landed, "conflicts": conflicts,
            "last_entry_state": last_entry_state,
        }));
    }
    Ok(json!({"changes": found}))
}

/// One change with all its versions.
pub fn show(store: &Store, id: &str) -> Result<Value> {
    let change = resolve(&store.db, id)?;
    let sql = format!("SELECT {VERSION_COLS} FROM versions WHERE change_id=?1 ORDER BY seq");
    let mut stmt = store.db.prepare_cached(&sql)?;
    let versions: Vec<Value> = stmt
        .query_map([&change], |r| Ok(version_from_row(r, 0)?.json))?
        .collect::<rusqlite::Result<_>>()?;
    drop(stmt);
    type OriginCols = (
        Option<String>,
        Option<String>,
        Option<String>,
        Option<String>,
    );
    let dir = row::<OriginCols>(
        &store.db,
        "SELECT machine, path, git_dir, dir_id FROM origins WHERE change_id=?1",
        [&change],
    )?
    .map(|(m, p, g, id)| origin_json(m, p, g, id))
    .unwrap_or(Value::Null);
    let mut out = status(store, &change)?;
    out["all_versions"] = json!(versions);
    out["dir"] = dir;
    Ok(out)
}
