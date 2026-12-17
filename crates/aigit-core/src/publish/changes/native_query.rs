use super::filter::{ChangesAsk, Select, With};
use crate::error::{Error, Result};
use crate::events;
use crate::queue;
use crate::request::events_ask;
use crate::store::native::{Change, Index};
use crate::store::{Connection, Store, meta_get, parsed};
use serde_json::{Value, json};

pub(crate) fn changes(store: &Store, ask: &ChangesAsk, on_disk: bool) -> Result<(Value, bool)> {
    let required = queue::required_checks(store)?;
    store.read_snapshot(|db| {
        let main = meta_get(db, "last_main")?;
        let items = match &ask.select {
            Select::Ids(ids) => ids
                .iter()
                .filter_map(|id| {
                    let id = id.as_str()?;
                    let resolved = crate::publish::resolve(db, id);
                    match resolved {
                        Ok(full) => Change::get(db, &full)
                            .ok()
                            .flatten()
                            .and_then(|c| render(db, c, main.as_deref(), &ask.with).ok()),
                        Err(e) => {
                            let mut out = json!({"id": id, "ok": false, "error": e.code, "message": e.message});
                            if !e.data.is_null() {
                                out["data"] = e.data;
                            }
                            Some(out)
                        }
                    }
                })
                .collect::<Vec<_>>(),
            Select::Query { only_open } => {
                let mut cs: Vec<_> = Index::Change.key().all(db)?;
                cs.retain(|c: &Change| {
                    (!*only_open || c.closed.is_none())
                        && (!ask.filter.attached || c.attached)
                        && ask
                            .filter
                            .dir_id
                            .as_deref()
                            .is_none_or(|id| c.dir_id.as_deref() == Some(id))
                        && ask.filter.heads.as_ref().is_none_or(|heads| {
                            heads.iter().any(|h| {
                                Index::ByChange
                                    .text(&c.id)
                                    .values::<String>(db, false, usize::MAX)
                                    .unwrap_or_default()
                                    .into_iter()
                                    .any(|sha| {
                                        Index::Version
                                            .text(&sha)
                                            .get::<crate::store::native::Version>(db)
                                            .ok()
                                            .flatten()
                                            .is_some_and(|v| v.head.as_deref() == Some(h))
                                    })
                            })
                        })
                });
                cs.into_iter()
                    .map(|c| render(db, c, main.as_deref(), &ask.with))
                    .collect::<Result<_>>()?
            }
        };
        let (last_event, durable) = db.watermarks()?;
        let mut response = json!({"changes": items, "main": main, "last_event": last_event});
        if let Some(ev) = &ask.events {
            let only: Vec<&str> = ev.only.iter().map(String::as_str).collect();
            let skip: Vec<&str> = ev.skip.iter().map(String::as_str).collect();
            let scope = events::Scope::All;
            let mut ea = events_ask(&ev.raw, scope, &only, &skip);
            ea.on_disk |= ev.top_on_disk;
            let read = events::read_in(db, durable as i64, &ea)?;
            response["events"] = read["events"].clone();
            response["next"] = read["next"].clone();
        }
        Ok((response, on_disk || last_event <= durable))
    })
}

pub(crate) fn one_change_in(
    db: &Connection,
    change: &str,
    with: &With,
    _required: &[String],
) -> Result<Value> {
    let c = Change::get(db, change)?
        .ok_or_else(|| Error::new("not_found", format!("没有改动 {change}")))?;
    render(db, c, meta_get(db, "last_main")?.as_deref(), with)
}

pub(super) fn render(db: &Connection, c: Change, main: Option<&str>, with: &With) -> Result<Value> {
    let latest: Option<crate::store::native::Version> = c
        .latest
        .as_ref()
        .map(|sha| Index::Version.text(sha).required(db))
        .transpose()?;
    let latest_json = latest.as_ref().map(|v| json!({"commit":v.commit,"change":v.change,"seq":v.seq,"tree":v.tree,"base":v.base,"name":v.who.name,"who":v.who.to_json(),"title":v.title,"labels":crate::store::parsed(v.labels.clone()),"created":v.created,"head":v.head}));
    let version_count = Index::ByChange
        .text(&c.id)
        .scan(db, false, usize::MAX)?
        .len() as i64;
    let who = latest.as_ref().map(|v| v.who.to_json()).unwrap_or_else(
        || json!({"name":c.name,"email":"","machine":null,"machine_id":null,"agent":null}),
    );
    let summary = crate::store::landings::summary(db, &c.id, c.latest.as_deref())?;
    let mut out = json!({
        "ok": true,
        "id": c.id, "title": c.title, "name": who["name"], "who": who,
        "state": if c.closed.is_some(){"closed"}else{"open"}, "created": c.created,
        "closed": c.closed, "close_reason": c.close_reason,
        "opened_seq": Index::Opened.text(&c.id).get::<i64>(db)?,
        "behind": latest.as_ref().is_some_and(|v| Some(v.base.as_str()) != main),
        "latest": latest_json, "first_base": c.first_base,
        "latest_landed": summary.latest_landed, "version_count": version_count,
        "conflict_count": crate::conflict::current_count(db, &c.id)?,
        "landing_count": summary.count,
        "last_landing": summary.last.map(|(version,head,main_commit)| json!({"version":version,"head":head,"main_commit":main_commit})).unwrap_or(Value::Null),
    });
    if with.versions {
        out["versions"] = json!(Index::ByChange.text(&c.id).values::<String>(db, false, usize::MAX)?.into_iter().map(|sha| Index::Version.text(&sha).required::<crate::store::native::Version>(db).map(|v| json!({"commit":v.commit,"change":v.change,"seq":v.seq,"tree":v.tree,"base":v.base,"name":v.who.name,"who":v.who.to_json(),"title":v.title,"labels":parsed(v.labels),"created":v.created,"head":v.head}))).collect::<Result<Vec<_>>>()?);
    } else {
        out["versions"] = Value::Null;
    }
    if with.conflicts {
        out["conflicts"] = json!(crate::publish::query::conflicts_of(db, &c.id)?);
    } else {
        out["conflicts"] = Value::Null;
    }
    if with.landings {
        let rows = crate::store::landings::batch_change_landings(db, &[c.id.as_str()])?;
        out["landings"] = json!(rows.get(&c.id).cloned().unwrap_or_default().into_iter().map(|(version, main_commit, reverted, name, email, machine, machine_id, agent, head)| json!({"version":version,"main_commit":main_commit,"live":reverted.is_none(),"reverted":reverted,"who":crate::names::opt_who((name,email,machine,machine_id,agent)).map(|w|w.to_json()),"head":head})).collect::<Vec<_>>());
    } else {
        out["landings"] = Value::Null;
    }
    if with.queue {
        let entry = crate::queue::last_entry(db, &c.id, &[])?;
        out["last_entry_state"] = entry
            .as_ref()
            .and_then(|e| e["state"].as_str())
            .map_or(Value::Null, |s| json!(s));
        out["queue"] = entry.unwrap_or(Value::Null);
    } else {
        out["queue"] = Value::Null;
        out["last_entry_state"] = Value::Null;
    }
    if with.dir {
        out["dir"] = crate::store::origin_json(
            c.machine,
            c.path,
            c.git_dir,
            c.dir_id,
            c.attached && c.closed.is_none(),
        );
    }
    Ok(out)
}
