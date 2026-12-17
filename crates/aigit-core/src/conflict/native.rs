//! Refresh debt is one generation per scope. Completing an old computation
//! cannot acknowledge a newer invalidation for the same change.
use super::announce;
pub(super) struct Found {
    pub a: String,
    pub b: String,
    pub a_version: String,
    pub b_version: String,
    pub paths: Vec<String>,
}
type ExistingRow = (String, String, String, String, String);
use crate::error::Result;
use crate::store::native::{Change, Index, Version};
use crate::store::{Connection, now, parsed};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

type Debt = (String, i64);

pub(super) fn generation(db: &Connection) -> Result<i64> {
    Ok(Index::Meta.text("refresh").get(db)?.unwrap_or(0))
}

pub(super) fn pending(db: &Connection) -> Result<Vec<String>> {
    Ok(Index::Stale
        .key()
        .all::<Debt>(db)?
        .into_iter()
        .map(|(id, _)| id)
        .collect())
}

pub(super) fn consume(db: &Connection, owed: i64, scopes: &[String]) -> Result<usize> {
    let mut removed = 0;
    if scopes.is_empty() {
        for (change, seq) in Index::Stale.key().all::<Debt>(db)? {
            if seq <= owed {
                Index::Stale.text(&change).delete(db);
                removed += 1;
            }
        }
    } else {
        for change in scopes {
            let key = Index::Stale.text(change);
            if key.get::<Debt>(db)?.is_some_and(|(_, seq)| seq <= owed) {
                key.delete(db);
                removed += 1;
            }
        }
    }
    Ok(removed)
}

#[derive(Serialize, Deserialize)]
struct Conflict {
    a: String,
    b: String,
    a_version: String,
    b_version: String,
    paths: String,
    since: i64,
}

fn touching(db: &Connection, change: &str) -> Result<Vec<Conflict>> {
    let mut found = Index::Conflict.text(change).all::<Conflict>(db)?;
    for a in Index::ConflictByOther.text(change).all::<String>(db)? {
        found.push(Index::Conflict.text(&a).text(change).required(db)?);
    }
    Ok(found)
}

pub(super) fn existing(db: &Connection, scopes: &[String]) -> Result<Vec<ExistingRow>> {
    let rows = if let [scope] = scopes {
        touching(db, scope)?
    } else {
        Index::Conflict.key().all(db)?
    };
    Ok(rows
        .into_iter()
        .map(|r| (r.a, r.b, r.a_version, r.b_version, r.paths))
        .collect())
}

pub(super) fn save(db: &Connection, f: &Found, paths: &str, insert: bool) -> Result<()> {
    let key = Index::Conflict.text(&f.a).text(&f.b);
    let since = if insert {
        if !f.b.is_empty() {
            Index::ConflictByOther.text(&f.b).text(&f.a).put(db, &f.a)?;
        }
        now()
    } else {
        key.required::<Conflict>(db)?.since
    };
    key.put(
        db,
        &Conflict {
            a: f.a.clone(),
            b: f.b.clone(),
            a_version: f.a_version.clone(),
            b_version: f.b_version.clone(),
            paths: paths.to_owned(),
            since,
        },
    )
}

pub(super) fn hide(db: &Connection, a: &str, b: &str) -> Result<()> {
    let key = Index::Conflict.text(a).text(b);
    let mut row: Conflict = key.required(db)?;
    row.a_version.clear();
    key.put(db, &row)
}

pub(super) fn remove(db: &Connection, a: &str, b: &str) -> Result<()> {
    Index::Conflict.text(a).text(b).delete(db);
    if !b.is_empty() {
        Index::ConflictByOther.text(b).text(a).delete(db);
    }
    Ok(())
}

pub(crate) fn purge(db: &Connection) -> Result<()> {
    let open = |id: &str| {
        Index::Open
            .key()
            .raw(id.as_bytes())
            .get::<crate::publish::VersionSnap>(db)
    };
    for row in Index::Conflict.key().all::<Conflict>(db)? {
        if open(&row.a)?.is_none() || (!row.b.is_empty() && open(&row.b)?.is_none()) {
            remove(db, &row.a, &row.b)?;
            announce(db, "conflict_cleared", &row.a, &row.b, &[])?;
        }
    }
    Ok(())
}

fn current(db: &Connection, change: &str) -> Result<Vec<Conflict>> {
    let found = touching(db, change)?;
    if found.is_empty() {
        return Ok(Vec::new());
    }
    let stale = Index::Stale.key().exists(db)?;
    let matches = |id: &str, version: &str| -> Result<bool> {
        Ok(Version::latest(db, id)?.is_some_and(|v| v.commit == version))
    };
    let mut out = Vec::new();
    for row in found {
        if row.a_version.is_empty() {
            continue;
        }
        if !stale
            || (matches(&row.a, &row.a_version)?
                && (row.b.is_empty() || matches(&row.b, &row.b_version)?))
        {
            out.push(row);
        }
    }
    Ok(out)
}

pub(crate) fn current_count(db: &Connection, change: &str) -> Result<i64> {
    Ok(current(db, change)?.len() as i64)
}

pub(crate) fn of_change(db: &Connection, change: &str) -> Result<Vec<Value>> {
    let mut rows = current(db, change)?;
    rows.sort_by_key(|r| r.since);
    let mut out = Vec::new();
    for row in rows {
        let other = if row.a == change { row.b } else { row.a };
        let paths = parsed(row.paths);
        let since = row.since;
        if other.is_empty() {
            out.push(json!({"with":null,"with_who":null,"paths":paths,"since":since}));
        } else {
            let who = crate::names::change_who(db, &other)?;
            let title = Change::get(db, &other)?
                .map(|c| c.title)
                .unwrap_or_default();
            let name = who.as_ref().map(|w| w.name.as_str()).unwrap_or_default();
            let who_json = who.as_ref().map(|w| w.to_json());
            out.push(
                json!({"with":other,"title":title,"name":name,"who":who_json,
                "with_who":who_json,"paths":paths,"since":since}),
            );
        }
    }
    Ok(out)
}
