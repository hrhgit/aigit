//! Duty 1: record the versions of a change and what each is based on.
use crate::conflict;
use crate::error::{Error, Result, err};
use crate::queue;
use crate::store::{Store, event, failpoint, mark_stale, now};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Map, Value, json};

/// Change ids are lowercase hex, so they are safe inside ref names.
pub fn check_id(id: &str) -> Result<()> {
    let ok = (8..=64).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b));
    if ok {
        Ok(())
    } else {
        err("invalid", format!("改动号不合法：{id}"))
    }
}

fn parse(text: String) -> Value {
    serde_json::from_str(&text).unwrap_or(Value::Null)
}

pub fn version_json(db: &Connection, sha: &str) -> Result<Option<Value>> {
    Ok(db
        .query_row(
            "SELECT commit_sha, change_id, seq, tree, base, name, title, labels, created FROM versions WHERE commit_sha=?1",
            [sha],
            |r| {
                Ok(json!({
                    "commit": r.get::<_, String>(0)?, "change": r.get::<_, String>(1)?, "seq": r.get::<_, i64>(2)?,
                    "tree": r.get::<_, String>(3)?, "base": r.get::<_, String>(4)?, "name": r.get::<_, String>(5)?,
                    "title": r.get::<_, String>(6)?, "labels": parse(r.get(7)?), "created": r.get::<_, i64>(8)?,
                }))
            },
        )
        .optional()?)
}

pub fn change_json(db: &Connection, id: &str) -> Result<Option<Value>> {
    Ok(db
        .query_row("SELECT id, title, name, state, created, closed, close_reason FROM changes WHERE id=?1", [id], |r| {
            Ok(json!({
                "id": r.get::<_, String>(0)?, "title": r.get::<_, String>(1)?, "name": r.get::<_, String>(2)?,
                "state": r.get::<_, String>(3)?, "created": r.get::<_, i64>(4)?,
                "closed": r.get::<_, Option<i64>>(5)?, "close_reason": r.get::<_, Option<String>>(6)?,
            }))
        })
        .optional()?)
}

/// Find a change by its id or a unique prefix of it.
pub fn resolve(db: &Connection, prefix: &str) -> Result<String> {
    if prefix.is_empty() || !prefix.bytes().all(|b| b.is_ascii_hexdigit()) {
        return err("invalid", format!("改动号不合法：{prefix}"));
    }
    let pattern = format!("{}%", prefix.to_ascii_lowercase());
    let mut stmt = db.prepare("SELECT id FROM changes WHERE id LIKE ?1 LIMIT 2")?;
    let ids: Vec<String> = stmt
        .query_map([pattern], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    match ids.len() {
        1 => Ok(ids.into_iter().next().unwrap()),
        0 => err("not_found", format!("没有改动 {prefix}")),
        _ => err("ambiguous", format!("{prefix} 对应不止一个改动，多写几位")),
    }
}

/// Everything a work directory wants to know about its change.
pub fn status(store: &Store, change: &str) -> Result<Value> {
    let db = &store.db;
    let main = store.meta("last_main")?;
    let latest = conflict::latest(db, change)?;
    let version = match &latest {
        Some(l) => version_json(db, &l.version)?,
        None => None,
    };
    let count: i64 = db.query_row(
        "SELECT COUNT(*) FROM versions WHERE change_id=?1",
        [change],
        |r| r.get(0),
    )?;
    let mut stmt = db.prepare(
        "SELECT l.version, l.main_commit, r.main_commit FROM landings l
         LEFT JOIN reverted r ON r.landing=l.main_commit WHERE l.change_id=?1 ORDER BY l.rowid",
    )?;
    let landed: Vec<Value> = stmt
        .query_map([change], |r| {
            Ok(json!({
                "version": r.get::<_, String>(0)?, "main": r.get::<_, String>(1)?,
                "reverted": r.get::<_, Option<String>>(2)?,
            }))
        })?
        .collect::<rusqlite::Result<_>>()?;
    Ok(json!({
        "change": change_json(db, change)?,
        "version": version,
        "versions": count,
        "main": main,
        "behind": latest.as_ref().is_some_and(|l| Some(&l.base) != main.as_ref()),
        "conflicts": conflict::of_change(db, change)?,
        "queue": queue::last_entry(db, change)?,
        "landed": landed,
    }))
}

/// Record `commit` as the next version of `change`.
///
/// The commit must have exactly one parent, the base, and the base must be
/// in the history of main. With `previous`, the change's newest version must
/// be exactly that one (an empty string means: no version yet). Publishing
/// the same commit again returns the first answer.
pub fn publish(
    store: &Store,
    change: &str,
    commit: &str,
    previous: Option<&str>,
    title: Option<&str>,
    dir: Option<&Value>,
) -> Result<Value> {
    check_id(change)?;
    let main = store.reconcile()?;
    let info = store.git.commit_info(commit)?;
    let commit = store
        .git
        .rev(commit)?
        .ok_or_else(|| Error::new("not_found", format!("找不到提交 {commit}")))?;
    if info.parents.len() != 1 {
        return err("invalid", "版本提交必须恰好有一个父提交，也就是它的基线");
    }
    let base = info.parents[0].clone();
    if !store.git.is_ancestor(&base, &main)? {
        return err("invalid", "版本的基线不在主干的历史上")
            .map_err(|e| e.with(json!({"base": base, "main": main})));
    }
    // Submodule pointers are not carried: a version may not add, move or drop one.
    let links: Vec<String> = store
        .changed(&store.git.tree_of(&base)?, &info.tree)?
        .into_iter()
        .filter_map(|(path, link)| link.then_some(path))
        .collect();
    if !links.is_empty() {
        let e = Error::new(
            "submodule",
            "这个版本改了子模块（或内嵌仓库）的指向，aigit 现在不带这种改动。如果只是这个目录的子模块没跟上主干，运行 git submodule update 后再试；要改指向，用 git 提交之后把主干移到那个提交上（git update-ref refs/aigit/main <提交>）",
        );
        return Err(e.with(json!({"paths": links})));
    }
    if info.trailers("Aigit-Change").last().map(String::as_str) != Some(change) {
        return err(
            "invalid",
            "版本提交的说明里没有写明它属于这个改动（Aigit-Change）",
        );
    }
    let mut labels = Map::new();
    for label in info.trailers("Aigit-Label") {
        if let Some((k, v)) = label.split_once('=') {
            labels.insert(k.trim().to_string(), json!(v.trim()));
        }
    }
    // The ref first: a ref without a row is harmless, a row without a ref could lose its commit.
    store
        .git
        .update_ref(&format!("refs/aigit/v/{change}/{commit}"), &commit, None)?;
    let subject = info.subject().to_string();
    let added = store.write(|db| {
        if let Some(owner) =
            db.query_row("SELECT change_id FROM versions WHERE commit_sha=?1", [&commit], |r| r.get::<_, String>(0)).optional()?
        {
            if owner != change {
                return err("invalid", "这个提交已经是另一个改动的版本");
            }
            note_origin(db, change, dir)?;
            return Ok(false);
        }
        let state: Option<String> = db.query_row("SELECT state FROM changes WHERE id=?1", [change], |r| r.get(0)).optional()?;
        match state.as_deref() {
            None => {
                db.execute(
                    "INSERT INTO changes(id, title, name, created) VALUES(?1, ?2, ?3, ?4)",
                    params![change, title.unwrap_or(&subject), info.author.name, now()],
                )?;
                event(db, "opened", Some(change), json!({"title": title.unwrap_or(&subject), "name": info.author.name}))?;
            }
            Some("open") => {
                if let Some(t) = title.filter(|t| !t.is_empty()) {
                    db.execute("UPDATE changes SET title=?2 WHERE id=?1", [change, t])?;
                }
            }
            Some(_) => return err("closed", "这个改动已经关闭，不能再发布版本"),
        }
        let latest = conflict::latest(db, change)?;
        if let Some(expected) = previous {
            let actual = latest.as_ref().map(|l| l.version.as_str()).unwrap_or("");
            if actual != expected {
                return Err(Error::new("stale", "这个改动已经有了更新的版本，先接上它再发布").with(json!({"latest": actual})));
            }
        }
        let seq = latest.map(|l| l.seq).unwrap_or(0) + 1;
        db.execute(
            "INSERT INTO versions(commit_sha, change_id, seq, tree, base, name, email, title, labels, created)
             VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
            params![commit, change, seq, info.tree, base, info.author.name, info.author.email, subject,
                Value::Object(labels.clone()).to_string(), now()],
        )?;
        note_origin(db, change, dir)?;
        event(db, "version", Some(change), json!({"version": commit, "seq": seq, "base": base, "tree": info.tree}))?;
        mark_stale(db, change)?;
        Ok(true)
    })?;
    if added {
        failpoint("after_version");
        conflict::refresh(store, Some(change))?;
    }
    let mut out = status(store, change)?;
    out["added"] = json!(added);
    Ok(out)
}

/// Where `change` was last published from, as the publisher said (`dir`
/// of `publish`). Kept after the change is closed: whoever finds a
/// landing of it later still finds where it was worked on.
fn note_origin(db: &Connection, change: &str, dir: Option<&Value>) -> Result<()> {
    if let Some(dir) = dir {
        db.execute(
            "INSERT INTO origins(change_id, dir, time) VALUES(?1, ?2, ?3)
             ON CONFLICT(change_id) DO UPDATE SET dir=excluded.dir, time=excluded.time",
            params![change, dir.to_string(), now()],
        )?;
    }
    Ok(())
}

/// Close a change: nothing more will be published or landed for it.
/// Requests to take back what it landed stay: that is in main, whatever
/// becomes of the change. `unless_queued`: left open while a landing of it
/// is asked for, which is then left to what comes of it.
pub fn close(store: &Store, change: &str, reason: &str, unless_queued: bool) -> Result<Value> {
    store.write(|db| {
        if unless_queued {
            let asked: bool = db.query_row(
                "SELECT EXISTS(SELECT 1 FROM queue WHERE change_id=?1
                 AND state IN ('queued', 'asking', 'landing', 'waiting')
                 AND id NOT IN (SELECT entry FROM reverts))",
                [change],
                |r| r.get(0),
            )?;
            if asked {
                return Ok(());
            }
        }
        let n = db.execute(
            "UPDATE changes SET state='closed', closed=?2, close_reason=?3 WHERE id=?1 AND state='open'",
            params![change, now(), reason],
        )?;
        if n > 0 {
            db.execute(
                "UPDATE queue SET state='canceled', reason='closed', updated=?2
                 WHERE change_id=?1 AND state IN ('queued', 'asking', 'waiting')
                 AND id NOT IN (SELECT entry FROM reverts)",
                params![change, now()],
            )?;
            event(db, "closed", Some(change), json!({"reason": reason}))?;
            conflict::purge(db)?;
        }
        Ok(())
    })?;
    status(store, change)
}

pub fn changes(store: &Store, all: bool) -> Result<Value> {
    let filter = if all { "" } else { "WHERE c.state='open'" };
    let sql = format!(
        "SELECT c.id, c.title, c.name, c.state, c.created,
                (SELECT COUNT(*) FROM versions v WHERE v.change_id=c.id),
                (SELECT COUNT(*) FROM landings l WHERE l.change_id=c.id
                   AND l.main_commit NOT IN (SELECT landing FROM reverted)),
                (SELECT COUNT(*) FROM conflicts x WHERE x.a=c.id OR x.b=c.id)
         FROM changes c {filter} ORDER BY c.created, c.id"
    );
    let mut stmt = store.db.prepare(&sql)?;
    let rows: Vec<Value> = stmt
        .query_map([], |r| {
            Ok(json!({
                "id": r.get::<_, String>(0)?, "title": r.get::<_, String>(1)?, "name": r.get::<_, String>(2)?,
                "state": r.get::<_, String>(3)?, "created": r.get::<_, i64>(4)?, "versions": r.get::<_, i64>(5)?,
                "landed": r.get::<_, i64>(6)?, "conflicts": r.get::<_, i64>(7)?,
            }))
        })?
        .collect::<rusqlite::Result<_>>()?;
    Ok(json!({"changes": rows}))
}

/// One change with all its versions.
pub fn show(store: &Store, id: &str) -> Result<Value> {
    let change = resolve(&store.db, id)?;
    let mut stmt = store
        .db
        .prepare("SELECT commit_sha FROM versions WHERE change_id=?1 ORDER BY seq")?;
    let shas: Vec<String> = stmt
        .query_map([&change], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    let mut versions = vec![];
    for sha in shas {
        versions.extend(version_json(&store.db, &sha)?);
    }
    let dir: Option<String> = store
        .db
        .query_row(
            "SELECT dir FROM origins WHERE change_id=?1",
            [&change],
            |r| r.get(0),
        )
        .optional()?;
    let mut out = status(store, &change)?;
    out["all_versions"] = json!(versions);
    out["dir"] = dir.map(parse).unwrap_or(Value::Null);
    Ok(out)
}

/// The sequence number of the newest event; 0 when there is none. Before it
/// is told to anyone outside, see that it is on the disk (`Store::durable_to`).
pub fn last_event(store: &Store) -> Result<i64> {
    let newest = "SELECT COALESCE(MAX(seq), 0) FROM events";
    Ok(store.db.query_row(newest, [], |r| r.get(0))?)
}

/// Events after `since`, in order. With `change`: that change's events plus
/// the ones that concern everybody (main advancing). On the disk before they
/// are handed out (`Store::durable_to`).
pub fn events(store: &Store, since: i64, change: Option<&str>, limit: i64) -> Result<Value> {
    let mut stmt = store.db.prepare(
        "SELECT seq, time, kind, change_id, data FROM events
         WHERE seq>?1 AND (?2 IS NULL OR change_id=?2 OR change_id IS NULL) ORDER BY seq LIMIT ?3",
    )?;
    let rows: Vec<Value> = stmt
        .query_map(params![since, change, limit.clamp(1, 100_000)], |r| {
            Ok(json!({
                "seq": r.get::<_, i64>(0)?, "time": r.get::<_, i64>(1)?, "kind": r.get::<_, String>(2)?,
                "change": r.get::<_, Option<String>>(3)?, "data": parse(r.get(4)?),
            }))
        })?
        .collect::<rusqlite::Result<_>>()?;
    let next = rows.last().and_then(|e| e["seq"].as_i64()).unwrap_or(since);
    if !rows.is_empty() {
        store.durable_to(next)?;
    }
    Ok(json!({"events": rows, "next": next}))
}
