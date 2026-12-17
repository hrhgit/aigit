use super::super::filter::build_where;
use super::super::query::{VERSION_COLS, version_from_row};
use super::*;
use rusqlite::{OptionalExtension, Row, params_from_iter};

pub(super) fn base_select_sql(with_dir: bool, filter: &str) -> String {
    let dir_cols = if with_dir {
        ", c.machine, c.path, c.git_dir, c.dir_id, c.attached"
    } else {
        ""
    };
    format!(
        concat!(
            "SELECT c.id, c.title, c.name, c.state, c.created, c.closed, c.close_reason,
                    (SELECT seq FROM events WHERE change_id=c.id AND kind='opened' ORDER BY seq LIMIT 1),
                    (SELECT COUNT(*) FROM versions WHERE change_id=c.id),
                    (SELECT COUNT(*) FROM {current_conflicts} WHERE a=c.id)
                      + (SELECT COUNT(*) FROM {current_conflicts} WHERE b=c.id),
                    ",
            crate::store::landings::change_landing_count_sql!(),
            ",
                    lq.id, lq.outcome, lq.candidate, lq.version,
                    v.commit_sha, v.change_id, v.seq, v.tree, v.base, v.name, v.email,
                    v.title, v.labels, v.created, v.machine, v.machine_id, v.agent, v.head,
                    ",
            crate::store::landings::latest_version_landed_sql!(),
            ",
                    (SELECT base FROM versions WHERE change_id=c.id ORDER BY seq LIMIT 1),
                    ll.version, llv.head, ll.main_commit{dir_cols}
             FROM changes c
             LEFT JOIN queue lq ON lq.id=(
               SELECT q.id FROM queue q WHERE q.change_id=c.id AND q.kind='land'
               ORDER BY q.id DESC LIMIT 1
             )
             LEFT JOIN versions v ON v.change_id=c.id
               AND v.seq=(SELECT MAX(seq) FROM versions WHERE change_id=c.id)
             ",
            crate::store::landings::last_landing_join_sql!(),
            "
             LEFT JOIN versions llv ON llv.commit_sha=ll.version
             {filter}"
        ),
        current_conflicts = crate::conflict::CURRENT,
        dir_cols = dir_cols,
        filter = filter,
    )
}

fn row_to_change(
    r: &Row<'_>,
    main: Option<&str>,
    with_dir: bool,
) -> rusqlite::Result<(Value, ActiveQueueRef)> {
    let queue = match r.get::<_, Option<i64>>(11)? {
        None => None,
        Some(_) => Some((r.get(12)?, r.get(13)?, r.get(14)?)),
    };
    let latest = if r.get::<_, Option<String>>(15)?.is_some() {
        Some(version_from_row(r, 15)?)
    } else {
        None
    };
    let state: String = r.get(3)?;
    let last_landing = match (r.get(31)?, r.get(33)?) {
        (Some(version), Some(main_commit)) => Some((version, r.get(32)?, main_commit)),
        _ => None,
    };
    let dir = if with_dir {
        let attached = r.get::<_, i64>(38)? != 0 && state == "open";
        Some(origin_json(
            r.get(34)?,
            r.get(35)?,
            r.get(36)?,
            r.get(37)?,
            attached,
        ))
    } else {
        None
    };
    Ok(ChangeView {
        id: r.get(0)?,
        title: r.get(1)?,
        name: r.get(2)?,
        state,
        created: r.get(4)?,
        closed: r.get(5)?,
        close_reason: r.get(6)?,
        opened_seq: r.get(7)?,
        version_count: r.get(8)?,
        conflict_count: r.get(9)?,
        landing_count: r.get(10)?,
        queue,
        latest,
        first_base: r.get(30)?,
        latest_landed: r.get(29)?,
        last_landing,
        dir,
    }
    .format(main))
}

pub(super) fn versions_of(db: &Connection, change: &str) -> Result<Vec<Value>> {
    let sql = format!("SELECT {VERSION_COLS} FROM versions WHERE change_id=?1 ORDER BY seq");
    let mut stmt = db.prepare_cached(&sql)?;
    let list = stmt
        .query_map([change], |r| Ok(version_from_row(r, 0)?.json))?
        .collect::<rusqlite::Result<_>>()?;
    Ok(list)
}

/// Resolve every `change_id` having at least one version whose `head` is in
/// `heads`, chunked to stay well under SQLite's bind variable limit while
/// using the covering index `versions_head`.
pub(super) fn head_matching_change_ids(
    db: &Connection,
    heads: &[String],
) -> Result<BTreeSet<String>> {
    let mut matched = BTreeSet::new();
    for chunk in heads.chunks(HEADS_CHUNK) {
        let marks = vec!["?"; chunk.len()].join(",");
        let sql = format!(
            "SELECT DISTINCT change_id FROM versions WHERE head IS NOT NULL AND head IN ({marks})"
        );
        let mut stmt = db.prepare(&sql)?;
        let iter = stmt.query_map(params_from_iter(chunk.iter().map(String::as_str)), |r| {
            r.get::<_, String>(0)
        })?;
        for row in iter {
            matched.insert(row?);
        }
    }
    Ok(matched)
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
    let found = if filter.is_empty() {
        let sql = base_select_sql(with.dir, "WHERE c.id=?1");
        db.prepare_cached(&sql)?
            .query_row([change], |r| row_to_change(r, main, with.dir))
            .optional()?
    } else {
        let (clause, params) = build_where(
            Some(change),
            false,
            filter,
            machine,
            inline_heads,
            None,
            false,
        );
        let sql = base_select_sql(with.dir, &clause);
        if inline_heads.is_some() {
            db.prepare(&sql)?
                .query_row(params_from_iter(params.iter()), |r| {
                    row_to_change(r, main, with.dir)
                })
                .optional()?
        } else {
            db.prepare_cached(&sql)?
                .query_row(params_from_iter(params.iter()), |r| {
                    row_to_change(r, main, with.dir)
                })
                .optional()?
        }
    };
    Ok(found)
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
    let rows_list: Vec<(Value, ActiveQueueRef)> = match filter.heads.as_deref() {
        Some([]) => return Ok(vec![]),
        Some(heads) if heads.len() > HEADS_CHUNK => {
            let matched: Vec<String> = head_matching_change_ids(db, heads)?.into_iter().collect();
            if matched.is_empty() {
                return Ok(vec![]);
            }
            let mut combined = Vec::with_capacity(matched.len());
            for chunk in matched.chunks(HEADS_CHUNK) {
                let (clause, params) =
                    build_where(None, only_open, filter, machine, None, Some(chunk), true);
                let sql = base_select_sql(with.dir, &clause);
                let mut stmt = db.prepare(&sql)?;
                let part: Vec<(Value, ActiveQueueRef)> = stmt
                    .query_map(params_from_iter(params.iter()), |r| {
                        row_to_change(r, main, with.dir)
                    })?
                    .collect::<rusqlite::Result<_>>()?;
                combined.extend(part);
            }
            combined.sort_by(|(a, _), (b, _)| {
                let ka = (
                    a["created"].as_i64().unwrap_or(0),
                    a["id"].as_str().unwrap_or(""),
                );
                let kb = (
                    b["created"].as_i64().unwrap_or(0),
                    b["id"].as_str().unwrap_or(""),
                );
                ka.cmp(&kb)
            });
            combined
        }
        Some(heads) => {
            let (clause, params) =
                build_where(None, only_open, filter, machine, Some(heads), None, true);
            let sql = base_select_sql(with.dir, &clause);
            let mut stmt = db.prepare(&sql)?;
            stmt.query_map(params_from_iter(params.iter()), |r| {
                row_to_change(r, main, with.dir)
            })?
            .collect::<rusqlite::Result<_>>()?
        }
        None => {
            let (clause, params) = build_where(None, only_open, filter, machine, None, None, true);
            let sql = base_select_sql(with.dir, &clause);
            let mut stmt = db.prepare_cached(&sql)?;
            stmt.query_map(params_from_iter(params.iter()), |r| {
                row_to_change(r, main, with.dir)
            })?
            .collect::<rusqlite::Result<_>>()?
        }
    };
    finalize_rows(db, rows_list, with, required)
}

pub(super) fn main_and_event_watermarks(db: &Connection) -> Result<(Option<String>, i64, i64)> {
    let sql = "SELECT (SELECT value FROM meta WHERE key='last_main'),
                      COALESCE((SELECT MAX(seq) FROM events), 0),
                      COALESCE((SELECT CAST(value AS INTEGER) FROM meta WHERE key='events_durable'), 0)";
    Ok(db
        .prepare_cached(sql)?
        .query_row([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?)
}
