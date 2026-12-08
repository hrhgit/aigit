//! Duty 1: record the versions of a change and what each is based on.
mod latest;
mod query;
pub use latest::{LATEST_MAX, LatestAsk, latest};
pub(crate) use query::status_in;
pub use query::{change_json, changes, conflicts_of, resolve, show, status, version_json};

use crate::conflict;
use crate::error::{Error, Result, err};
use crate::queue;
use crate::store::{
    Store, column, event, failpoint, mark_stale, now, one, parsed, rows, test_pause,
};
use rusqlite::{Connection, Transaction, TransactionBehavior, params};
use serde_json::{Map, Value, json};

/// Change ids are lowercase hex, so they are safe inside ref names.
pub fn check_id(id: &str) -> Result<()> {
    let hex = |b: u8| b.is_ascii_digit() || (b'a'..=b'f').contains(&b);
    if !(8..=64).contains(&id.len()) || !id.bytes().all(hex) {
        return err("invalid", format!("改动号不合法：{id}"));
    }
    Ok(())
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
    let merge_rules = store.merge_rules_synced()?;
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
    // A commit on main that named this version before it was here lands it now.
    crate::landing::settle(db, change, &p.commit)?;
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

/// Replay recovery for `request_id`-deduplicated `publish` (#15): if the
/// original request crashed after Phase 2 committed `requests.response` (with
/// pre-refresh `conflicts: []`) and left `stale` pending, finish the conflict
/// refresh and backfill `conflicts` into both the returned and stored answer
/// while `commit` is still the open change's latest version.
pub(crate) fn after_replay(
    store: &Store,
    op: &str,
    req: &Value,
    request_id: &str,
    mut cached: Value,
) -> Result<Value> {
    if op != "publish" || cached.get("added").and_then(Value::as_bool) != Some(true) {
        return Ok(cached);
    }
    let Some(change) = req.get("change").and_then(Value::as_str) else {
        return Ok(cached);
    };
    let Some(commit) = cached
        .get("version")
        .and_then(|v| v.get("commit"))
        .and_then(Value::as_str)
        .map(str::to_string)
    else {
        return Ok(cached);
    };
    let stale_all = one::<i64>(
        &store.db,
        "SELECT 1 FROM stale WHERE change_id='' LIMIT 1",
        [],
    )?
    .is_some();
    let stale_me = !stale_all
        && one::<i64>(
            &store.db,
            "SELECT 1 FROM stale WHERE change_id=?1 LIMIT 1",
            [change],
        )?
        .is_some();
    if !stale_all && !stale_me {
        return Ok(cached);
    }
    let scope = (!stale_all).then_some(change);
    if let Err(error) = conflict::refresh(store, scope) {
        store.note_refresh_error(error);
        return Ok(cached);
    }
    let mut candidate = cached.clone();
    if store
        .write(|db| {
            let state = one::<String>(db, "SELECT state FROM changes WHERE id=?1", [change])?;
            let latest = conflict::latest(db, change)?;
            if state.as_deref() != Some("open") || !latest.is_some_and(|l| l.version == commit) {
                return Ok(false);
            }
            candidate["conflicts"] = json!(conflicts_of(db, change)?);
            db.execute(
                "UPDATE requests SET response=?2 WHERE id=?1",
                params![request_id, candidate.to_string()],
            )?;
            Ok(true)
        })
        .unwrap_or(false)
    {
        cached = candidate;
    }
    Ok(cached)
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
    let asked = format!(
        "SELECT 1 FROM queue WHERE change_id=?1 AND state IN {}
         AND id NOT IN (SELECT entry FROM reverts)",
        queue::listed(queue::IN_LINE)
    );
    if unless_queued && one::<i64>(db, &asked, [change])?.is_some() {
        return Ok(vec![]);
    }
    let n = db.execute(
        "UPDATE changes SET state='closed', closed=?2, close_reason=?3 WHERE id=?1 AND state='open'",
        params![change, now(), reason],
    )?;
    if n == 0 {
        return Ok(vec![]);
    }
    let asked = column::<i64>(
        db,
        "SELECT id FROM queue WHERE change_id=?1 AND id NOT IN (SELECT entry FROM reverts)",
        [change],
    )?;
    let to = queue::To::Ended {
        state: "canceled",
        reason: "closed",
        detail: &Value::Null,
    };
    let canceled = queue::shift_all(db, &asked, queue::UNSTARTED, to)?;
    event(db, "closed", Some(change), json!({"reason": reason}))?;
    conflict::purge(db)?;
    Ok(canceled)
}

/// The sequence number of the newest event; 0 when there is none. Before it
/// is told to anyone outside, see that it is on the disk (`Store::durable_to`).
pub fn last_event(store: &Store) -> Result<i64> {
    let newest = "SELECT COALESCE(MAX(seq), 0) FROM events";
    Ok(store.db.query_row(newest, [], |r| r.get(0))?)
}

/// Which kinds of events a read wants: `only` these (all when empty), and
/// not the ones in `skip`. Both are applied in SQL before `limit`.
#[derive(Clone, Copy, Default)]
pub struct Kinds<'a> {
    pub only: &'a [&'a str],
    pub skip: &'a [&'a str],
}

impl Kinds<'_> {
    fn any(&self) -> bool {
        !self.only.is_empty() || !self.skip.is_empty()
    }
}

/// Events after `since`, in order. With `change`: that change's events plus
/// the ones that concern everybody (main advancing). `kinds`: event kinds to
/// keep or omit in SQL before `limit` (advancing `next` past trailing
/// filtered-out rows when fewer than `limit` rows match, so a reader that
/// wants few kinds is not handed the same window again). On the disk before
/// they are handed out (`Store::durable_to`). `on_disk`: only those already
/// on the disk, and nothing is waited for; the rest come with a later read.
pub fn events(
    store: &Store,
    since: i64,
    change: Option<&str>,
    limit: i64,
    on_disk: bool,
    kinds: Kinds<'_>,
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
        let found: Vec<Event> = if !kinds.any() {
            match change {
                Some(ch) => {
                    let sql = "SELECT seq, time, kind, change_id, data FROM events
                         WHERE seq>?1 AND seq<=?4 AND (change_id=?2 OR change_id IS NULL)
                         ORDER BY seq LIMIT ?3";
                    rows::<Event>(db, sql, params![since, ch, capped, upto])?
                }
                None => {
                    let sql = "SELECT seq, time, kind, change_id, data FROM events
                         WHERE seq>?1 AND seq<=?3
                         ORDER BY seq LIMIT ?2";
                    rows::<Event>(db, sql, params![since, capped, upto])?
                }
            }
        } else {
            let marks = |n: usize| vec!["?"; n].join(", ");
            let mut filter = String::new();
            if !kinds.only.is_empty() {
                filter.push_str(&format!(" AND kind IN ({})", marks(kinds.only.len())));
            }
            if !kinds.skip.is_empty() {
                filter.push_str(&format!(" AND kind NOT IN ({})", marks(kinds.skip.len())));
            }
            let ch_clause = if change.is_some() {
                " AND (change_id=? OR change_id IS NULL)"
            } else {
                ""
            };
            let sql = format!(
                "SELECT seq, time, kind, change_id, data FROM events
                 WHERE seq>? AND seq<=?{ch_clause}{filter}
                 ORDER BY seq LIMIT ?"
            );
            let mut vals: Vec<rusqlite::types::Value> =
                Vec::with_capacity(4 + kinds.only.len() + kinds.skip.len());
            vals.push(since.into());
            vals.push(upto.into());
            if let Some(ch) = change {
                vals.push(ch.to_string().into());
            }
            for &kind in kinds.only.iter().chain(kinds.skip) {
                vals.push(kind.to_string().into());
            }
            vals.push(capped.into());
            let mut stmt = db.prepare(&sql)?;
            let iter = stmt.query_map(rusqlite::params_from_iter(vals), |r| Event::try_from(r))?;
            iter.collect::<rusqlite::Result<_>>()?
        };
        let max_seq = if kinds.any() && (found.len() as i64) < capped {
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

/// Read visible events for one change after `since` without advancing a global
/// cursor or writing to the database. Used by read-only `aigit status` so it
/// never acquires a SQLite write lock or fsyncs when the directory has no
/// unflushed visible events; returns the newest returned `seq` when it still
/// lies above `events_durable` so the caller can flush it outside directory locks.
pub fn peek_events(
    store: &Store,
    since: i64,
    change: &str,
    limit: i64,
    skip: &[&str],
) -> Result<(Vec<Value>, Option<i64>)> {
    let capped = limit.clamp(1, 100_000);
    type Event = (i64, i64, String, Option<String>, String);
    let (found, durable) = {
        let tx = store
            .db
            .is_autocommit()
            .then(|| Transaction::new_unchecked(&store.db, TransactionBehavior::Deferred))
            .transpose()?;
        let db: &Connection = tx.as_deref().unwrap_or(&store.db);
        let durable = store.durable_events()?;
        let found: Vec<Event> = if skip.is_empty() {
            let sql = "SELECT seq, time, kind, change_id, data FROM events
                 WHERE seq>?1 AND (change_id=?2 OR change_id IS NULL)
                 ORDER BY seq LIMIT ?3";
            rows::<Event>(db, sql, params![since, change, capped])?
        } else {
            let marks = vec!["?"; skip.len()].join(", ");
            let sql = format!(
                "SELECT seq, time, kind, change_id, data FROM events
                 WHERE seq>? AND (change_id=? OR change_id IS NULL)
                   AND kind NOT IN ({marks})
                 ORDER BY seq LIMIT ?"
            );
            let mut vals: Vec<rusqlite::types::Value> = Vec::with_capacity(3 + skip.len());
            vals.push(since.into());
            vals.push(change.to_string().into());
            for &kind in skip {
                vals.push(kind.to_string().into());
            }
            vals.push(capped.into());
            let mut stmt = db.prepare(&sql)?;
            let iter = stmt.query_map(rusqlite::params_from_iter(vals), |r| Event::try_from(r))?;
            iter.collect::<rusqlite::Result<_>>()?
        };
        if let Some(tx) = tx {
            tx.commit()?;
        }
        (found, durable)
    };
    let mut list = Vec::with_capacity(found.len());
    for (seq, time, kind, change, data) in found {
        let data = parsed(data);
        list.push(json!({"seq": seq, "time": time, "kind": kind, "change": change, "data": data}));
    }
    let flush_to = list
        .last()
        .and_then(|e| e["seq"].as_i64())
        .filter(|&seq| seq > durable);
    Ok((list, flush_to))
}
