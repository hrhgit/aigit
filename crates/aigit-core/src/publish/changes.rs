//! Unified `op: "changes"` read query.
use super::filter::{ChangesAsk, ChangesFilter, HEADS_CHUNK, Select, With};
use super::query::{VersionRow, conflicts_of, fallback_who, resolve};
use crate::error::{Error, Result};
use crate::events;
use crate::names::opt_who;
use crate::queue;
use crate::request::events_ask;
use crate::store::Connection;
use crate::store::{Store, landings, meta_get, origin_json};
mod records;
use records::{fetch_many, head_matching_change_ids, main_and_event_watermarks, versions_of};
use serde_json::{Value, json};
use std::collections::BTreeSet;

type ActiveQueueRef = Option<(Option<String>, Option<String>)>;

struct ChangeView {
    id: String,
    title: String,
    name: String,
    state: String,
    created: i64,
    closed: Option<i64>,
    close_reason: Option<String>,
    opened_seq: Option<i64>,
    version_count: i64,
    conflict_count: i64,
    landing_count: i64,
    queue: Option<(Option<String>, Option<String>, Option<String>)>,
    latest: Option<VersionRow>,
    first_base: Option<String>,
    latest_landed: bool,
    last_landing: Option<(String, Option<String>, String)>,
    dir: Option<Value>,
}

impl ChangeView {
    fn format(self, main: Option<&str>) -> (Value, ActiveQueueRef) {
        let (last_entry_state, active) = match self.queue {
            None => (None, None),
            Some((Some(done), _, _)) => (Some(done), None),
            Some((None, candidate, version)) => (Some("queued".into()), Some((candidate, version))),
        };
        let who = fallback_who(self.latest.as_ref().map(|v| &v.who), self.name);
        let behind = self
            .latest
            .as_ref()
            .is_some_and(|v| Some(v.base.as_str()) != main);
        let last_landing = self.last_landing.map(|(version, head, main_commit)|
            json!({"version":version, "head":head, "main_commit":main_commit}));
        let mut item = json!({
            "id": self.id, "title": self.title, "name": who["name"], "who": who,
            "state": self.state, "created": self.created, "closed": self.closed,
            "close_reason": self.close_reason, "opened_seq": self.opened_seq,
            "behind": behind, "latest": self.latest.map(|v| v.json),
            "first_base": self.first_base, "latest_landed": self.latest_landed,
            "last_landing": last_landing, "last_entry_state": last_entry_state,
            "version_count": self.version_count, "conflict_count": self.conflict_count,
            "landing_count": self.landing_count,
        });
        if let Some(dir) = self.dir {
            item["dir"] = dir;
        }
        (item, active)
    }
}

fn attach_landings(db: &Connection, items: &mut [Value], with: &With) -> Result<()> {
    if !with.landings {
        return Ok(());
    }
    let ids: BTreeSet<&str> = items
        .iter()
        .filter(|i| i["ok"] != false)
        .filter_map(|i| i["id"].as_str())
        .collect();
    let ids: Vec<_> = ids.into_iter().collect();
    let rows = landings::batch_change_landings(db, &ids)?;
    for item in items.iter_mut().filter(|i| i["ok"] != false) {
        let list: Vec<Value> = item["id"]
            .as_str()
            .and_then(|id| rows.get(id))
            .into_iter()
            .flatten()
            .map(|(version, main_commit, reverted, n, e, m, mid, a, head)| {
                let who = opt_who((n.clone(), e.clone(), m.clone(), mid.clone(), a.clone()));
                json!({
                    "version": version,
                    "main_commit": main_commit,
                    "live": reverted.is_none(),
                    "reverted": reverted,
                    "who": who.map(|w| w.to_json()),
                    "head": head,
                })
            })
            .collect();
        item["landings"] = Value::Array(list);
    }
    Ok(())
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
    let found = records::find(db, &change, filter, machine, inline_heads, main, with)?;
    let Some((mut item, active_queue)) = found else {
        if !filter.is_empty() {
            return Ok((None, Some(change)));
        }
        let out = json!({"id": asked, "ok": false, "error": "not_found", "message": format!("没有改动 {change}")});
        return Ok((Some(out), None));
    };
    finalize_item(db, &mut item, &change, active_queue, with, required)?;
    item["ok"] = json!(true);
    Ok((Some(item), Some(change)))
}

fn finalize_rows(
    db: &Connection,
    rows_list: Vec<(Value, ActiveQueueRef)>,
    with: &With,
    required: &[String],
) -> Result<Vec<Value>> {
    let needs_extra = with.versions || with.conflicts || with.queue;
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

/// Unified `op: "changes"` read in a single snapshot. Returns `(answer, durable_done)`.
pub(crate) fn changes(store: &Store, ask: &ChangesAsk, on_disk: bool) -> Result<(Value, bool)> {
    let required = queue::required_checks(store)?;
    let machine = if ask.filter.attached {
        Some(store.machine_id()?)
    } else {
        None
    };
    store.read_snapshot(|db| {
        let (main, last_event, durable) = main_and_event_watermarks(db)?;
        let (mut items, ids_scope) = match &ask.select {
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
        attach_landings(db, &mut items, &ask.with)?;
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

/// Database-only single-change view for write responses (`publish`, `close`),
/// safe to call inside a write transaction (no git calls, no nested writes).
pub(crate) fn one_change_in(
    db: &Connection,
    change: &str,
    with: &With,
    required: &[String],
) -> Result<Value> {
    let main = meta_get(db, "last_main")?;
    let (mut item, active_queue) = records::find(
        db,
        change,
        &ChangesFilter::default(),
        None,
        None,
        main.as_deref(),
        with,
    )?
    .ok_or_else(|| Error::new("not_found", format!("没有改动 {change}")))?;
    finalize_item(db, &mut item, change, active_queue, with, required)?;
    attach_landings(db, std::slice::from_mut(&mut item), with)?;
    item["main"] = json!(main);
    Ok(item)
}
