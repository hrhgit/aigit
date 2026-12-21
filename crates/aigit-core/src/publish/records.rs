//! Publish and close using the native kernel indexes.
use super::{PreparedPublish, VersionSnap};
use crate::error::{Result, err};
use crate::store::native::{Change, Index, Version};
use crate::store::{Connection, event, now};
use serde_json::{Value, json};

pub(crate) fn reopen(db: &Connection, id: &str) -> Result<bool> {
    Change::reopen(db, id)
}

pub(crate) fn change_state(db: &Connection, id: &str) -> Result<Option<String>> {
    Ok(Change::get(db, id)?.map(|c| if c.closed.is_some() { "closed" } else { "open" }.to_owned()))
}

pub(crate) fn version_owner(db: &Connection, commit: &str) -> Result<Option<(String, i64)>> {
    Ok(Version::get(db, commit)?.map(|v| (v.change, v.seq)))
}

pub(crate) fn latest_version(db: &Connection, change: &str) -> Result<Option<VersionSnap>> {
    Ok(Version::latest(db, change)?.map(|v| v.snapshot()))
}

pub(crate) fn latest_open(db: &Connection) -> Result<Vec<VersionSnap>> {
    Index::Open.key().all(db)
}

pub(super) fn prefixes(db: &Connection, lower: &str) -> Result<Vec<String>> {
    Ok(Change::key(lower)
        .values::<Change>(db, false, 11)?
        .into_iter()
        .map(|c| c.id)
        .collect())
}

pub(super) fn update_head(db: &Connection, commit: &str, change: &str, head: &str) -> Result<()> {
    if let Some(mut latest) = Version::latest(db, change)?
        && latest.commit == commit
    {
        latest.set_head(db, head)?;
    }
    Ok(())
}

fn save_origin(db: &Connection, mut row: Change, dir: Option<&Value>, time: i64) -> Result<()> {
    let previous_dir = row.dir_id.clone();
    if let Some(dir) = dir {
        let field = |key: &str| dir.get(key).and_then(Value::as_str).map(str::to_owned);
        row.time = Some(time);
        row.machine = field("machine");
        row.path = field("path");
        row.dir_id = field("id");
        row.git_dir = field("git_dir");
        row.attached = true;
    }
    row.save(db, previous_dir.as_deref())
}

pub(super) fn note_origin(db: &Connection, change: &str, dir: Option<&Value>) -> Result<()> {
    if dir.is_some() {
        save_origin(db, Change::key(change).required(db)?, dir, now())?;
    }
    Ok(())
}

pub(super) fn upsert_change_for_publish(
    db: &Connection,
    p: &PreparedPublish,
    who: &Value,
    time: i64,
) -> Result<()> {
    let mut row = match Change::get(db, &p.change)? {
        Some(mut row) => {
            if row.closed.is_some() {
                return err("closed", "这个改动已经关闭，不能再发布版本");
            }
            if let Some(title) = p.title.as_ref().filter(|t| !t.is_empty()) {
                row.title.clone_from(title);
            }
            row
        }
        None => {
            let title = p.title.as_ref().unwrap_or(&p.subject);
            event(
                db,
                "opened",
                Some(&p.change),
                json!({"title": title, "name": p.who.name, "who": who}),
            )?;
            Change {
                id: p.change.clone(),
                title: title.clone(),
                created: time,
                first_base: Some(p.base.clone()),
                ..Change::default()
            }
        }
    };
    row.name.clone_from(&p.who.name);
    save_origin(db, row, p.dir.as_ref(), time)
}

pub(super) fn insert_version(
    db: &Connection,
    p: &PreparedPublish,
    seq: i64,
    created: i64,
) -> Result<()> {
    let mut change: Change = Change::key(&p.change).required(db)?;
    change.latest = Some(p.commit.clone());
    change.save(db, change.dir_id.as_deref())?;
    Version {
        commit: p.commit.clone(),
        change: p.change.clone(),
        seq,
        tree: p.tree.clone(),
        base: p.base.clone(),
        who: p.who.clone(),
        title: p.subject.clone(),
        labels: p.labels.clone(),
        created,
        head: p.head.clone(),
    }
    .insert(db)
}

pub(super) fn active_land_ids(db: &Connection, change: &str) -> Result<Vec<i64>> {
    crate::queue::active_land_ids(db, change)
}

pub(super) fn close(db: &Connection, id: &str, reason: &str) -> Result<bool> {
    let mut change: Change = Change::key(id).required(db)?;
    if change.closed.is_some() {
        if change.attached {
            change.attached = false;
            change.save(db, change.dir_id.as_deref())?;
        }
        return Ok(false);
    }
    change.attached = false;
    change.closed = Some(now());
    change.close_reason = Some(reason.to_string());
    change.save(db, change.dir_id.as_deref())?;
    Index::Open.key().raw(id.as_bytes()).delete(db);
    Ok(true)
}
