//! Shared helpers for reading change metadata, versions, conflicts, and prefix resolution.
use crate::conflict;
use crate::error::{Error, Result, err};
use crate::names::Who;
use crate::store::{Store, column, one, parsed, row, rows};
use rusqlite::{Connection, Row};
use serde_json::{Value, json};

pub(super) const VERSION_COLS: &str = "commit_sha, change_id, seq, tree, base, name, email, title, labels, created, machine, machine_id, agent, head";

pub(super) struct VersionRow {
    pub(super) json: Value,
    pub(super) base: String,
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

/// What `change` is in conflict with (`conflict::of_change`), each other
/// change with its `opened_seq` (`null` for main).
pub(super) fn conflicts_of(db: &Connection, change: &str) -> Result<Vec<Value>> {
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
