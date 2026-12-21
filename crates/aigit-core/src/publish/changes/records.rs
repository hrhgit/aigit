//! Change views from native secondary indexes. A single-ID query never
//! scans other changes or their event histories.
use super::super::query::opened_seq;
use super::*;
use crate::store::native::{Change, Index, Version};
use crate::store::parsed;

fn version_row(v: Version) -> VersionRow {
    let who = v.who.to_json();
    let json = json!({
        "commit": v.commit, "change": v.change, "seq": v.seq, "tree": v.tree,
        "base": v.base, "name": v.who.name, "who": who, "title": v.title,
        "labels": parsed(v.labels), "created": v.created, "head": v.head,
    });
    VersionRow {
        json,
        base: v.base,
        who,
    }
}

pub(super) fn versions_of(db: &Connection, change: &str) -> Result<Vec<Value>> {
    Index::ByChange
        .text(change)
        .all::<String>(db)?
        .into_iter()
        .map(|commit| Ok(version_row(Index::Version.text(&commit).required(db)?).json))
        .collect()
}

pub(super) fn main_and_event_watermarks(db: &Connection) -> Result<(Option<String>, i64, i64)> {
    let (last, durable) = Store::event_watermarks_in(db)?;
    Ok((meta_get(db, "last_main")?, last, durable))
}

pub(super) fn head_matching_change_ids(
    db: &Connection,
    heads: &[String],
) -> Result<BTreeSet<String>> {
    let mut matched = BTreeSet::new();
    for head in heads {
        matched.extend(Index::Head.text(head).all::<String>(db)?);
    }
    Ok(matched)
}

fn matches(c: &Change, filter: &ChangesFilter, machine: Option<&str>) -> bool {
    (!filter.attached || (c.attached && c.closed.is_none() && c.machine.as_deref() == machine))
        && (filter.dir_id.is_none() || c.dir_id == filter.dir_id)
}

fn render(
    db: &Connection,
    c: Change,
    main: Option<&str>,
    with: &With,
) -> Result<(Value, ActiveQueueRef)> {
    let latest: Option<Version> = c
        .latest
        .as_ref()
        .map(|sha| Index::Version.text(sha).required(db))
        .transpose()?;
    let summary = landings::summary(db, &c.id, c.latest.as_deref())?;
    let dir = with.dir.then(|| {
        origin_json(
            c.machine,
            c.path,
            c.git_dir,
            c.dir_id,
            c.attached && c.closed.is_none(),
        )
    });
    let row = ChangeView {
        opened_seq: opened_seq(db, &c.id)?,
        queue: queue::latest_land_state(db, &c.id)?,
        version_count: latest.as_ref().map_or(0, |v| v.seq),
        conflict_count: crate::conflict::current_count(db, &c.id)?,
        latest: latest.map(version_row),
        landing_count: summary.count,
        latest_landed: summary.latest_landed,
        last_landing: summary.last,
        id: c.id,
        title: c.title,
        name: c.name,
        state: if c.closed.is_some() { "closed" } else { "open" }.into(),
        created: c.created,
        closed: c.closed,
        close_reason: c.close_reason,
        first_base: c.first_base,
        dir,
    };
    Ok(row.format(main))
}

pub(super) fn find(
    db: &Connection,
    change: &str,
    filter: &ChangesFilter,
    machine: Option<&str>,
    inline_heads: Option<&[String]>,
    main: Option<&str>,
    with: &With,
) -> Result<Option<(Value, ActiveQueueRef)>> {
    let Some(c) = Change::get(db, change)? else {
        return Ok(None);
    };
    if !matches(&c, filter, machine) {
        return Ok(None);
    }
    if let Some(heads) = inline_heads
        && !head_matching_change_ids(db, heads)?.contains(change)
    {
        return Ok(None);
    }
    Ok(Some(render(db, c, main, with)?))
}

pub(super) fn fetch_many(
    db: &Connection,
    only_open: bool,
    filter: &ChangesFilter,
    machine: Option<&str>,
    main: Option<&str>,
    with: &With,
    required: &[String],
) -> Result<Vec<Value>> {
    let ids: Option<Vec<String>> = if let Some(heads) = &filter.heads {
        Some(head_matching_change_ids(db, heads)?.into_iter().collect())
    } else if let Some(dir) = &filter.dir_id {
        Some(Index::Dir.text(dir).all(db)?)
    } else if only_open || filter.attached {
        Some(
            crate::publish::latest_open(db)?
                .into_iter()
                .map(|v| v.change)
                .collect(),
        )
    } else {
        None
    };
    let mut changes: Vec<Change> = if let Some(ids) = ids {
        ids.into_iter()
            .map(|id| Change::key(&id).required(db))
            .collect::<Result<_>>()?
    } else {
        Index::Change.key().all(db)?
    };
    changes.retain(|c| (!only_open || c.closed.is_none()) && matches(c, filter, machine));
    changes.sort_by(|a, b| (a.created, &a.id).cmp(&(b.created, &b.id)));
    let rows = changes
        .into_iter()
        .map(|c| render(db, c, main, with))
        .collect::<Result<_>>()?;
    finalize_rows(db, rows, with, required)
}
