//! Read queries over changes, versions, landings, and batches.
use crate::conflict;
use crate::error::{Result, err};
use crate::names::{Who, opt_who, who_or_name};
use crate::queue;
use crate::store::{Store, column, meta_get, one, parsed, rows};
use rusqlite::{Connection, OptionalExtension, Row, Transaction, TransactionBehavior};
use serde_json::{Value, json};

const VERSION_COLS: &str = "commit_sha, change_id, seq, tree, base, name, email, title, labels, created, machine, machine_id, agent";

struct VersionRow {
    json: Value,
    base: String,
    who: Value,
}

fn version_from_row(r: &Row<'_>, off: usize) -> rusqlite::Result<VersionRow> {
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
    });
    Ok(VersionRow { json, base, who })
}

fn change_from_row(r: &Row<'_>, who: Value) -> rusqlite::Result<Value> {
    Ok(json!({
        "id": r.get::<_, String>(0)?, "title": r.get::<_, String>(1)?, "name": r.get::<_, String>(2)?,
        "state": r.get::<_, String>(3)?, "created": r.get::<_, i64>(4)?,
        "closed": r.get::<_, Option<i64>>(5)?, "close_reason": r.get::<_, Option<String>>(6)?,
        "who": who,
    }))
}

pub fn version_json(db: &Connection, sha: &str) -> Result<Option<Value>> {
    let sql = format!("SELECT {VERSION_COLS} FROM versions WHERE commit_sha=?1");
    Ok(db
        .prepare_cached(&sql)?
        .query_row([sha], |r| Ok(version_from_row(r, 0)?.json))
        .optional()?)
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
            let name: String = r.get(2)?;
            let who = match latest_who {
                Some(w) => w.clone(),
                None => Who {
                    name,
                    ..Who::default()
                }
                .to_json(),
            };
            change_from_row(r, who)
        })
        .optional()?)
}

pub fn change_json(db: &Connection, id: &str) -> Result<Option<Value>> {
    let sql =
        "SELECT id, title, name, state, created, closed, close_reason FROM changes WHERE id=?1";
    let found = db
        .prepare_cached(sql)?
        .query_row([id], |r| change_from_row(r, Value::Null))
        .optional()?;
    let Some(mut value) = found else {
        return Ok(None);
    };
    value["who"] = crate::names::change_who(db, id)?
        .map(|w| w.to_json())
        .unwrap_or(Value::Null);
    Ok(Some(value))
}

/// Find a change by its id or a unique prefix of it.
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
    let sql = "SELECT id FROM changes WHERE id>=?1 AND id<?2 LIMIT 2";
    let mut ids = column::<String>(db, sql, [lower, upper])?;
    match ids.len() {
        1 => Ok(ids.remove(0)),
        0 => err("not_found", format!("没有改动 {prefix}")),
        _ => err("ambiguous", format!("{prefix} 对应不止一个改动，多写几位")),
    }
}

/// Everything a work directory wants to know about its change.
pub fn status(store: &Store, change: &str) -> Result<Value> {
    let machine = store.machine_id()?;
    let merge_rules = store.merge_rules_fingerprint()?;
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
    // Transitional compat: the `LEFT JOIN versions` / `COALESCE` fallback handles
    // pre-2026-12-08 `landings` rows without `name..agent`. Remove with `migrate.rs`
    // when `FORMAT` (`store.rs`) is next raised.
    let sql = "SELECT l.version, l.main_commit, r.main_commit,
                      COALESCE(l.name, v.name), COALESCE(l.email, v.email),
                      COALESCE(l.machine, v.machine), COALESCE(l.machine_id, v.machine_id),
                      COALESCE(l.agent, v.agent)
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
    );
    let mut landed = vec![];
    for (version, at, reverted, name, email, mach, mid, agent) in
        rows::<LandedRow>(db, sql, [change])?
    {
        let who = opt_who((name, email, mach, mid, agent)).map(|w| w.to_json());
        landed.push(json!({"version": version, "main": at, "reverted": reverted, "who": who}));
    }
    let change_val = change_json_with_who(db, change, latest.as_ref().map(|v| &v.who))?;
    let behind = latest
        .as_ref()
        .is_some_and(|l| Some(&l.base) != main.as_ref());
    Ok(json!({
        "change": change_val,
        "version": latest.map(|v| v.json),
        "versions": count,
        "main": main,
        "machine": machine,
        "merge_rules": merge_rules,
        "behind": behind,
        "conflicts": conflict::of_change(db, change)?,
        "queue": queue::last_entry(db, change)?,
        "landed": landed,
    }))
}

pub fn changes(store: &Store, all: bool) -> Result<Value> {
    let filter = if all { "" } else { "WHERE c.state='open'" };
    let sql = format!(
        "SELECT c.id, c.title, c.name, c.state, c.created,
                (SELECT COUNT(*) FROM versions v WHERE v.change_id=c.id),
                (SELECT COUNT(*) FROM landings l WHERE l.change_id=c.id
                   AND l.main_commit NOT IN (SELECT landing FROM reverted)),
                (SELECT COUNT(*) FROM conflicts x WHERE x.a=c.id)
                  + (SELECT COUNT(*) FROM conflicts x WHERE x.b=c.id),
                lv.name, lv.email, lv.machine, lv.machine_id, lv.agent
         FROM changes c
         LEFT JOIN versions lv ON lv.change_id=c.id
           AND lv.seq=(SELECT MAX(seq) FROM versions WHERE change_id=c.id)
         {filter} ORDER BY c.created, c.id"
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
    );
    let mut found = vec![];
    for (id, title, name, state, created, versions, landed, conflicts, vn, ve, vm, vmid, va) in
        rows::<Change>(&store.db, &sql, [])?
    {
        let who = who_or_name((vn, ve, vm, vmid, va), &name).to_json();
        found.push(json!({
            "id": id, "title": title, "name": name, "who": who, "state": state, "created": created,
            "versions": versions, "landed": landed, "conflicts": conflicts,
        }));
    }
    Ok(json!({"changes": found}))
}

/// The most ids one `latest` request takes.
pub const LATEST_MAX: usize = 1000;

/// The newest version of each of a batch of changes, in the order asked,
/// like `git cat-file --batch`: one item per id, and an id that names no
/// change is said so in its own item (`ok` false, `error`, `message`)
/// without failing the others. An item that is found has what `show` has
/// of it but the history: `change`, `version` (the newest), `versions` (how
/// many) and `dir`. The whole request fails only when it is not a list of
/// ids, or is longer than `LATEST_MAX`.
pub fn latest(store: &Store, ids: Option<&Value>) -> Result<Value> {
    let Some(ids) = ids.and_then(Value::as_array) else {
        return err("usage", "请求要写 ids：改动号的列表");
    };
    if ids.len() > LATEST_MAX {
        let text = format!("一次最多问 {LATEST_MAX} 个改动，这次是 {} 个", ids.len());
        return err("usage", text);
    }
    let tx = store
        .db
        .is_autocommit()
        .then(|| Transaction::new_unchecked(&store.db, TransactionBehavior::Deferred))
        .transpose()?;
    let db: &Connection = tx.as_deref().unwrap_or(&store.db);
    let item_sql = "SELECT c.id, c.title, c.name, c.state, c.created, c.closed, c.close_reason,
                           o.dir, (SELECT COUNT(*) FROM versions WHERE change_id=c.id),
                           v.commit_sha, v.change_id, v.seq, v.tree, v.base, v.name, v.email,
                           v.title, v.labels, v.created, v.machine, v.machine_id, v.agent
                    FROM changes c
                    LEFT JOIN origins o ON o.change_id=c.id
                    LEFT JOIN versions v ON v.change_id=c.id
                      AND v.seq=(SELECT MAX(seq) FROM versions WHERE change_id=c.id)
                    WHERE c.id=?1";
    let mut stmt = db.prepare_cached(item_sql)?;
    let mut items = Vec::with_capacity(ids.len());
    for id in ids {
        let found = match id.as_str() {
            Some(text) => resolve(db, text),
            None => err("usage", "ids 里要写字符串"),
        };
        let change = match found {
            Ok(change) => change,
            Err(e) => {
                let item = json!({"id": id, "ok": false, "error": e.code, "message": e.message});
                items.push(item);
                continue;
            }
        };
        let item = stmt
            .query_row([&change], |r| {
                let dir: Option<String> = r.get(7)?;
                let count: i64 = r.get(8)?;
                let has_version = r.get::<_, Option<String>>(9)?.is_some();
                let ver = if has_version {
                    Some(version_from_row(r, 9)?)
                } else {
                    None
                };
                let name: String = r.get(2)?;
                let who = match &ver {
                    Some(v) => v.who.clone(),
                    None => Who {
                        name,
                        ..Who::default()
                    }
                    .to_json(),
                };
                let change_val = change_from_row(r, who)?;
                Ok(json!({
                    "id": id, "ok": true,
                    "change": change_val,
                    "version": ver.map(|v| v.json),
                    "versions": count,
                    "dir": dir.map(parsed).unwrap_or(Value::Null),
                }))
            })
            .optional()?;
        items.push(item.unwrap_or_else(|| {
            json!({
                "id": id, "ok": true, "change": Value::Null,
                "version": Value::Null, "versions": 0, "dir": Value::Null,
            })
        }));
    }
    drop(stmt);
    if let Some(tx) = tx {
        tx.commit()?;
    }
    Ok(json!({"changes": items}))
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
    let dir = one(
        &store.db,
        "SELECT dir FROM origins WHERE change_id=?1",
        [&change],
    )?;
    let mut out = status(store, &change)?;
    out["all_versions"] = json!(versions);
    out["dir"] = dir.map(parsed).unwrap_or(Value::Null);
    Ok(out)
}
