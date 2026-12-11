//! Unified `op: "changes"` read query.
use super::filter::{ChangesAsk, ChangesFilter, HEADS_CHUNK, Select, With, build_where};
use super::query::{VERSION_COLS, conflicts_of, fallback_who, resolve, version_from_row};
use crate::error::{Error, Result};
use crate::events;
use crate::names::opt_who;
use crate::queue;
use crate::request::events_ask;
use crate::store::{Store, landings, meta_get, origin_json};
use rusqlite::{Connection, OptionalExtension, Row, params_from_iter};
use serde_json::{Value, json};
use std::collections::BTreeSet;

fn base_select_sql(with_dir: bool, filter: &str) -> String {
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
                    (SELECT COUNT(*) FROM conflicts WHERE a=c.id)
                      + (SELECT COUNT(*) FROM conflicts WHERE b=c.id),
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
        dir_cols = dir_cols,
        filter = filter,
    )
}

type ActiveQueueRef = Option<(Option<String>, Option<String>)>;

fn row_to_change(
    r: &Row<'_>,
    main: Option<&str>,
    with_dir: bool,
) -> rusqlite::Result<(Value, ActiveQueueRef)> {
    let lq_id: Option<i64> = r.get(11)?;
    let lq_outcome: Option<String> = r.get(12)?;
    let lq_cand: Option<String> = r.get(13)?;
    let lq_ver: Option<String> = r.get(14)?;
    let (last_entry_state, active_queue) = match (lq_id, lq_outcome) {
        (None, _) => (None, None),
        (Some(_), Some(done)) => (Some(done), None),
        (Some(_), None) => (Some("queued".to_string()), Some((lq_cand, lq_ver))),
    };

    let has_version = r.get::<_, Option<String>>(15)?.is_some();
    let ver = if has_version {
        Some(version_from_row(r, 15)?)
    } else {
        None
    };
    let stored_name: String = r.get(2)?;
    let state: String = r.get(3)?;
    let who = fallback_who(ver.as_ref().map(|v| &v.who), stored_name.clone());
    let name = who["name"].as_str().unwrap_or(&stored_name).to_string();
    let behind = ver.as_ref().is_some_and(|v| Some(v.base.as_str()) != main);
    let last_landing = match (
        r.get::<_, Option<String>>(31)?,
        r.get::<_, Option<String>>(32)?,
        r.get::<_, Option<String>>(33)?,
    ) {
        (Some(version), head, Some(main_commit)) => {
            json!({"version": version, "head": head, "main_commit": main_commit})
        }
        _ => Value::Null,
    };
    let mut item = json!({
        "id": r.get::<_, String>(0)?,
        "title": r.get::<_, String>(1)?,
        "name": name,
        "who": who,
        "state": state,
        "created": r.get::<_, i64>(4)?,
        "closed": r.get::<_, Option<i64>>(5)?,
        "close_reason": r.get::<_, Option<String>>(6)?,
        "opened_seq": r.get::<_, Option<i64>>(7)?,
        "behind": behind,
        "latest": ver.map(|v| v.json),
        "first_base": r.get::<_, Option<String>>(30)?,
        "latest_landed": r.get::<_, bool>(29)?,
        "last_landing": last_landing,
        "last_entry_state": last_entry_state,
        "version_count": r.get::<_, i64>(8)?,
        "conflict_count": r.get::<_, i64>(9)?,
        "landing_count": r.get::<_, i64>(10)?,
    });
    if with_dir {
        let attached = r.get::<_, i64>(38)? != 0 && state == "open";
        item["dir"] = origin_json(r.get(34)?, r.get(35)?, r.get(36)?, r.get(37)?, attached);
    }
    Ok((item, active_queue))
}

fn versions_of(db: &Connection, change: &str) -> Result<Vec<Value>> {
    let sql = format!("SELECT {VERSION_COLS} FROM versions WHERE change_id=?1 ORDER BY seq");
    let mut stmt = db.prepare_cached(&sql)?;
    let list = stmt
        .query_map([change], |r| Ok(version_from_row(r, 0)?.json))?
        .collect::<rusqlite::Result<_>>()?;
    Ok(list)
}

fn format_landings(rows_list: Vec<landings::ChangeLandingRow>) -> Vec<Value> {
    let mut out = Vec::with_capacity(rows_list.len());
    for (version, main_commit, reverted, reverted_intent, name, email, mach, mid, agent, head) in
        rows_list
    {
        let who = opt_who((name, email, mach, mid, agent)).map(|w| w.to_json());
        let live = reverted.is_none();
        let mut obj = json!({
            "version": version,
            "main_commit": main_commit,
            "live": live,
            "reverted": reverted,
            "who": who,
            "head": head,
        });
        if let Some(intent) = reverted_intent {
            obj["reverted_intent"] = json!(intent);
        }
        out.push(obj);
    }
    out
}

fn landings_of(db: &Connection, change: &str) -> Result<Vec<Value>> {
    Ok(format_landings(landings::change_landings_list(db, change)?))
}

fn finalize_item(
    db: &Connection,
    item: &mut Value,
    change: &str,
    active_queue: ActiveQueueRef,
    with: &With,
    required: &[String],
    preloaded_landings: Option<Vec<landings::ChangeLandingRow>>,
) -> Result<()> {
    if with.versions {
        item["versions"] = json!(versions_of(db, change)?);
    }
    if with.conflicts {
        item["conflicts"] = json!(conflicts_of(db, change)?);
    }
    if with.landings {
        let list = match preloaded_landings {
            Some(rows_list) => format_landings(rows_list),
            None => landings_of(db, change)?,
        };
        item["landings"] = json!(list);
    }
    if with.queue {
        let entry = queue::last_entry(db, change, required)?;
        if let Some(state) = entry.as_ref().and_then(|e| e["state"].as_str()) {
            item["last_entry_state"] = json!(state);
        }
        item["queue"] = json!(entry);
    } else if let Some((cand, ver)) = active_queue
        && !required.is_empty()
    {
        let state =
            queue::compute_active_land_state(db, required, cand.as_deref(), ver.as_deref())?;
        item["last_entry_state"] = json!(state);
    }
    Ok(())
}

/// Resolve every `change_id` having at least one version whose `head` is in
/// `heads`, chunked to stay well under SQLite's bind variable limit while
/// using the covering index `versions_head`.
fn head_matching_change_ids(db: &Connection, heads: &[String]) -> Result<BTreeSet<String>> {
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

#[allow(clippy::too_many_arguments)]
fn fetch_one_by_id(
    db: &Connection,
    asked: &Value,
    filter: &ChangesFilter,
    machine: Option<&str>,
    prematched_heads: Option<&BTreeSet<String>>,
    main: Option<&str>,
    with: &With,
    required: &[String],
) -> Result<(Option<Value>, Option<String>)> {
    let resolved = match asked.as_str() {
        Some(text) => resolve(db, text),
        None => crate::error::err("usage", "ids 里要写字符串"),
    };
    let change = match resolved {
        Ok(change) => change,
        Err(e) => {
            let mut out = json!({"id": asked, "ok": false, "error": e.code, "message": e.message});
            if !e.data.is_null() {
                out["data"] = e.data;
            }
            return Ok((Some(out), None));
        }
    };
    if let Some(matched) = prematched_heads
        && !matched.contains(&change)
    {
        return Ok((None, Some(change)));
    }
    let inline_heads = match (prematched_heads, filter.heads.as_deref()) {
        (Some(_), _) | (None, None) => None,
        (None, Some([])) => return Ok((None, Some(change))),
        (None, Some(heads)) => Some(heads),
    };
    let found = if filter.is_empty() {
        let sql = base_select_sql(with.dir, "WHERE c.id=?1");
        db.prepare_cached(&sql)?
            .query_row([&change], |r| row_to_change(r, main, with.dir))
            .optional()?
    } else {
        let (clause, params) = build_where(
            Some(&change),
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
    let Some((mut item, active_queue)) = found else {
        if !filter.is_empty() {
            return Ok((None, Some(change)));
        }
        let out = json!({"id": asked, "ok": false, "error": "not_found", "message": format!("没有改动 {change}")});
        return Ok((Some(out), None));
    };
    finalize_item(db, &mut item, &change, active_queue, with, required, None)?;
    item["ok"] = json!(true);
    Ok((Some(item), Some(change)))
}

fn finalize_rows(
    db: &Connection,
    rows_list: Vec<(Value, ActiveQueueRef)>,
    with: &With,
    required: &[String],
) -> Result<Vec<Value>> {
    let needs_extra = with.versions || with.conflicts || with.landings || with.queue;
    // Batch-load `landings` for all returned changes in one chunked SQL query (`revfixrev` R37).
    let mut landings_map = if with.landings && !rows_list.is_empty() {
        let ids: Vec<&str> = rows_list
            .iter()
            .filter_map(|(item, _)| item["id"].as_str())
            .collect();
        landings::batch_change_landings(db, &ids)?
    } else {
        std::collections::HashMap::new()
    };
    let mut items = Vec::with_capacity(rows_list.len());
    for (mut item, active_queue) in rows_list {
        if (needs_extra || (active_queue.is_some() && !required.is_empty()))
            && let Some(id) = item["id"].as_str().map(str::to_string)
        {
            let preloaded = with
                .landings
                .then(|| landings_map.remove(&id).unwrap_or_default());
            finalize_item(db, &mut item, &id, active_queue, with, required, preloaded)?;
        }
        item["ok"] = json!(true);
        items.push(item);
    }
    Ok(items)
}

fn fetch_many(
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

fn main_and_event_watermarks(db: &Connection) -> Result<(Option<String>, i64, i64)> {
    let sql = "SELECT (SELECT value FROM meta WHERE key='last_main'),
                      COALESCE((SELECT MAX(seq) FROM events), 0),
                      COALESCE((SELECT CAST(value AS INTEGER) FROM meta WHERE key='events_durable'), 0)";
    Ok(db
        .prepare_cached(sql)?
        .query_row([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?)
}

/// Unified `op: "changes"` read in a single WAL snapshot. Returns `(answer, durable_done)`.
pub(crate) fn changes(store: &Store, ask: &ChangesAsk, on_disk: bool) -> Result<(Value, bool)> {
    let required = queue::required_checks(store)?;
    let machine = if ask.filter.attached {
        Some(store.machine_id()?)
    } else {
        None
    };
    store.read_snapshot(|db| {
        let (main, last_event, durable) = main_and_event_watermarks(db)?;
        let (items, ids_scope) = match &ask.select {
            Select::Ids(ids) => {
                let prematched = match ask.filter.heads.as_deref() {
                    Some(heads) if heads.len() > HEADS_CHUNK => {
                        Some(head_matching_change_ids(db, heads)?)
                    }
                    _ => None,
                };
                let mut out = Vec::with_capacity(ids.len());
                let mut matched_ids = Vec::new();
                let mut seen_ids = BTreeSet::new();
                for id in ids {
                    let (item, resolved) = fetch_one_by_id(
                        db,
                        id,
                        &ask.filter,
                        machine.as_deref(),
                        prematched.as_ref(),
                        main.as_deref(),
                        &ask.with,
                        &required,
                    )?;
                    if let Some(item) = item {
                        if let Some(cid) = resolved
                            && seen_ids.insert(cid.clone())
                        {
                            matched_ids.push(cid);
                        }
                        out.push(item);
                    }
                }
                (out, Some(matched_ids))
            }
            Select::Query { only_open } => (
                fetch_many(
                    db,
                    *only_open,
                    &ask.filter,
                    machine.as_deref(),
                    main.as_deref(),
                    &ask.with,
                    &required,
                )?,
                None,
            ),
        };
        let mut resp = json!({
            "changes": items,
            "main": main,
            "last_event": last_event,
        });
        if let Some(ev) = &ask.events {
            let only: Vec<&str> = ev.only.iter().map(String::as_str).collect();
            let skip: Vec<&str> = ev.skip.iter().map(String::as_str).collect();
            let id_refs: Vec<&str> = ids_scope
                .as_deref()
                .map(|v| v.iter().map(String::as_str).collect())
                .unwrap_or_default();
            let scope = match &ids_scope {
                Some(_) => events::Scope::ChangesOnly(&id_refs),
                None => events::Scope::All,
            };
            let mut ev_ask = events_ask(&ev.raw, scope, &only, &skip);
            ev_ask.on_disk |= ev.top_on_disk;
            let read = events::read_in(db, durable, &ev_ask)?;
            resp["events"] = read["events"].clone();
            resp["next"] = read["next"].clone();
        }
        if on_disk {
            crate::request::cap_on_disk(&mut resp, durable);
            return Ok((resp, true));
        }
        Ok((resp, last_event <= durable))
    })
}

/// Pure-SQLite single-change view for write responses (`publish`, `close`),
/// safe to call inside a write transaction (no git calls, no nested writes).
pub(crate) fn one_change_in(
    db: &Connection,
    change: &str,
    with: &With,
    required: &[String],
) -> Result<Value> {
    let main = meta_get(db, "last_main")?;
    let sql = base_select_sql(with.dir, "WHERE c.id=?1");
    let (mut item, active_queue) = db
        .prepare_cached(&sql)?
        .query_row([change], |r| row_to_change(r, main.as_deref(), with.dir))
        .optional()?
        .ok_or_else(|| Error::new("not_found", format!("没有改动 {change}")))?;
    finalize_item(db, &mut item, change, active_queue, with, required, None)?;
    item["main"] = json!(main);
    Ok(item)
}

#[cfg(test)]
#[path = "changes_tests.rs"]
mod tests;
