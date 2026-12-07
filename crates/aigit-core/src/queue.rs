//! Duties 3 and 4: queue, ask the hook, land atomically.
//!
//! Entries are handled one at a time by a single runner (a file lock makes
//! sure of that). The CLI starts a short-lived runner when it finds work.
use crate::conflict::{self, Latest};
use crate::error::{Error, Result, err};
use crate::git::{Ident, Merge};
use crate::hook;
use crate::rollback;
use crate::store::{MAIN, Store, event, failpoint, now, test_pause};
use rusqlite::{Connection, OpenFlags, OptionalExtension, params};
use serde_json::{Value, json};
use std::fs::{File, TryLockError};
use std::path::Path;

/// Set for the pre-land hook, and so for whatever it starts. A command of
/// ours that waited there for the queue would wait for the runner, which
/// is waiting for the hook.
pub const IN_HOOK: &str = "AIGIT_HOOK";

/// The point before a landing, and where the plugins to ask at it are named.
pub const POINT: &str = "pre-land";
pub const KEY: &str = "aigit.preLand";

/// How often a candidate may be rebuilt because main moved under it.
const MAX_ATTEMPTS: i64 = 20;

fn parse(text: String) -> Value {
    serde_json::from_str(&text).unwrap_or(Value::Null)
}

pub fn entry_json(db: &Connection, id: i64) -> Result<Option<Value>> {
    Ok(db
        .query_row(
            "SELECT id, change_id, version, message, state, reason, detail, candidate, main_at, attempts, enqueued, updated,
                    (SELECT landing FROM reverts WHERE entry=queue.id),
                    (SELECT target FROM rollbacks WHERE entry=queue.id),
                    (SELECT upto FROM rollbacks WHERE entry=queue.id)
             FROM queue WHERE id=?1",
            [id],
            |r| {
                Ok(json!({
                    "entry": r.get::<_, i64>(0)?, "change": r.get::<_, String>(1)?, "version": r.get::<_, String>(2)?,
                    "message": r.get::<_, String>(3)?, "state": r.get::<_, String>(4)?, "reason": r.get::<_, String>(5)?,
                    "detail": parse(r.get(6)?), "candidate": r.get::<_, Option<String>>(7)?,
                    "main_at": r.get::<_, Option<String>>(8)?, "attempts": r.get::<_, i64>(9)?,
                    "enqueued": r.get::<_, i64>(10)?, "updated": r.get::<_, i64>(11)?,
                    "reverts": r.get::<_, Option<String>>(12)?,
                    "to": r.get::<_, Option<String>>(13)?, "upto": r.get::<_, Option<String>>(14)?,
                }))
            },
        )
        .optional()?)
}

/// The most recent queue entry of a change, in whatever state.
pub fn last_entry(db: &Connection, change: &str) -> Result<Option<Value>> {
    let id: Option<i64> = db
        .query_row(
            "SELECT MAX(id) FROM queue WHERE change_id=?1",
            [change],
            |r| r.get(0),
        )
        .optional()?
        .flatten();
    match id {
        Some(id) => entry_json(db, id),
        None => Ok(None),
    }
}

fn entry_state(db: &Connection, id: i64) -> Result<String> {
    Ok(db
        .query_row("SELECT state FROM queue WHERE id=?1", [id], |r| r.get(0))
        .optional()?
        .unwrap_or_default())
}

/// Ask for one exact version to be landed. Publishing newer versions later
/// does not change which version this entry lands.
pub fn enqueue(store: &Store, change: &str, version: &str, message: &str) -> Result<Value> {
    store.reconcile()?;
    let id = store.write(|db| {
        let owner: Option<String> =
            db.query_row("SELECT change_id FROM versions WHERE commit_sha=?1", [version], |r| r.get(0)).optional()?;
        if owner.as_deref() != Some(change) {
            return err("not_found", "这个改动没有这个版本");
        }
        let state: Option<String> = db.query_row("SELECT state FROM changes WHERE id=?1", [change], |r| r.get(0)).optional()?;
        if state.as_deref() != Some("open") {
            return err("closed", "这个改动已经关闭");
        }
        let mut stmt = db.prepare(
            "SELECT id, version, state FROM queue WHERE change_id=?1 AND state IN ('queued', 'asking', 'landing', 'waiting')
             AND id NOT IN (SELECT entry FROM reverts) ORDER BY id",
        )?;
        let active: Vec<(i64, String, String)> =
            stmt.query_map([change], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?.collect::<rusqlite::Result<_>>()?;
        if let Some((id, _, _)) = active.iter().find(|(_, v, _)| v == version) {
            return Ok(*id); // already asked for
        }
        if let Some((id, old, _)) = active.iter().find(|(_, _, s)| matches!(s.as_str(), "queued" | "waiting")) {
            // Not started yet: keep the place in line, land the newer version instead.
            db.execute(
                "UPDATE queue SET version=?2, message=?3, state='queued', reason='', updated=?4 WHERE id=?1",
                params![id, version, message, now()],
            )?;
            event(db, "enqueued", Some(change), json!({"entry": id, "version": version, "replaces": old}))?;
            return Ok(*id);
        }
        db.execute(
            "INSERT INTO queue(change_id, version, message, state, enqueued, updated) VALUES(?1, ?2, ?3, 'queued', ?4, ?4)",
            params![change, version, message, now()],
        )?;
        let id = db.last_insert_rowid();
        store.durable_entry(id)?;
        event(db, "enqueued", Some(change), json!({"entry": id, "version": version}))?;
        Ok(id)
    })?;
    entry_json(&store.db, id)?.ok_or_else(|| Error::new("db", "刚写入的排队记录不见了"))
}

/// Take a request back. Possible until its landing begins; after that the
/// entry is returned as it is, and its state says what became of it.
pub fn cancel(store: &Store, id: i64) -> Result<Value> {
    store.write(|db| {
        let n = db.execute(
            "UPDATE queue SET state='canceled', reason='canceled', updated=?2 WHERE id=?1 AND state IN ('queued', 'asking', 'waiting')",
            params![id, now()],
        )?;
        if n > 0 {
            let change: String = db.query_row("SELECT change_id FROM queue WHERE id=?1", [id], |r| r.get(0))?;
            event(db, "canceled", Some(&change), json!({"entry": id}))?;
        }
        Ok(())
    })?;
    entry_json(&store.db, id)?.ok_or_else(|| Error::new("not_found", format!("没有排队记录 {id}")))
}

/// Ask the hook again for an entry it told to wait.
pub fn retry(store: &Store, id: i64) -> Result<Value> {
    store.write(|db| {
        let n = db.execute("UPDATE queue SET state='queued', reason='', updated=?2 WHERE id=?1 AND state='waiting'", params![id, now()])?;
        if n > 0 {
            let change: String = db.query_row("SELECT change_id FROM queue WHERE id=?1", [id], |r| r.get(0))?;
            event(db, "enqueued", Some(&change), json!({"entry": id, "retry": true}))?;
        }
        Ok(())
    })?;
    entry_json(&store.db, id)?.ok_or_else(|| Error::new("not_found", format!("没有排队记录 {id}")))
}

/// Ask for a landing to be taken back out of main: a new commit on main that
/// undoes what it brought, made, asked about and landed by the queue like any
/// other. `landing` is that commit on main; without it, the most recent
/// landing of `change` that is still in effect.
///
/// Main keeps its history. When the commit is in main, the change is open
/// again (see `store::taken_back`); what follows is up to whoever takes it up.
pub fn revert(
    store: &Store,
    landing: Option<&str>,
    change: Option<&str>,
    message: &str,
) -> Result<Value> {
    store.reconcile()?;
    let id = store.write(|db| {
        let row = |r: &rusqlite::Row| Ok((r.get(0)?, r.get(1)?, r.get(2)?));
        let found: Option<(String, String, String)> = match (landing, change) {
            (Some(landing), _) => db
                .query_row("SELECT main_commit, change_id, version FROM landings WHERE main_commit=?1", [landing], row)
                .optional()?,
            (None, Some(change)) => db
                .query_row(
                    "SELECT main_commit, change_id, version FROM landings
                     WHERE change_id=?1 AND main_commit NOT IN (SELECT landing FROM reverted)
                     ORDER BY rowid DESC LIMIT 1",
                    [change],
                    row,
                )
                .optional()?,
            (None, None) => return err("usage", "请求要说撤回哪一次落地：landing 或 change"),
        };
        let Some((landing, change, version)) = found else {
            return err("not_found", "主干上没有这次落地");
        };
        let by: Option<String> = db
            .query_row("SELECT main_commit FROM reverted WHERE landing=?1", [&landing], |r| r.get(0))
            .optional()?;
        if let Some(by) = by {
            let text = format!("这次落地已经被 {} 撤回了", &by[..12.min(by.len())]);
            return Err(Error::new("reverted", text).with(json!({"landing": landing, "by": by})));
        }
        let asked: Option<i64> = db
            .query_row(
                "SELECT q.id FROM queue q JOIN reverts r ON r.entry=q.id
                 WHERE r.landing=?1 AND q.state IN ('queued', 'asking', 'landing', 'waiting')",
                [&landing],
                |r| r.get(0),
            )
            .optional()?;
        if let Some(id) = asked {
            return Ok(id); // already asked for
        }
        db.execute(
            "INSERT INTO queue(change_id, version, message, state, enqueued, updated) VALUES(?1, ?2, ?3, 'queued', ?4, ?4)",
            params![change, version, message, now()],
        )?;
        let id = db.last_insert_rowid();
        store.durable_entry(id)?;
        db.execute("INSERT INTO reverts(entry, landing) VALUES(?1, ?2)", params![id, landing])?;
        event(db, "enqueued", Some(&change), json!({"entry": id, "version": version, "reverts": landing}))?;
        Ok(id)
    })?;
    entry_json(&store.db, id)?.ok_or_else(|| Error::new("db", "刚写入的排队记录不见了"))
}

pub fn list(store: &Store, all: bool) -> Result<Value> {
    let filter = if all {
        ""
    } else {
        "WHERE state IN ('queued', 'asking', 'landing', 'waiting')"
    };
    let mut stmt = store
        .db
        .prepare(&format!("SELECT id FROM queue {filter} ORDER BY id"))?;
    let ids: Vec<i64> = stmt
        .query_map([], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    let mut entries = vec![];
    for id in ids {
        entries.extend(entry_json(&store.db, id)?);
    }
    Ok(json!({"entries": entries}))
}

fn next_queued(db: &Connection) -> Result<Option<i64>> {
    Ok(db
        .query_row("SELECT MIN(id) FROM queue WHERE state='queued'", [], |r| {
            r.get(0)
        })
        .optional()?
        .flatten())
}

/// Is there work for a runner?
pub fn has_work(db: &Connection) -> Result<bool> {
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM queue WHERE state IN ('queued', 'asking', 'landing'))",
        [],
        |r| r.get(0),
    )?)
}

/// Check for queue work from the CLI's command-exit path without opening git.
pub fn runner_needed(data_dir: &Path) -> Result<bool> {
    let db =
        Connection::open_with_flags(data_dir.join("state.db"), OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    has_work(&db)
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
        let lock = File::options()
            .create(true)
            .write(true)
            .truncate(false)
            .open(store.dir.join("queue.lock"))?;
        match lock.try_lock() {
            Ok(()) => {}
            Err(TryLockError::WouldBlock) => {
                return Ok(json!({"running": true, "processed": processed}));
            }
            Err(TryLockError::Error(e)) => return Err(e.into()),
        }
        // We hold the lock, so an entry still marked as being worked on belongs to a
        // runner that died. If it got as far as landing, reading main below says so.
        store.write(|db| {
            db.execute(
                "UPDATE queue SET state='queued', updated=?1 WHERE state IN ('asking', 'landing')",
                [now()],
            )?;
            Ok(())
        })?;
        // If this fails, every step fails the same way and tells whoever asked.
        let _ = store.reconcile();
        while let Some(id) = next_queued(&store.db)? {
            if let Err(e) = step(store, id) {
                give_up(store, id, &e)?;
            }
            processed += 1;
        }
        drop(lock);
        after(store);
        // Someone may have enqueued meanwhile and found the lock taken.
        if !has_work(&store.db)? {
            return Ok(json!({"running": false, "processed": processed}));
        }
    }
}

struct Entry {
    id: i64,
    change: String,
    version: String,
    message: String,
    attempts: i64,
}

/// The change an entry's events are about: none for one that puts main
/// back, which is about no one change.
fn said_of(e: &Entry) -> Option<&str> {
    Some(e.change.as_str()).filter(|c| !c.is_empty())
}

struct Version {
    latest: Latest,
    who: Ident,
    title: String,
    labels: Value,
}

fn finish(store: &Store, e: &Entry, state: &str, reason: &str, detail: Value) -> Result<()> {
    store.write(|db| {
        let n = db.execute(
            "UPDATE queue SET state=?2, reason=?3, detail=?4, updated=?5 WHERE id=?1 AND state IN ('queued', 'asking', 'landing')",
            params![e.id, state, reason, detail.to_string(), now()],
        )?;
        if n > 0 {
            let data = json!({"entry": e.id, "version": e.version, "reason": reason, "detail": detail});
            event(db, state, said_of(e), data)?;
        }
        Ok(())
    })
}

/// An entry that could not be processed goes back to whoever asked, with the
/// reason. It must not stop the queue, nor leave anyone waiting for ever.
fn give_up(store: &Store, id: i64, error: &Error) -> Result<()> {
    store.git.delete_ref(&format!("refs/aigit/cand/{id}"));
    let _ = store.reconcile(); // if it landed before things went wrong, this says so
    let row: Option<(String, String)> = store
        .db
        .query_row(
            "SELECT change_id, version FROM queue WHERE id=?1",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let Some((change, version)) = row else {
        return Ok(());
    };
    let e = Entry {
        id,
        change,
        version,
        message: String::new(),
        attempts: 0,
    };
    let mut detail = json!({"message": error.message, "code": error.code});
    if !error.data.is_null() {
        detail["data"] = error.data.clone(); // git's own words, when it was git
    }
    finish(store, &e, "rejected", "error", detail)
}

fn step(store: &Store, id: i64) -> Result<()> {
    let main = store.reconcile()?;
    let db = &store.db;
    let entry = db
        .query_row("SELECT change_id, version, message, attempts FROM queue WHERE id=?1 AND state='queued'", [id], |r| {
            Ok(Entry { id, change: r.get(0)?, version: r.get(1)?, message: r.get(2)?, attempts: r.get(3)? })
        })
        .optional()?;
    let Some(e) = entry else { return Ok(()) }; // landed or canceled meanwhile
    if let Some(back) = rollback::of(db, id)? {
        return step_rollback(store, &e, back, &main);
    }
    let reverts: Option<String> = db
        .query_row("SELECT landing FROM reverts WHERE entry=?1", [id], |r| {
            r.get(0)
        })
        .optional()?;
    let version = db
        .query_row(
            "SELECT seq, tree, base, name, email, title, labels FROM versions WHERE commit_sha=?1",
            [&e.version],
            |r| {
                Ok(Version {
                    latest: Latest {
                        change: e.change.clone(),
                        version: e.version.clone(),
                        seq: r.get(0)?,
                        tree: r.get(1)?,
                        base: r.get(2)?,
                    },
                    who: Ident {
                        name: r.get(3)?,
                        email: r.get(4)?,
                    },
                    title: r.get(5)?,
                    labels: parse(r.get(6)?),
                })
            },
        )
        .optional()?;
    let v = match (version, &reverts) {
        (Some(v), _) => v,
        (None, None) => return finish(store, &e, "rejected", "missing", Value::Null),
        // Taking a landing back needs main's history only: the version it
        // came from may not be known here (a center put back from a copy).
        (None, Some(landing)) => Version {
            latest: Latest {
                change: e.change.clone(),
                version: e.version.clone(),
                seq: 0,
                tree: String::new(),
                base: store
                    .git
                    .commit_info(landing)?
                    .parents
                    .first()
                    .cloned()
                    .unwrap_or_default(),
            },
            who: store.git.ident(),
            title: String::new(),
            labels: Value::Null,
        },
    };
    let main_tree = store.git.tree_of(&main)?;
    let made = match &reverts {
        None => Made {
            merged: conflict::merge_onto(store, &v.latest, &main_tree)?,
            message: landing_message(&e, &v),
            who: v.who.clone(),
            extra: json!({"reverts": null}),
            always: false,
        },
        Some(landing) => {
            // Main's history says what is in effect. A landing that is no
            // longer on it, or that was taken back already, leaves nothing to undo.
            let undone: Option<bool> = db
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM reverted WHERE landing=?1) FROM landings WHERE main_commit=?1",
                    [landing],
                    |r| r.get(0),
                )
                .optional()?;
            let detail = json!({"main": main, "reverts": landing});
            match undone {
                None => return finish(store, &e, "rejected", "missing", detail),
                Some(true) => return finish(store, &e, "noop", "empty", detail),
                Some(false) => {}
            }
            let landed = store.git.commit_info(landing)?;
            let before = match landed.parents.first() {
                Some(parent) => store.git.tree_of(parent)?,
                // The first commit of main: before it there was nothing.
                None => store.git.run_env(&["mktree"], &[], Some(""))?,
            };
            let title: String = db
                .query_row("SELECT title FROM changes WHERE id=?1", [&e.change], |r| {
                    r.get(0)
                })
                .optional()?
                .unwrap_or_default();
            // What the landing did, the other way round, onto main as it is now.
            Made {
                merged: store.merge3(&landed.tree, &before, &main_tree)?,
                message: revert_message(&e, &title, landing),
                who: store.git.ident(),
                extra: json!({"reverts": landing}),
                // A landing whose changes are out of main already (undone by
                // hand) is still taken back by a commit that says so, if one
                // with no changes: main's history is what says that the
                // change is open again.
                always: true,
            }
        }
    };
    try_land(store, &e, &v, &main, &main_tree, made)
}

/// A request to put main back to a commit (`rollback.rs`): its candidate is
/// made there; the rest goes as for any other.
fn step_rollback(store: &Store, e: &Entry, back: rollback::Back, main: &str) -> Result<()> {
    let main_tree = store.git.tree_of(main)?;
    let made = match rollback::make(store, &e.message, &back, main, &main_tree)? {
        Ok(made) => made,
        Err((state, reason, detail)) => return finish(store, e, state, reason, detail),
    };
    // It is about no one change and no version: the hook is told what it puts back.
    let v = Version {
        latest: Latest {
            change: String::new(),
            version: String::new(),
            seq: 0,
            tree: String::new(),
            base: back.upto,
        },
        who: store.git.ident(),
        title: String::new(),
        labels: Value::Null,
    };
    try_land(store, e, &v, main, &main_tree, made)
}

/// What a request comes to on main as it is now: the content and message
/// of its candidate, by whom, what the hook is told besides, and whether
/// it is made even when it changes nothing.
pub(crate) struct Made {
    pub merged: Merge,
    pub message: String,
    pub who: Ident,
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
    let Made {
        merged,
        message,
        who,
        extra,
        always,
    } = made;
    let main = main.to_string();
    if !merged.clean() {
        return finish(
            store,
            e,
            "rejected",
            "conflict",
            json!({"paths": merged.conflicts, "main": main}),
        );
    }
    if merged.tree == main_tree && !always {
        return finish(store, e, "noop", "empty", json!({"main": main}));
    }
    let candidate = store
        .git
        .commit_tree(&merged.tree, &[&main], &message, &who, now())?;
    let candidate_ref = format!("refs/aigit/cand/{}", e.id);
    store.git.update_ref(&candidate_ref, &candidate, None)?;
    test_pause("claim");
    // Only if the entry still asks for the version this candidate was made
    // from: asking again meanwhile puts a newer version into a waiting entry.
    // Then it is still queued, and is taken up again with that version.
    let claimed = store.write(|db| {
        let n = db.execute(
            "UPDATE queue SET state='asking', candidate=?2, main_at=?3, attempts=attempts+1, updated=?4
             WHERE id=?1 AND state='queued' AND version=?5",
            params![e.id, candidate, main, now(), e.version],
        )?;
        if n > 0 {
            let data = json!({"entry": e.id, "version": e.version, "candidate": candidate, "main": main});
            event(db, "candidate", said_of(e), data)?;
        }
        Ok(n > 0)
    })?;
    if claimed {
        failpoint("after_candidate");
        let trees = [main_tree, merged.tree.as_str()];
        let (decision, by) = ask_hook(store, e, v, &main, &candidate, trees, &extra)?;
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
                let n = db.execute(
                    "UPDATE queue SET state='waiting', reason='hook', detail=?2, updated=?3 WHERE id=?1 AND state='asking'",
                    params![e.id, said(&why).to_string(), now()],
                )?;
                if n > 0 {
                    let mut data = said(&why);
                    data["entry"] = json!(e.id);
                    data["version"] = json!(e.version);
                    event(db, "waiting", said_of(e), data)?;
                }
                Ok(())
            })?,
            Decision::Allow => {
                // From here on the request cannot be taken back: a cancel that comes
                // now is told so, instead of being told "canceled" about something
                // that is in main a moment later.
                let begun = store.write(|db| {
                    let n = db.execute(
                        "UPDATE queue SET state='landing', updated=?2 WHERE id=?1 AND state='asking'",
                        params![e.id, now()],
                    )?;
                    Ok(n > 0)
                })?;
                if begun {
                    failpoint("before_land");
                    // The answer is for this candidate on this main. If main is no
                    // longer that commit, the answer is void and we start over.
                    // Main moves and the candidate's ref goes away in one step.
                    let landed =
                        store
                            .git
                            .update_and_drop(MAIN, &candidate, &main, &candidate_ref)?;
                    if landed {
                        failpoint("after_land");
                        store.reconcile()?; // records the landing and marks the entry
                        return Ok(());
                    }
                    if !landed && e.attempts + 1 >= MAX_ATTEMPTS {
                        finish(store, e, "rejected", "main_moved", json!({"attempts": e.attempts + 1}))?;
                    } else if !landed {
                        store.write(|db| {
                            db.execute("UPDATE queue SET state='queued', updated=?2 WHERE id=?1 AND state='landing'", params![e.id, now()])?;
                            Ok(())
                        })?;
                    }
                }
            }
        }
    }
    store.git.delete_ref(&candidate_ref);
    Ok(())
}

/// What the author wrote goes in as written. The kernel's own lines follow
/// as a paragraph of their own, and only the last paragraph is ever read back.
fn landing_message(e: &Entry, v: &Version) -> String {
    let mut text = e.message.trim().to_string();
    if text.is_empty() {
        text = v.title.trim().to_string();
    }
    if text.is_empty() {
        text = format!("aigit: {}", &e.change[..8.min(e.change.len())]);
    }
    text.push_str(&format!(
        "\n\nAigit-Change: {}\nAigit-Version: {}\n",
        e.change, e.version
    ));
    if let Some(labels) = v.labels.as_object() {
        for (k, val) in labels {
            text.push_str(&format!(
                "Aigit-Label: {k}={}\n",
                val.as_str().unwrap_or("")
            ));
        }
    }
    text
}

/// A commit that takes a landing back says which one, where a landing says
/// what it lands.
fn revert_message(e: &Entry, title: &str, landing: &str) -> String {
    let mut text = e.message.trim().to_string();
    if text.is_empty() {
        // Named after the change: the title of its version is only what
        // its author's commit happened to say.
        let what = match title.trim() {
            "" => &e.change[..8.min(e.change.len())],
            title => title,
        };
        text = format!("撤回：{what}");
    }
    text.push_str(&format!("\n\nAigit-Revert: {landing}\n"));
    text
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
fn ask_hook(
    store: &Store,
    e: &Entry,
    v: &Version,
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
    let title: String = store
        .db
        .query_row("SELECT title FROM changes WHERE id=?1", [&e.change], |r| {
            r.get(0)
        })
        .optional()?
        .unwrap_or_default();
    let mut input = json!({
        "stage": "land", "entry": e.id, "attempt": e.attempts + 1,
        "change": {"id": e.change, "title": title, "name": v.who.name, "labels": v.labels},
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
    let stop = || Ok(entry_state(&store.db, e.id)? != "asking");
    let (status, stdout, stderr) = match hook::run(cmd, &scratch, input, limit, &stop)? {
        hook::Ran::Exited {
            status,
            stdout,
            stderr,
        } => (status, stdout, stderr),
        hook::Ran::NoStart(err) => return Ok(Decision::Deny(format!("hook 无法启动：{err}"))),
        hook::Ran::Timeout => return Ok(Decision::Deny("hook 超时".to_string())),
        hook::Ran::Flood => {
            let max = hook::OUTPUT_MAX >> 20;
            return Ok(Decision::Deny(format!("hook 的输出超过 {max} MB，已终止")));
        }
        hook::Ran::Stopped => return Ok(Decision::Canceled),
    };
    if let Ok(Value::Object(reply)) = serde_json::from_str::<Value>(stdout.trim()) {
        let why = reply
            .get("reason")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        match reply.get("decision").and_then(Value::as_str) {
            Some("allow") if status.success() => return Ok(Decision::Allow),
            Some("deny") => return Ok(Decision::Deny(why)),
            Some("pending") => return Ok(Decision::Pending(why)),
            _ => {}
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
    Ok(Decision::Deny(hook::tail(&why, 4000)))
}
