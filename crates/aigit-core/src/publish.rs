//! Duty 1: record the versions of a change and what each is based on.
use crate::conflict;
use crate::error::{Error, Result, err};
use crate::queue;
use crate::store::{
    Store, column, event, failpoint, mark_stale, meta_get, now, one, parsed, rows, test_pause,
};
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use serde_json::{Map, Value, json};

/// Change ids are lowercase hex, so they are safe inside ref names.
pub fn check_id(id: &str) -> Result<()> {
    let hex = |b: u8| b.is_ascii_digit() || (b'a'..=b'f').contains(&b);
    if !(8..=64).contains(&id.len()) || !id.bytes().all(hex) {
        return err("invalid", format!("改动号不合法：{id}"));
    }
    Ok(())
}

pub fn version_json(db: &Connection, sha: &str) -> Result<Option<Value>> {
    Ok(db
        .query_row(
            "SELECT commit_sha, change_id, seq, tree, base, name, email, title, labels, created, machine, machine_id, agent FROM versions WHERE commit_sha=?1",
            [sha],
            |r| {
                let name: String = r.get(5)?;
                let email: String = r.get(6)?;
                let who = crate::names::Who {
                    name: name.clone(),
                    email,
                    machine: r.get(10)?,
                    machine_id: r.get(11)?,
                    agent: r.get(12)?,
                };
                Ok(json!({
                    "commit": r.get::<_, String>(0)?, "change": r.get::<_, String>(1)?, "seq": r.get::<_, i64>(2)?,
                    "tree": r.get::<_, String>(3)?, "base": r.get::<_, String>(4)?, "name": name,
                    "who": who.to_json(),
                    "title": r.get::<_, String>(7)?, "labels": parsed(r.get(8)?), "created": r.get::<_, i64>(9)?,
                }))
            },
        )
        .optional()?)
}

pub fn change_json(db: &Connection, id: &str) -> Result<Option<Value>> {
    let found = db
        .query_row("SELECT id, title, name, state, created, closed, close_reason FROM changes WHERE id=?1", [id], |r| {
            Ok(json!({
                "id": r.get::<_, String>(0)?, "title": r.get::<_, String>(1)?, "name": r.get::<_, String>(2)?,
                "state": r.get::<_, String>(3)?, "created": r.get::<_, i64>(4)?,
                "closed": r.get::<_, Option<i64>>(5)?, "close_reason": r.get::<_, Option<String>>(6)?,
            }))
        })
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
    let pattern = format!("{}%", prefix.to_ascii_lowercase());
    let sql = "SELECT id FROM changes WHERE id LIKE ?1 LIMIT 2";
    let mut ids = column::<String>(db, sql, [pattern])?;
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
    let latest = conflict::latest(db, change)?;
    let version = match &latest {
        Some(l) => version_json(db, &l.version)?,
        None => None,
    };
    let sql = "SELECT COUNT(*) FROM versions WHERE change_id=?1";
    let count: Option<i64> = one(db, sql, [change])?;
    let sql = "SELECT l.version, l.main_commit, r.main_commit FROM landings l
         LEFT JOIN reverted r ON r.landing=l.main_commit WHERE l.change_id=?1 ORDER BY l.rowid";
    let mut landed = vec![];
    for (version, at, reverted) in rows::<(String, String, Option<String>)>(db, sql, [change])? {
        let who = crate::names::landing_who(db, &at)?.map(|w| w.to_json());
        landed.push(json!({"version": version, "main": at, "reverted": reverted, "who": who}));
    }
    Ok(json!({
        "change": change_json(db, change)?,
        "version": version,
        "versions": count,
        "main": main,
        "machine": machine,
        "merge_rules": merge_rules,
        "behind": latest.as_ref().is_some_and(|l| Some(&l.base) != main.as_ref()),
        "conflicts": conflict::of_change(db, change)?,
        "queue": queue::last_entry(db, change)?,
        "landed": landed,
    }))
}

/// Validated git-side facts for `publish`, prepared outside any SQLite write lock.
pub(crate) struct PreparedPublish {
    pub change: String,
    pub commit: String,
    pub base: String,
    pub tree: String,
    pub author_name: String,
    pub author_email: String,
    pub subject: String,
    pub who: crate::names::Who,
    pub labels: Map<String, Value>,
    pub previous: Option<String>,
    pub title: Option<String>,
    pub dir: Option<Value>,
    pub machine: String,
    pub merge_rules: String,
}

/// Phase 1 of `publish`: validate commit/trailers, reconcile main, and write
/// the content-addressed version ref — all outside SQLite's write lock.
pub(crate) fn prepare_publish(
    store: &Store,
    change: &str,
    commit: &str,
    previous: Option<&str>,
    title: Option<&str>,
    dir: Option<&Value>,
) -> Result<PreparedPublish> {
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
    let changed = store.changed(&store.git.tree_of(&base)?, &info.tree)?;
    let links: Vec<String> = changed.into_iter().filter(|f| f.1).map(|f| f.0).collect();
    if !links.is_empty() {
        let text = "这个版本改了子模块（或内嵌仓库）的指向，aigit 现在不带这种改动。如果只是这个目录的子模块没跟上主干，运行 git submodule update 后再试；要改指向，用 git 提交之后把主干移到那个提交上（git update-ref refs/aigit/main <提交>）";
        return Err(Error::new("submodule", text).with(json!({"paths": links})));
    }
    if info.trailers("Aigit-Change").last().map(String::as_str) != Some(change) {
        return err(
            "invalid",
            "版本提交的说明里没有写明它属于这个改动（Aigit-Change）",
        );
    }
    let who = crate::names::from_commit_strict(&info.author, &info.message)?;
    let mut labels = Map::new();
    for label in info.trailers("Aigit-Label") {
        if let Some((k, v)) = label.split_once('=') {
            labels.insert(k.trim().to_string(), json!(v.trim()));
        }
    }
    // The ref first: a ref without a row is harmless, a row without a ref could lose its commit.
    let version_ref = format!("refs/aigit/v/{change}/{commit}");
    store.git.update_ref(&version_ref, &commit, None)?;
    let machine = store.machine_id()?;
    let merge_rules = store.merge_rules_fingerprint()?;
    Ok(PreparedPublish {
        change: change.to_string(),
        commit,
        base,
        tree: info.tree.clone(),
        author_name: info.author.name.clone(),
        author_email: info.author.email.clone(),
        subject: info.subject().to_string(),
        who,
        labels,
        previous: previous.map(str::to_string),
        title: title.map(str::to_string),
        dir: dir.cloned(),
        machine,
        merge_rules,
    })
}

/// Phase 2 of `publish`: pure-SQLite write transaction recording the version.
pub(crate) fn commit_publish(db: &Connection, p: &PreparedPublish) -> Result<bool> {
    let change = p.change.as_str();
    let sql = "SELECT change_id FROM versions WHERE commit_sha=?1";
    if let Some(owner) = one::<String>(db, sql, [&p.commit])? {
        if owner != change {
            return err("invalid", "这个提交已经是另一个改动的版本");
        }
        note_origin(db, change, p.dir.as_ref())?;
        return Ok(false);
    }
    let state: Option<String> = one(db, "SELECT state FROM changes WHERE id=?1", [change])?;
    let who_json = p.who.to_json();
    match state.as_deref() {
        None => {
            let shown_title = p.title.as_deref().unwrap_or(&p.subject);
            db.execute(
                "INSERT INTO changes(id, title, name, created) VALUES(?1, ?2, ?3, ?4)",
                params![change, shown_title, p.author_name, now()],
            )?;
            event(
                db,
                "opened",
                Some(change),
                json!({"title": shown_title, "name": p.author_name, "who": who_json}),
            )?;
        }
        Some("open") => {
            if let Some(t) = p.title.as_deref().filter(|t| !t.is_empty()) {
                db.execute("UPDATE changes SET title=?2 WHERE id=?1", [change, t])?;
            }
        }
        Some(_) => return err("closed", "这个改动已经关闭，不能再发布版本"),
    }
    let latest = conflict::latest(db, change)?;
    if let Some(expected) = p.previous.as_deref() {
        let actual = latest.as_ref().map(|l| l.version.as_str()).unwrap_or("");
        if actual != expected {
            return Err(
                Error::new("stale", "这个改动已经有了更新的版本，先接上它再发布")
                    .with(json!({"latest": actual})),
            );
        }
    }
    let seq = latest.map(|l| l.seq).unwrap_or(0) + 1;
    db.execute(
        "INSERT INTO versions(commit_sha, change_id, seq, tree, base, name, email, title, labels, created, machine, machine_id, agent)
         VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
        params![
            p.commit,
            change,
            seq,
            p.tree,
            p.base,
            p.author_name,
            p.author_email,
            p.subject,
            Value::Object(p.labels.clone()).to_string(),
            now(),
            p.who.machine,
            p.who.machine_id,
            p.who.agent,
        ],
    )?;
    note_origin(db, change, p.dir.as_ref())?;
    event(
        db,
        "version",
        Some(change),
        json!({"version": p.commit, "seq": seq, "base": p.base, "tree": p.tree, "who": who_json}),
    )?;
    mark_stale(db, change)?;
    Ok(true)
}

/// Phase 3 of `publish`: advisory conflict refresh outside SQLite's write lock.
/// Returns `true` when refresh succeeded and callers may re-read fresh conflicts.
pub(crate) fn after_publish(store: &Store, change: &str, added: bool) -> bool {
    if !added {
        return false;
    }
    failpoint("after_version");
    match conflict::refresh(store, Some(change)) {
        Ok(()) => true,
        Err(error) => {
            store.note_refresh_error(error);
            false
        }
    }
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
    let prep = prepare_publish(store, change, commit, previous, title, dir)?;
    let added = store.write(|db| commit_publish(db, &prep))?;
    after_publish(store, change, added);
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

/// Pure-SQLite close transaction; returns ids of canceled queue entries whose
/// candidate refs may need cleanup after commit.
pub(crate) fn commit_close(
    db: &Connection,
    change: &str,
    reason: &str,
    unless_queued: bool,
) -> Result<Vec<i64>> {
    let asked = "SELECT 1 FROM queue WHERE change_id=?1
                 AND state IN ('queued', 'asking', 'landing', 'waiting')
                 AND id NOT IN (SELECT entry FROM reverts)";
    if unless_queued && one::<i64>(db, asked, [change])?.is_some() {
        return Ok(vec![]);
    }
    let n = db.execute(
        "UPDATE changes SET state='closed', closed=?2, close_reason=?3 WHERE id=?1 AND state='open'",
        params![change, now(), reason],
    )?;
    if n == 0 {
        return Ok(vec![]);
    }
    let canceled = column::<i64>(
        db,
        "SELECT id FROM queue WHERE change_id=?1 AND state IN ('queued', 'asking', 'waiting')
         AND id NOT IN (SELECT entry FROM reverts)",
        [change],
    )?;
    db.execute(
        "UPDATE queue SET state='canceled', reason='closed', updated=?2
         WHERE change_id=?1 AND state IN ('queued', 'asking', 'waiting')
         AND id NOT IN (SELECT entry FROM reverts)",
        params![change, now()],
    )?;
    event(db, "closed", Some(change), json!({"reason": reason}))?;
    conflict::purge(db)?;
    Ok(canceled)
}

/// Close a change: nothing more will be published or landed for it.
/// Requests to take back what it landed stay: that is in main, whatever
/// becomes of the change. `unless_queued`: left open while a landing of it
/// is asked for, which is then left to what comes of it.
pub fn close(store: &Store, change: &str, reason: &str, unless_queued: bool) -> Result<Value> {
    let canceled = store.write(|db| commit_close(db, change, reason, unless_queued))?;
    for id in canceled {
        queue::delete_cand_ref(store, id);
    }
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
    type Change = (String, String, String, String, i64, i64, i64, i64);
    let mut found = vec![];
    let all = rows::<Change>(&store.db, &sql, [])?;
    for (id, title, name, state, created, versions, landed, conflicts) in all {
        let who = crate::names::change_who(&store.db, &id)?.map(|w| w.to_json());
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
    let db = &store.db;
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
        let version = match conflict::latest(db, &change)? {
            Some(l) => version_json(db, &l.version)?,
            None => None,
        };
        let count: Option<i64> = one(
            db,
            "SELECT COUNT(*) FROM versions WHERE change_id=?1",
            [&change],
        )?;
        let dir = one(db, "SELECT dir FROM origins WHERE change_id=?1", [&change])?;
        items.push(json!({
            "id": id, "ok": true,
            "change": change_json(db, &change)?,
            "version": version,
            "versions": count,
            "dir": dir.map(parsed).unwrap_or(Value::Null),
        }));
    }
    Ok(json!({"changes": items}))
}

/// One change with all its versions.
pub fn show(store: &Store, id: &str) -> Result<Value> {
    let change = resolve(&store.db, id)?;
    let sql = "SELECT commit_sha FROM versions WHERE change_id=?1 ORDER BY seq";
    let mut versions = vec![];
    for sha in column::<String>(&store.db, sql, [&change])? {
        versions.extend(version_json(&store.db, &sha)?);
    }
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

/// The sequence number of the newest event; 0 when there is none. Before it
/// is told to anyone outside, see that it is on the disk (`Store::durable_to`).
pub fn last_event(store: &Store) -> Result<i64> {
    let newest = "SELECT COALESCE(MAX(seq), 0) FROM events";
    Ok(store.db.query_row(newest, [], |r| r.get(0))?)
}

/// Events after `since`, in order. With `change`: that change's events plus
/// the ones that concern everybody (main advancing). `exclude`: event kinds to
/// omit in SQL before `limit` (advancing `next` past trailing excluded rows
/// when fewer than `limit` rows match). On the disk before they are handed out
/// (`Store::durable_to`). `on_disk`: only those already on the disk, and
/// nothing is waited for; the rest come with a later read.
pub fn events(
    store: &Store,
    since: i64,
    change: Option<&str>,
    limit: i64,
    on_disk: bool,
    exclude: &[&str],
) -> Result<Value> {
    let capped = limit.clamp(1, 100_000);
    type Event = (i64, i64, String, Option<String>, String);
    // Keep both queries (and `durable_events`) on a single WAL read snapshot so
    // concurrent writes cannot push `MAX(seq)` past events query 1 did not see.
    let (found, max_seq) = {
        let tx = store
            .db
            .is_autocommit()
            .then(|| Transaction::new_unchecked(&store.db, TransactionBehavior::Deferred))
            .transpose()?;
        let db: &Connection = tx.as_deref().unwrap_or(&store.db);
        let upto = match on_disk {
            true => store.durable_events()?,
            false => i64::MAX,
        };
        let found: Vec<Event> = if exclude.is_empty() {
            let sql = "SELECT seq, time, kind, change_id, data FROM events
                 WHERE seq>?1 AND seq<=?4 AND (?2 IS NULL OR change_id=?2 OR change_id IS NULL)
                 ORDER BY seq LIMIT ?3";
            rows::<Event>(db, sql, params![since, change, capped, upto])?
        } else {
            let marks: Vec<&str> = (0..exclude.len()).map(|_| "?").collect();
            let sql = format!(
                "SELECT seq, time, kind, change_id, data FROM events
                 WHERE seq>? AND seq<=? AND (? IS NULL OR change_id=? OR change_id IS NULL)
                   AND kind NOT IN ({})
                 ORDER BY seq LIMIT ?",
                marks.join(", ")
            );
            let mut vals: Vec<rusqlite::types::Value> = Vec::with_capacity(5 + exclude.len());
            vals.push(since.into());
            vals.push(upto.into());
            let ch_val: rusqlite::types::Value = change.map(str::to_string).into();
            vals.push(ch_val.clone());
            vals.push(ch_val);
            for &kind in exclude {
                vals.push(kind.to_string().into());
            }
            vals.push(capped.into());
            let mut stmt = db.prepare(&sql)?;
            let iter = stmt.query_map(rusqlite::params_from_iter(vals), |r| Event::try_from(r))?;
            iter.collect::<rusqlite::Result<_>>()?
        };
        let max_seq = if !exclude.is_empty() && (found.len() as i64) < capped {
            test_pause("events_exclude_after_select");
            Some(db.query_row(
                "SELECT COALESCE(MAX(seq), ?1) FROM events WHERE seq>?1 AND seq<=?2",
                params![since, upto],
                |r| r.get::<_, i64>(0),
            )?)
        } else {
            None
        };
        if let Some(tx) = tx {
            tx.commit()?;
        }
        (found, max_seq)
    };
    let mut list = Vec::with_capacity(found.len());
    for (seq, time, kind, change, data) in found {
        let data = parsed(data);
        list.push(json!({"seq": seq, "time": time, "kind": kind, "change": change, "data": data}));
    }
    let mut next = list.last().and_then(|e| e["seq"].as_i64()).unwrap_or(since);
    if let Some(max_seq) = max_seq {
        next = next.max(max_seq);
    }
    if next > since && !on_disk {
        store.durable_to(next)?;
    }
    Ok(json!({"events": list, "next": next}))
}
