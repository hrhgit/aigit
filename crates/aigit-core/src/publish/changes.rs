//! Unified `op: "changes"` read query replacing `status`, `show`, `changes`, and `latest`.
use super::query::{VERSION_COLS, conflicts_of, fallback_who, resolve, version_from_row};
use crate::error::{Error, Result, err};
use crate::events;
use crate::names::opt_who;
use crate::queue;
use crate::request::{events_ask, kinds};
use crate::store::{Store, meta_get, origin_json, rows};
use rusqlite::{Connection, OptionalExtension, Row};
use serde_json::{Value, json};

/// Maximum number of change ids accepted in one `ids` request.
pub const CHANGES_MAX: usize = 1000;

/// Optional sections requested via `with`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct With {
    pub versions: bool,
    pub conflicts: bool,
    pub landings: bool,
    pub queue: bool,
    pub dir: bool,
}

impl With {
    /// Sections returned by `publish` and `close` (matching the former `status` scope).
    pub(crate) fn status_like() -> Self {
        Self {
            versions: false,
            conflicts: true,
            landings: true,
            queue: true,
            dir: false,
        }
    }

    fn parse(req: &Value) -> Result<Self> {
        let arr = match req.get("with") {
            None | Some(Value::Null) => return Ok(Self::default()),
            Some(Value::Array(arr)) => arr,
            Some(_) => return err("usage", "请求的 with 要是字符串列表"),
        };
        let mut out = Self::default();
        for item in arr {
            let Some(name) = item.as_str() else {
                return err("usage", "with 里要写字符串");
            };
            match name {
                "versions" => out.versions = true,
                "conflicts" => out.conflicts = true,
                "landings" => out.landings = true,
                "queue" => out.queue = true,
                "dir" => out.dir = true,
                other => {
                    return err(
                        "usage",
                        format!(
                            "with 不认识 {other}（只认 versions、conflicts、landings、queue、dir）"
                        ),
                    );
                }
            }
        }
        Ok(out)
    }
}

enum Select {
    Ids(Vec<Value>),
    Open,
    All,
}

struct EventsOpt {
    raw: Value,
    only: Vec<String>,
    skip: Vec<String>,
    top_on_disk: bool,
}

/// Validated parameters for `op: "changes"`.
pub(crate) struct ChangesAsk {
    select: Select,
    with: With,
    events: Option<EventsOpt>,
}

impl ChangesAsk {
    /// Parse `req`: strictly one of `ids`, `open: true`, `all: true`; optional `with`;
    /// optional `events` object for same-snapshot event reading.
    pub(crate) fn of(req: &Value) -> Result<Self> {
        let opt_flag = |k: &str| -> Result<bool> {
            match req.get(k) {
                None | Some(Value::Null) => Ok(false),
                Some(Value::Bool(b)) => Ok(*b),
                Some(_) => err("usage", format!("请求的 {k} 要是布尔值")),
            }
        };
        let open = opt_flag("open")?;
        let all = opt_flag("all")?;
        let ids = match req.get("ids") {
            None | Some(Value::Null) => None,
            Some(Value::Array(ids)) => Some(ids.clone()),
            Some(_) => return err("usage", "请求的 ids 要是改动号的列表"),
        };
        let chosen = usize::from(ids.is_some()) + usize::from(open) + usize::from(all);
        if chosen == 0 {
            return err("usage", "请求要写 ids、open: true 或 all: true 中的一个");
        }
        if chosen > 1 {
            return err("usage", "ids、open: true、all: true 只能写一个");
        }
        let select = match (ids, open, all) {
            (Some(ids), false, false) => {
                if ids.len() > CHANGES_MAX {
                    let text = format!("一次最多问 {CHANGES_MAX} 个改动，这次是 {} 个", ids.len());
                    return err("usage", text);
                }
                Select::Ids(ids)
            }
            (None, true, false) => Select::Open,
            (None, false, true) => Select::All,
            _ => unreachable!(),
        };
        let with = With::parse(req)?;
        let top_on_disk = opt_flag("on_disk")?;
        let events = match req.get("events") {
            None | Some(Value::Null) => None,
            Some(ask) if ask.is_object() => Some(EventsOpt {
                only: kinds(ask, "kinds")?,
                skip: kinds(ask, "exclude")?,
                raw: ask.clone(),
                top_on_disk,
            }),
            Some(_) => return err("usage", "请求的 events 要是一个 JSON 对象"),
        };
        Ok(Self {
            select,
            with,
            events,
        })
    }
}

fn base_select_sql(with_dir: bool, filter: &str) -> String {
    let dir_cols = if with_dir {
        ", c.machine, c.path, c.git_dir, c.dir_id"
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
                    (SELECT COUNT(*) FROM landings l WHERE l.change_id=c.id AND ",
            crate::store::live_landing!(),
            "),
                    lq.id, lq.outcome, lq.candidate, lq.version,
                    v.commit_sha, v.change_id, v.seq, v.tree, v.base, v.name, v.email,
                    v.title, v.labels, v.created, v.machine, v.machine_id, v.agent, v.head,
                    EXISTS(SELECT 1 FROM landings l
                           WHERE l.change_id=c.id AND l.version=v.commit_sha AND ",
            crate::store::live_landing!(),
            "),
                    (SELECT base FROM versions WHERE change_id=c.id ORDER BY seq LIMIT 1),
                    ll.version, llv.head, ll.main_commit{dir_cols}
             FROM changes c
             LEFT JOIN queue lq ON lq.id=(
               SELECT q.id FROM queue q WHERE q.change_id=c.id AND q.kind='land'
               ORDER BY q.id DESC LIMIT 1
             )
             LEFT JOIN versions v ON v.change_id=c.id
               AND v.seq=(SELECT MAX(seq) FROM versions WHERE change_id=c.id)
             LEFT JOIN landings ll ON ll.rowid=(
               SELECT l.rowid FROM landings l
               WHERE l.change_id=c.id AND ",
            crate::store::live_landing!(),
            " ORDER BY l.rowid DESC LIMIT 1
             )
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
        "state": r.get::<_, String>(3)?,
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
        item["dir"] = origin_json(r.get(34)?, r.get(35)?, r.get(36)?, r.get(37)?);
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

fn landings_of(db: &Connection, change: &str) -> Result<Vec<Value>> {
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
    let mut out = vec![];
    for (version, main_commit, reverted, name, email, mach, mid, agent, head) in
        rows::<LandedRow>(db, sql, [change])?
    {
        let who = opt_who((name, email, mach, mid, agent)).map(|w| w.to_json());
        out.push(json!({
            "version": version,
            "main_commit": main_commit,
            "reverted": reverted,
            "who": who,
            "head": head,
        }));
    }
    Ok(out)
}

fn finalize_item(
    db: &Connection,
    item: &mut Value,
    change: &str,
    active_queue: ActiveQueueRef,
    with: &With,
    required: &[String],
) -> Result<()> {
    if with.versions {
        item["versions"] = json!(versions_of(db, change)?);
    }
    if with.conflicts {
        item["conflicts"] = json!(conflicts_of(db, change)?);
    }
    if with.landings {
        item["landings"] = json!(landings_of(db, change)?);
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

fn fetch_one_by_id(
    db: &Connection,
    asked: &Value,
    main: Option<&str>,
    with: &With,
    required: &[String],
) -> Result<(Value, Option<String>)> {
    let resolved = match asked.as_str() {
        Some(text) => resolve(db, text),
        None => err("usage", "ids 里要写字符串"),
    };
    let change = match resolved {
        Ok(change) => change,
        Err(e) => {
            let mut out = json!({"id": asked, "ok": false, "error": e.code, "message": e.message});
            if !e.data.is_null() {
                out["data"] = e.data;
            }
            return Ok((out, None));
        }
    };
    let sql = base_select_sql(with.dir, "WHERE c.id=?1");
    let found = db
        .prepare_cached(&sql)?
        .query_row([&change], |r| row_to_change(r, main, with.dir))
        .optional()?;
    let Some((mut item, active_queue)) = found else {
        let out = json!({"id": asked, "ok": false, "error": "not_found", "message": format!("没有改动 {change}")});
        return Ok((out, None));
    };
    finalize_item(db, &mut item, &change, active_queue, with, required)?;
    item["ok"] = json!(true);
    Ok((item, Some(change)))
}

fn fetch_many(
    db: &Connection,
    only_open: bool,
    main: Option<&str>,
    with: &With,
    required: &[String],
) -> Result<Vec<Value>> {
    let filter = if only_open {
        "WHERE c.state='open' ORDER BY c.created, c.id"
    } else {
        "ORDER BY c.created, c.id"
    };
    let sql = base_select_sql(with.dir, filter);
    let mut stmt = db.prepare_cached(&sql)?;
    let rows_list: Vec<(Value, ActiveQueueRef)> = stmt
        .query_map([], |r| row_to_change(r, main, with.dir))?
        .collect::<rusqlite::Result<_>>()?;
    drop(stmt);
    let needs_extra = with.versions || with.conflicts || with.landings || with.queue;
    let mut items = Vec::with_capacity(rows_list.len());
    for (mut item, active_queue) in rows_list {
        if (needs_extra || (active_queue.is_some() && !required.is_empty()))
            && let Some(id) = item["id"].as_str().map(str::to_string)
        {
            finalize_item(db, &mut item, &id, active_queue, with, required)?;
        }
        item["ok"] = json!(true);
        items.push(item);
    }
    Ok(items)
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
    store.read_snapshot(|db| {
        let (main, last_event, durable) = main_and_event_watermarks(db)?;
        let (items, single_scope) = match &ask.select {
            Select::Ids(ids) => {
                let mut out = Vec::with_capacity(ids.len());
                let mut only_one = None;
                for (i, id) in ids.iter().enumerate() {
                    let (item, resolved) =
                        fetch_one_by_id(db, id, main.as_deref(), &ask.with, &required)?;
                    if i == 0 && ids.len() == 1 {
                        only_one = Some(resolved.unwrap_or_default());
                    }
                    out.push(item);
                }
                (out, only_one)
            }
            Select::Open => (
                fetch_many(db, true, main.as_deref(), &ask.with, &required)?,
                None,
            ),
            Select::All => (
                fetch_many(db, false, main.as_deref(), &ask.with, &required)?,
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
            let mut ev_ask = events_ask(&ev.raw, single_scope.as_deref(), &only, &skip);
            ev_ask.on_disk |= ev.top_on_disk;
            let read = events::read_in(db, durable, &ev_ask)?;
            // Do not force a WAL flush for other changes' or filtered-out
            // unflushed events: keep `last_event` within what is already on
            // disk plus whatever events this call actually returned.
            let returned_max = read["events"]
                .as_array()
                .and_then(|a| a.last())
                .and_then(|e| e["seq"].as_i64())
                .unwrap_or(0);
            resp["last_event"] = json!(durable.max(returned_max).min(last_event));
            resp["events"] = read["events"].clone();
            resp["next"] = read["next"].clone();
        }
        if on_disk {
            crate::request::cap_on_disk(&mut resp, durable);
            return Ok((resp, true));
        }
        let next = resp.get("next").and_then(Value::as_i64).unwrap_or(0);
        let durable_done = last_event <= durable && next <= durable;
        Ok((resp, durable_done))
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
    finalize_item(db, &mut item, change, active_queue, with, required)?;
    item["main"] = json!(main);
    Ok(item)
}

#[cfg(test)]
#[path = "changes_tests.rs"]
mod tests;
