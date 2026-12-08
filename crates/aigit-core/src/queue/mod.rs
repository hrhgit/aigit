//! Duties 3 and 4: queue, ask the hook, land atomically.
//!
//! Entries are handled one at a time by a single runner (a file lock makes
//! sure of that). The CLI starts a short-lived runner when it finds work.
use crate::conflict::{self, Latest};
use crate::error::{Error, Result, err};
use crate::git::Merge;
use crate::hook;
use crate::message;
use crate::names::{self, Who};
use crate::overdue;
use crate::rollback;
use crate::store::{
    MAIN, Store, event, failpoint, now, one, parsed, row, rows, test_pause, try_take,
};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};

mod state;
pub(crate) use state::{IN_LINE, NOT_LANDED, To, UNSTARTED, WORKED_ON, listed, shift, shift_all};

/// Set for the pre-land hook, and so for whatever it starts. A command of
/// ours that waited there for the queue would wait for the runner, which
/// is waiting for the hook.
pub const IN_HOOK: &str = "AIGIT_HOOK";

/// The point before a landing, and where the plugins to ask at it are named.
pub const POINT: &str = "pre-land";
pub const KEY: &str = "aigit.preLand";

/// How often a candidate may be rebuilt because main moved under it.
const MAX_ATTEMPTS: i64 = 20;

pub fn entry_json(db: &Connection, id: i64) -> Result<Option<Value>> {
    Ok(db
        .query_row(
            "SELECT id, change_id, version, message, state, reason, detail, candidate, main_at, attempts, enqueued, updated,
                    (SELECT landing FROM reverts WHERE entry=queue.id),
                    (SELECT target FROM rollbacks WHERE entry=queue.id),
                    (SELECT upto FROM rollbacks WHERE entry=queue.id), COALESCE(files, 0)
             FROM queue WHERE id=?1",
            [id],
            |r| {
                let change: String = r.get(1)?;
                let change = (!change.is_empty()).then_some(change);
                Ok(json!({
                    "entry": r.get::<_, i64>(0)?, "change": change, "version": r.get::<_, String>(2)?,
                    "message": r.get::<_, String>(3)?, "state": r.get::<_, String>(4)?, "reason": r.get::<_, String>(5)?,
                    "detail": parsed(r.get(6)?), "candidate": r.get::<_, Option<String>>(7)?,
                    "main_at": r.get::<_, Option<String>>(8)?, "attempts": r.get::<_, i64>(9)?,
                    "enqueued": r.get::<_, i64>(10)?, "updated": r.get::<_, i64>(11)?,
                    "reverts": r.get::<_, Option<String>>(12)?,
                    "to": r.get::<_, Option<String>>(13)?, "upto": r.get::<_, Option<String>>(14)?,
                    "files": r.get::<_, i64>(15)?,
                }))
            },
        )
        .optional()?)
}

/// An entry asked about by its number.
pub fn entry(store: &Store, id: i64) -> Result<Value> {
    let missing = || Error::new("not_found", format!("没有排队记录 {id}"));
    entry_json(&store.db, id)?.ok_or_else(missing)
}

/// The most recent queue entry of a change, in whatever state.
pub fn last_entry(db: &Connection, change: &str) -> Result<Option<Value>> {
    let sql = "SELECT MAX(id) FROM queue WHERE change_id=?1";
    match one::<Option<i64>>(db, sql, [change])?.flatten() {
        Some(id) => entry_json(db, id),
        None => Ok(None),
    }
}

/// Inside a write: a new entry at the end of the line. Its number is made
/// durable before anyone is told it (`Store::hand_out`, by whoever answers).
pub(crate) fn add(
    db: &Connection,
    change: &str,
    version: &str,
    message: &str,
    files: i64,
) -> Result<i64> {
    db.execute(
        "INSERT INTO queue(change_id, version, message, files, state, enqueued, updated) VALUES(?1, ?2, ?3, ?4, 'queued', ?5, ?5)",
        params![change, version, message, files, now()],
    )?;
    Ok(db.last_insert_rowid())
}

/// The title of a change; empty for one not known.
pub(crate) fn title(db: &Connection, change: &str) -> Result<String> {
    Ok(one(db, "SELECT title FROM changes WHERE id=?1", [change])?.unwrap_or_default())
}

/// Delete `refs/aigit/cand/<id>` if it exists (no git spawn when absent
/// under `gix`).
pub(crate) fn delete_cand_ref(store: &Store, id: i64) {
    let name = format!("refs/aigit/cand/{id}");
    if store.git.has_ref(&name).unwrap_or(true) {
        store.git.delete_ref(&name);
    }
}

/// Pure-SQLite write transaction for `enqueue`.
pub(crate) fn commit_enqueue(
    db: &Connection,
    change: &str,
    version: &str,
    message: &str,
    files: i64,
) -> Result<i64> {
    let owner: Option<String> = one(
        db,
        "SELECT change_id FROM versions WHERE commit_sha=?1",
        [version],
    )?;
    if owner.as_deref() != Some(change) {
        return err("not_found", "这个改动没有这个版本");
    }
    let state: Option<String> = one(db, "SELECT state FROM changes WHERE id=?1", [change])?;
    if state.as_deref() != Some("open") {
        return err("closed", "这个改动已经关闭");
    }
    let sql = format!(
        "SELECT id, version, state FROM queue WHERE change_id=?1 AND state IN {}
         AND id NOT IN (SELECT entry FROM reverts) ORDER BY id",
        listed(IN_LINE)
    );
    let active: Vec<(i64, String, String)> = rows(db, &sql, [change])?;
    if let Some((id, _, _)) = active.iter().find(|(_, v, _)| v == version) {
        return Ok(*id); // already asked for
    }
    if let Some((id, old, _)) = active
        .iter()
        .find(|(_, _, s)| matches!(s.as_str(), "queued" | "waiting"))
    {
        // Not started yet: keep the place in line, land the newer version
        // instead. It is the same request: how often it was asked about and
        // since when it is in line stay (`attempts`, `enqueued`, `alarmed`),
        // or asking again and again would start the count over each time.
        shift(db, *id, &["queued", "waiting"], To::Queued)?;
        db.execute(
            "UPDATE queue SET version=?2, message=?3, files=?4 WHERE id=?1",
            params![id, version, message, files],
        )?;
        event(
            db,
            "enqueued",
            Some(change),
            json!({"entry": id, "version": version, "replaces": old}),
        )?;
        return Ok(*id);
    }
    let id = add(db, change, version, message, files)?;
    event(
        db,
        "enqueued",
        Some(change),
        json!({"entry": id, "version": version}),
    )?;
    Ok(id)
}

/// Inside a write transaction: move entry `id` from `from` to `to`; when it
/// moved, say `kind` with `data` of its change. Returns whether it moved.
fn shift_in(
    db: &Connection,
    id: i64,
    from: &[&str],
    to: To,
    kind: &str,
    data: Value,
) -> Result<bool> {
    if shift(db, id, from, to)? {
        let change: Option<String> = one(db, "SELECT change_id FROM queue WHERE id=?1", [id])?;
        let change = change.as_deref().filter(|c| !c.is_empty());
        event(db, kind, change, data)?;
        return Ok(true);
    }
    Ok(false)
}

pub(crate) fn commit_cancel(db: &Connection, id: i64) -> Result<(Value, bool)> {
    let to = To::Ended {
        state: "canceled",
        reason: "canceled",
        detail: &Value::Null,
    };
    let moved = shift_in(db, id, UNSTARTED, to, "canceled", json!({"entry": id}))?;
    let out =
        entry_json(db, id)?.ok_or_else(|| Error::new("not_found", format!("没有排队记录 {id}")))?;
    Ok((out, moved))
}

pub(crate) fn commit_retry(db: &Connection, id: i64) -> Result<Value> {
    let data = json!({"entry": id, "retry": true});
    shift_in(db, id, &["waiting"], To::Queued, "enqueued", data)?;
    entry_json(db, id)?.ok_or_else(|| Error::new("not_found", format!("没有排队记录 {id}")))
}

/// Prepared facts for a single-landing `revert`, resolved outside SQLite's write lock.
pub(crate) struct PreparedRevert {
    pub landing: Option<String>,
    pub change: Option<String>,
    pub message: String,
    pub who_text: String,
}

pub(crate) fn prepare_revert(
    store: &Store,
    landing: Option<&str>,
    change: Option<&str>,
    message: &str,
    who: Option<Who>,
) -> Result<PreparedRevert> {
    store.reconcile()?;
    let initiator = match who {
        Some(w) => w,
        None => names::local_who(store, &store.git)?,
    };
    Ok(PreparedRevert {
        landing: landing.map(str::to_string),
        change: change.map(str::to_string),
        message: message.to_string(),
        who_text: initiator.to_json().to_string(),
    })
}

pub(crate) fn commit_revert(db: &Connection, p: &PreparedRevert) -> Result<i64> {
    let found: Option<(String, String, String)> = match (p.landing.as_deref(), p.change.as_deref())
    {
        (Some(landing), _) => row(
            db,
            "SELECT main_commit, change_id, version FROM landings WHERE main_commit=?1",
            [landing],
        )?,
        (None, Some(change)) => row(
            db,
            "SELECT main_commit, change_id, version FROM landings
             WHERE change_id=?1 AND main_commit NOT IN (SELECT landing FROM reverted)
             ORDER BY rowid DESC LIMIT 1",
            [change],
        )?,
        (None, None) => return err("usage", "请求要说撤回哪一次落地：landing 或 change"),
    };
    let Some((landing, change, version)) = found else {
        return err("not_found", "主干上没有这次落地");
    };
    let sql = "SELECT main_commit FROM reverted WHERE landing=?1";
    if let Some(by) = one::<String>(db, sql, [&landing])? {
        let text = format!("这次落地已经被 {} 撤回了", rollback::short(&by));
        return Err(Error::new("reverted", text).with(json!({"landing": landing, "by": by})));
    }
    let sql = format!(
        "SELECT q.id FROM queue q JOIN reverts r ON r.entry=q.id
         WHERE r.landing=?1 AND q.state IN {}",
        listed(IN_LINE)
    );
    let asked = one(db, &sql, [&landing])?;
    if let Some(id) = asked {
        return Ok(id); // already asked for
    }
    let id = add(db, &change, &version, &p.message, 0)?;
    db.execute(
        "INSERT INTO reverts(entry, landing, who) VALUES(?1, ?2, ?3)",
        params![id, landing, p.who_text],
    )?;
    event(
        db,
        "enqueued",
        Some(&change),
        json!({"entry": id, "version": version, "reverts": landing}),
    )?;
    Ok(id)
}

pub fn list(store: &Store, all: bool) -> Result<Value> {
    let filter = match all {
        true => String::new(),
        false => format!("WHERE state IN {}", listed(IN_LINE)),
    };
    let sql = format!("SELECT id FROM queue {filter} ORDER BY id");
    let mut entries = vec![];
    for id in crate::store::column(&store.db, &sql, [])? {
        entries.extend(entry_json(&store.db, id)?);
    }
    Ok(json!({"entries": entries}))
}

/// Is there work for a runner?
pub fn has_work(db: &Connection) -> Result<bool> {
    let sql = format!(
        "SELECT EXISTS(SELECT 1 FROM queue WHERE state IN {})",
        listed(WORKED_ON)
    );
    Ok(db.query_row(&sql, [], |r| r.get(0))?)
}

/// Process the queue until it is empty. Only one runner works at a time; a
/// second one returns at once.
///
/// `after` is called each time the queue has been worked through, once this
/// runner has let go of its place: for what the caller wants done once for
/// many landings rather than after each, and that may be slow (git and its
/// hooks) without holding up the next landing.
pub fn run(store: &Store, after: &dyn Fn(&Store)) -> Result<Value> {
    let mut processed = 0;
    loop {
        let lock = store.lock_file("queue.lock")?;
        if !try_take(&lock)? {
            return Ok(json!({"running": true, "processed": processed}));
        }
        // Read main first: a runner that died after advancing main already
        // landed its candidate, and that entry must not go back to 'queued'.
        // Conflicts are worked out once the batch is done, outside the lock.
        let read = store.record_main();
        let mut owed = matches!(read, Ok((_, true)));
        if let Err(e) = read {
            // Never reset stuck 'asking'/'landing' entries without reading main;
            // queued entries still run through step() -> give_up() to report the error.
            let sql = "SELECT EXISTS(SELECT 1 FROM queue WHERE state IN ('asking', 'landing'))";
            let stuck: bool = store.db.query_row(sql, [], |r| r.get(0))?;
            if stuck {
                return Err(e);
            }
        } else {
            // We hold the lock and main has been checked, so any entry still
            // marked as being worked on belongs to a runner that died before
            // advancing main. Clean up orphaned candidate refs outside the write.
            let stuck: Vec<i64> = store.write(|db| {
                let ids = crate::store::column::<i64>(
                    db,
                    "SELECT id FROM queue WHERE state IN ('asking', 'landing')",
                    [],
                )?;
                shift_all(db, &ids, &["asking", "landing"], To::Queued)
            })?;
            for id in stuck {
                delete_cand_ref(store, id);
            }
        }
        // Requests told to wait that nobody came back for are asked again;
        // those in line too long are said (`overdue.rs`).
        let limits = overdue::Limits::of(store);
        overdue::reask(store, limits)?;
        overdue::raise(store, limits)?;
        let before = store.meta("last_main")?;
        let one_step = one_step_for_golden();
        let next = "SELECT MIN(id) FROM queue WHERE state='queued'";
        while let Some(id) = one::<Option<i64>>(&store.db, next, [])?.flatten() {
            if let Err(e) = step(store, id) {
                give_up(store, id, &e)?;
            }
            processed += 1;
            if one_step {
                break;
            }
        }
        drop(lock);
        // Main moved in this batch: the conflicts are worked out once, for
        // main as it is after it, and not once for each landing with the
        // next one waiting (the `stale` note left by each recording of main
        // keeps them owed meanwhile).
        let now = store.meta("last_main")?;
        owed |= now != before;
        if let Some(main) = now.filter(|_| owed) {
            store.recorded(main)?;
        }
        after(store);
        // Someone may have enqueued meanwhile and found the lock taken.
        if one_step || !has_work(&store.db)? {
            return Ok(json!({"running": false, "processed": processed}));
        }
    }
}

/// Test hook, for `tests/queue_golden.rs` only: with `AIGIT_TEST_ONE_STEP`
/// set, a runner asks about one entry and stops, as the `QueueV2` model asks
/// one per step. A limit of how many a run takes would be no use outside a
/// replay: what is left waits for the next command to start a runner.
fn one_step_for_golden() -> bool {
    std::env::var_os("AIGIT_TEST_ONE_STEP").is_some()
}

struct Entry {
    id: i64,
    change: String,
    version: String,
    message: String,
    attempts: i64,
    /// How many changed files the landing's first line names (0: none).
    files: i64,
}

impl Entry {
    /// Entry `id` as `sql` reads it: change, version, message, attempts, files.
    fn read(db: &Connection, sql: &str, id: i64) -> Result<Option<Entry>> {
        let found = row(db, sql, [id])?;
        Ok(
            found.map(|(change, version, message, attempts, files)| Entry {
                id,
                change,
                version,
                message,
                attempts,
                files,
            }),
        )
    }

    /// The change its events are about: none for one that puts main back,
    /// which is about no one change.
    fn said_of(&self) -> Option<&str> {
        Some(self.change.as_str()).filter(|c| !c.is_empty())
    }
}

struct Version {
    latest: Latest,
    who: Who,
    title: String,
    labels: Value,
}

impl Version {
    /// For a request that lands no version that was published (one that
    /// takes something back): only its base is known, and it is aigit's.
    fn bare(e: &Entry, base: String, who: Who) -> Version {
        let (change, version) = (e.change.clone(), e.version.clone());
        Version {
            latest: Latest {
                change,
                version,
                seq: 0,
                tree: String::new(),
                base,
            },
            who,
            title: String::new(),
            labels: Value::Null,
        }
    }
}

fn finish(
    store: &Store,
    e: &Entry,
    state: &'static str,
    reason: &str,
    detail: Value,
) -> Result<()> {
    store.write(|db| {
        let to = To::Ended {
            state,
            reason,
            detail: &detail,
        };
        if shift(db, e.id, WORKED_ON, to)? {
            let data =
                json!({"entry": e.id, "version": e.version, "reason": reason, "detail": detail});
            event(db, state, e.said_of(), data)?;
        }
        Ok(())
    })
}

/// An entry that could not be processed goes back to whoever asked, with the
/// reason. It must not stop the queue, nor leave anyone waiting for ever.
///
/// Except one that may be in main already: when main moved and could not be
/// read since, the request stays `landing` and the error stops the runner.
/// Only reading main says what became of it (`run` does that first).
fn give_up(store: &Store, id: i64, error: &Error) -> Result<()> {
    delete_cand_ref(store, id);
    // If it landed before things went wrong, this says so.
    if let Err(unread) = store.record_main() {
        let sql = "SELECT state FROM queue WHERE id=?1";
        if one::<String>(&store.db, sql, [id])?.as_deref() == Some("landing") {
            return Err(unread);
        }
    }
    let sql = "SELECT change_id, version, '', 0, 0 FROM queue WHERE id=?1";
    let Some(e) = Entry::read(&store.db, sql, id)? else {
        return Ok(());
    };
    let mut detail = json!({"message": error.message, "code": error.code});
    if !error.data.is_null() {
        detail["data"] = error.data.clone(); // git's own words, when it was git
    }
    finish(store, &e, "rejected", "error", detail)
}

fn step(store: &Store, id: i64) -> Result<()> {
    let (main, _) = store.record_main()?;
    let db = &store.db;
    let sql = "SELECT change_id, version, message, attempts, COALESCE(files, 0) FROM queue
               WHERE id=?1 AND state='queued'";
    let Some(e) = Entry::read(db, sql, id)? else {
        return Ok(()); // landed or canceled meanwhile
    };
    let main_tree = store.git.tree_of(&main)?;
    if let Some(back) = rollback::of(db, id)? {
        // Put main back to a commit (`rollback.rs`): its candidate is made
        // there; the rest goes as for any other.
        let made = match rollback::make(store, &e.message, &back, &main, &main_tree)? {
            Ok(made) => made,
            Err((state, reason, detail)) => return finish(store, &e, state, reason, detail),
        };
        // About no one change and no version: the hook is told what it puts back.
        let v = Version::bare(&e, back.upto, made.who.clone());
        return try_land(store, &e, &v, &main, &main_tree, made);
    }
    let reverts: Option<(String, Option<String>)> =
        row(db, "SELECT landing, who FROM reverts WHERE entry=?1", [id])?;
    let sql = "SELECT seq, tree, base, name, email, machine, machine_id, agent, title, labels
               FROM versions WHERE commit_sha=?1";
    type VersionRow = (
        i64,
        String,
        String,
        String,
        String,
        Option<String>,
        Option<String>,
        Option<String>,
        String,
        String,
    );
    let version = row::<VersionRow>(db, sql, [&e.version])?.map(
        |(seq, tree, base, name, email, machine, machine_id, agent, title, labels)| {
            let (change, version) = (e.change.clone(), e.version.clone());
            Version {
                latest: Latest {
                    change,
                    version,
                    seq,
                    tree,
                    base,
                },
                who: Who {
                    name,
                    email,
                    machine,
                    machine_id,
                    agent,
                },
                title,
                labels: parsed(labels),
            }
        },
    );
    let Some((landing, revert_who)) = reverts else {
        let Some(v) = version else {
            return finish(store, &e, "rejected", "missing", Value::Null);
        };
        if let Some(newer) = newer_than(db, &e, v.latest.seq)? {
            return finish(store, &e, "canceled", "replaced", newer);
        }
        let merged = conflict::merge_onto(store, &v.latest, &main_tree)?;
        // Named as the candidate is made: what this landing changes on main
        // as it is now, not what the version holds since its first base.
        let changed = match e.files > 0 && merged.clean() {
            true => store.changed_paths(&main_tree, &merged.tree)?,
            false => vec![],
        };
        let said = message::Landing {
            message: &e.message,
            change: &e.change,
            version: &e.version,
            title: &v.title,
            who: &v.who,
            labels: &v.labels,
            files: e.files,
        };
        let made = Made {
            message: message::landing(&said, &changed),
            merged,
            who: v.who.clone(),
            extra: json!({"reverts": null}),
            always: false,
        };
        return try_land(store, &e, &v, &main, &main_tree, made);
    };
    let initiator = revert_who
        .and_then(|s| Who::from_json(&parsed(s)))
        .unwrap_or_else(|| {
            names::local_who(store, &store.git)
                .unwrap_or_else(|_| Who::from_ident(store.git.ident()))
        });
    // Taking a landing back needs main's history only: the version it came
    // from may not be known here (a center put back from a copy).
    let v = match version {
        Some(v) => v,
        None => {
            let landed_info = store.git.commit_info(&landing)?;
            let landed_who = names::from_commit(&landed_info.author, &landed_info.message);
            let base = landed_info.parents.first().cloned().unwrap_or_default();
            Version::bare(&e, base, landed_who)
        }
    };
    // Main's history says what is in effect. A landing that is no longer on
    // it, or that was taken back already, leaves nothing to undo.
    let sql =
        "SELECT EXISTS(SELECT 1 FROM reverted WHERE landing=?1) FROM landings WHERE main_commit=?1";
    let detail = json!({"main": main, "reverts": landing});
    match one(db, sql, [&landing])? {
        None => return finish(store, &e, "rejected", "missing", detail),
        Some(true) => return finish(store, &e, "noop", "empty", detail),
        Some(false) => {}
    }
    let landed = store.git.commit_info(&landing)?;
    let before = crate::dropped::before(store, &landed.parents)?;
    // What the landing did, the other way round, onto main as it is now.
    let made = Made {
        merged: store.merge3(&landed.tree, &before, &main_tree)?,
        message: message::revert(
            &e.message,
            &e.change,
            &title(db, &e.change)?,
            &landing,
            &initiator,
        ),
        who: initiator,
        extra: json!({"reverts": landing}),
        // A landing whose changes are out of main already (undone by hand)
        // is still taken back by a commit that says so, if one with no
        // changes: main's history is what says that the change is open again.
        always: true,
    };
    try_land(store, &e, &v, &main, &main_tree, made)
}

/// A newer version of the same change that is in line to land, or has
/// landed (and was not taken back): what a request for an older one is
/// replaced by. Versions of a change land in the order they were published;
/// the newer one holds what the older one had.
fn newer_than(db: &Connection, e: &Entry, seq: i64) -> Result<Option<Value>> {
    let sql = format!(
        "SELECT q.id, q.version FROM queue q JOIN versions v ON v.commit_sha=q.version
         WHERE q.change_id=?1 AND q.id<>?2 AND v.seq>?3 AND q.state IN {}
         AND q.id NOT IN (SELECT entry FROM reverts) ORDER BY q.id LIMIT 1",
        listed(IN_LINE)
    );
    if let Some((by, version)) = row::<(i64, String)>(db, &sql, params![e.change, e.id, seq])? {
        return Ok(Some(json!({"by": by, "version": version})));
    }
    let sql =
        "SELECT l.main_commit, l.version FROM landings l JOIN versions v ON v.commit_sha=l.version
               WHERE l.change_id=?1 AND v.seq>?2
               AND l.main_commit NOT IN (SELECT landing FROM reverted) ORDER BY v.seq DESC LIMIT 1";
    let landed = row::<(String, String)>(db, sql, params![e.change, seq])?;
    Ok(landed.map(|(main, version)| json!({"landed": main, "version": version})))
}

/// What a request comes to on main as it is now: the content and message
/// of its candidate, by whom, what the hook is told besides, and whether
/// it is made even when it changes nothing.
pub(crate) struct Made {
    pub merged: Merge,
    pub message: String,
    pub who: Who,
    pub extra: Value,
    pub always: bool,
}

/// Make the candidate, ask the hook, land it.
fn try_land(
    store: &Store,
    e: &Entry,
    v: &Version,
    main: &str,
    main_tree: &str,
    made: Made,
) -> Result<()> {
    let merged = &made.merged;
    if !merged.clean() {
        let detail = json!({"paths": merged.conflicts, "main": main});
        return finish(store, e, "rejected", "conflict", detail);
    }
    if merged.tree == main_tree && !made.always {
        return finish(store, e, "noop", "empty", json!({"main": main}));
    }
    let candidate = store.git.commit_tree(
        &merged.tree,
        &[main],
        &made.message,
        &made.who.ident(),
        now(),
    )?;
    let candidate_ref = format!("refs/aigit/cand/{}", e.id);
    store.git.update_ref(&candidate_ref, &candidate, None)?;
    test_pause("claim");
    // Only if the entry still asks for the version this candidate was made
    // from: asking again meanwhile puts a newer version into a waiting entry.
    // Then it is still queued, and is taken up again with that version.
    let claimed = store.write(|db| {
        let sql = "SELECT version FROM queue WHERE id=?1";
        if one::<String>(db, sql, [e.id])?.as_deref() != Some(e.version.as_str()) {
            return Ok(false);
        }
        let to = To::Asking {
            candidate: &candidate,
            main,
        };
        let claimed = shift(db, e.id, &["queued"], to)?;
        if claimed {
            let data =
                json!({"entry": e.id, "version": e.version, "candidate": candidate, "main": main});
            event(db, "candidate", e.said_of(), data)?;
        }
        Ok(claimed)
    })?;
    if claimed {
        failpoint("after_candidate");
        let trees = [main_tree, merged.tree.as_str()];
        let (decision, by) =
            ask_hook(store, e, v, &made.who, main, &candidate, trees, &made.extra)?;
        // Which plugin said so, when it was one and not the file in `hooks/`.
        let said = |why: &str| {
            let mut said = json!({"message": why});
            if !by.is_empty() {
                said["by"] = json!(by);
            }
            said
        };
        match decision {
            Decision::Canceled => {}
            Decision::Deny(why) => {
                let mut detail = said(&why);
                detail["candidate"] = json!(candidate);
                finish(store, e, "rejected", "hook", detail)?
            }
            Decision::Pending(why) => store.write(|db| {
                if shift(db, e.id, &["asking"], To::Waiting(&said(&why)))? {
                    let mut data = said(&why);
                    data["entry"] = json!(e.id);
                    data["version"] = json!(e.version);
                    event(db, "waiting", e.said_of(), data)?;
                }
                Ok(())
            })?,
            // From here on the request cannot be taken back: a cancel that
            // comes now is told so, instead of being told "canceled" about
            // something that is in main a moment later.
            Decision::Allow if move_entry(store, e.id, "asking", To::Landing)? => {
                failpoint("before_land");
                // The answer is for this candidate on this main. If main is no
                // longer that commit, the answer is void and we start over.
                // Main moves and the candidate's ref goes away in one step.
                if store
                    .git
                    .update_and_drop(MAIN, &candidate, main, &candidate_ref)?
                {
                    test_pause("landed");
                    failpoint("after_land");
                    store.record_main()?; // records the landing and marks the entry
                    return Ok(());
                }
                if e.attempts + 1 >= MAX_ATTEMPTS {
                    let detail = json!({"attempts": e.attempts + 1});
                    finish(store, e, "rejected", "main_moved", detail)?;
                } else {
                    move_entry(store, e.id, "landing", To::Queued)?;
                }
            }
            Decision::Allow => {}
        }
    }
    store.git.delete_ref(&candidate_ref);
    Ok(())
}

/// Move an entry from one state to another, if it is still in the first.
fn move_entry(store: &Store, id: i64, from: &str, to: To) -> Result<bool> {
    store.write(|db| shift(db, id, &[from], to))
}

enum Decision {
    Allow,
    Deny(String),
    Pending(String),
    Canceled,
}

/// Ask about one exact candidate, which turns the tree of main (`trees[0]`)
/// into `trees[1]`: the file `hooks/pre-land`, then every plugin named in
/// `aigit.preLand`, one after the other until one does not allow. Returns
/// what was decided, and the name of the plugin that decided it ("" for the
/// file in `hooks/`, and when all allowed).
///
/// Nobody to ask: allow. A program that is named and not there, cannot be
/// started, crashes or takes too long: deny.
#[allow(clippy::too_many_arguments)]
fn ask_hook(
    store: &Store,
    e: &Entry,
    v: &Version,
    made_who: &Who,
    main: &str,
    candidate: &str,
    trees: [&str; 2],
    extra: &Value,
) -> Result<(Decision, String)> {
    let asked = hook::programs(store, POINT, KEY)?;
    if asked.is_empty() {
        return Ok((Decision::Allow, String::new()));
    }
    let [main_tree, tree] = trees;
    let paths = store.changed_paths(main_tree, tree)?;
    store.git.rest(); // a hook may run for a long time
    let mut input = json!({
        "stage": "land", "entry": e.id, "attempt": e.attempts + 1,
        "who": made_who.to_json(),
        "change": {
            "id": e.change, "title": title(&store.db, &e.change)?,
            "name": v.who.name, "who": v.who.to_json(), "labels": v.labels,
        },
        "version": e.version, "base": v.latest.base, "main": main,
        "candidate": candidate, "tree": tree, "paths": paths,
    });
    // What it takes back, for a request that does.
    for (k, val) in extra.as_object().into_iter().flatten() {
        input[k] = val.clone();
    }
    let input = input.to_string();
    for program in &asked {
        // What a plugin says is passed on under its name; the file in
        // `hooks/` speaks for itself, as it did when it was the only one.
        let named = |why: String| match (program.name.is_empty(), why.is_empty()) {
            (true, _) => why,
            (false, true) => program.shown(POINT),
            (false, false) => format!("{}：{why}", program.shown(POINT)),
        };
        let decision = match ask_one(store, e, program, &input)? {
            Decision::Allow => continue,
            Decision::Deny(why) => Decision::Deny(named(why)),
            Decision::Pending(why) => Decision::Pending(named(why)),
            Decision::Canceled => Decision::Canceled,
        };
        return Ok((decision, program.name.clone()));
    }
    Ok((Decision::Allow, String::new()))
}

/// Ask one program. `input` is what it reads.
fn ask_one(store: &Store, e: &Entry, program: &hook::Program, input: &str) -> Result<Decision> {
    let mut cmd = match program.command(POINT) {
        Ok(cmd) => cmd,
        Err(why) => return Ok(Decision::Deny(why)),
    };
    cmd.current_dir(&store.dir)
        .env("GIT_DIR", &store.git.common)
        .env("AIGIT_DIR", &store.dir)
        .env(IN_HOOK, POINT)
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE");
    let limit = store.config_secs("aigit.hookTimeout", 3600);
    let scratch = store.dir.join(format!("hook-{}", e.id));
    // Canceled meanwhile: nobody wants the answer any more.
    let stop = || {
        let state: Option<String> = one(&store.db, "SELECT state FROM queue WHERE id=?1", [e.id])?;
        Ok(state.as_deref() != Some("asking"))
    };
    let deny = |why: String| Ok(Decision::Deny(why));
    let (status, stdout, stderr) = match hook::run(cmd, &scratch, input, limit, &stop)? {
        hook::Ran::Exited {
            status,
            stdout,
            stderr,
        } => (status, stdout, stderr),
        hook::Ran::NoStart(err) => return deny(format!("hook 无法启动：{err}")),
        hook::Ran::Timeout => return deny("hook 超时".to_string()),
        hook::Ran::Flood => {
            let max = hook::OUTPUT_MAX >> 20;
            return deny(format!("hook 的输出超过 {max} MB，已终止"));
        }
        hook::Ran::Stopped => return Ok(Decision::Canceled),
    };
    // An answer in JSON says what it decides. One that says something else
    // than the three answers is not taken for any of them: it is refused,
    // and so is "allow" or "pending" from a program that failed.
    if let Ok(reply @ Value::Object(_)) = serde_json::from_str::<Value>(stdout.trim())
        && let Some(decision) = reply.get("decision")
    {
        let why = reply["reason"].as_str().unwrap_or("").to_string();
        match decision.as_str() {
            Some("allow") if status.success() => return Ok(Decision::Allow),
            Some("pending") if status.success() => return Ok(Decision::Pending(why)),
            Some("deny") => return deny(why),
            Some("allow" | "pending") => {} // failed: refused below, with what it said
            _ => {
                let text = format!(
                    "hook 的回答里 decision 是 {decision}，只认 allow、deny、pending，按不放行"
                );
                return deny(text);
            }
        }
    }
    if status.success() {
        return Ok(Decision::Allow);
    }
    let mut why = format!("{}\n{}", stderr.trim(), stdout.trim())
        .trim()
        .to_string();
    if why.is_empty() {
        why = format!("hook 不放行（{status}）");
    }
    deny(hook::tail(&why, 4000))
}
