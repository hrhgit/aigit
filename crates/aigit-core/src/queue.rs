//! Duties 3 and 4: queue, ask the hook, land atomically.
//!
//! Entries are handled one at a time by a single runner (a file lock makes
//! sure of that). The runner is an ordinary short-lived process: whoever
//! enqueues starts one, and it exits when the queue is empty.
use crate::conflict::{self, Latest};
use crate::error::{Error, Result, err};
use crate::git::Ident;
use crate::platform;
use crate::store::{Store, event, failpoint, now, test_pause};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};
use std::fs::{self, File, TryLockError};
use std::time::{Duration, Instant};

/// How often a candidate may be rebuilt because main moved under it.
const MAX_ATTEMPTS: i64 = 20;

fn parse(text: String) -> Value {
    serde_json::from_str(&text).unwrap_or(Value::Null)
}

pub fn entry_json(db: &Connection, id: i64) -> Result<Option<Value>> {
    Ok(db
        .query_row(
            "SELECT id, change_id, version, message, state, reason, detail, candidate, main_at, attempts, enqueued, updated
             FROM queue WHERE id=?1",
            [id],
            |r| {
                Ok(json!({
                    "entry": r.get::<_, i64>(0)?, "change": r.get::<_, String>(1)?, "version": r.get::<_, String>(2)?,
                    "message": r.get::<_, String>(3)?, "state": r.get::<_, String>(4)?, "reason": r.get::<_, String>(5)?,
                    "detail": parse(r.get(6)?), "candidate": r.get::<_, Option<String>>(7)?,
                    "main_at": r.get::<_, Option<String>>(8)?, "attempts": r.get::<_, i64>(9)?,
                    "enqueued": r.get::<_, i64>(10)?, "updated": r.get::<_, i64>(11)?,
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
            "SELECT id, version, state FROM queue WHERE change_id=?1 AND state IN ('queued', 'asking', 'landing', 'waiting') ORDER BY id",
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
pub fn has_work(store: &Store) -> Result<bool> {
    Ok(next_queued(&store.db)?.is_some())
}

/// The main branch may be checked out in a work tree. Moving a branch under
/// a checkout needs that checkout's cooperation; how that is done is the
/// work-directory side's business, so the queue only says when.
pub trait MainCheckout {
    /// Right before main is moved: make the checkout of main stay where it is.
    fn park(&mut self, store: &Store) -> Result<()>;
    /// Bring parked checkouts to main. Asked for when a runner starts, when
    /// the queue is empty, and now and then while it is not.
    fn follow(&mut self, store: &Store);
}

/// While requests keep coming, checkouts of main are brought along this
/// often, not after every landing: it takes a pass over all their files, and
/// everyone in line would wait for it each time.
const FOLLOW_EVERY: Duration = Duration::from_secs(1);

/// For a center nobody has checked out.
pub struct NoCheckout;

impl MainCheckout for NoCheckout {
    fn park(&mut self, _: &Store) -> Result<()> {
        Ok(())
    }
    fn follow(&mut self, _: &Store) {}
}

/// Process the queue until it is empty. Only one runner works at a time; a
/// second one returns at once.
pub fn run(store: &Store, view: &mut dyn MainCheckout) -> Result<Value> {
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
        if store.reconcile().is_ok() {
            view.follow(store); // a runner that died may have left a checkout parked
        }
        let mut followed = Instant::now();
        let mut cost = Duration::ZERO;
        while let Some(id) = next_queued(&store.db)? {
            if let Err(e) = step(store, id, view) {
                give_up(store, id, &e)?;
            }
            processed += 1;
            // Rarer still when following is slow: at most a tenth of the time goes to it.
            if followed.elapsed() >= FOLLOW_EVERY.max(cost * 10) {
                let start = Instant::now();
                view.follow(store);
                cost = start.elapsed();
                followed = Instant::now();
            }
        }
        view.follow(store);
        drop(lock);
        // Someone may have enqueued while we were letting go and found the lock taken.
        if next_queued(&store.db)?.is_none() {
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
            event(db, state, Some(&e.change), data)?;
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
    let detail = json!({"message": error.message, "code": error.code});
    finish(store, &e, "rejected", "error", detail)
}

fn step(store: &Store, id: i64, view: &mut dyn MainCheckout) -> Result<()> {
    let main = store.reconcile()?;
    let db = &store.db;
    let entry = db
        .query_row("SELECT change_id, version, message, attempts FROM queue WHERE id=?1 AND state='queued'", [id], |r| {
            Ok(Entry { id, change: r.get(0)?, version: r.get(1)?, message: r.get(2)?, attempts: r.get(3)? })
        })
        .optional()?;
    let Some(e) = entry else { return Ok(()) }; // landed or canceled meanwhile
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
    let Some(v) = version else {
        return finish(store, &e, "rejected", "missing", Value::Null);
    };

    let main_tree = store.git.tree_of(&main)?;
    let merged = conflict::merge_onto(store, &v.latest, &main_tree)?;
    if !merged.clean() {
        return finish(
            store,
            &e,
            "rejected",
            "conflict",
            json!({"paths": merged.conflicts, "main": main}),
        );
    }
    if merged.tree == main_tree {
        return finish(store, &e, "noop", "empty", json!({"main": main}));
    }
    let candidate = store.git.commit_tree(
        &merged.tree,
        &[&main],
        &landing_message(&e, &v),
        &v.who,
        now(),
    )?;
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
            event(db, "candidate", Some(&e.change), data)?;
        }
        Ok(n > 0)
    })?;
    if claimed {
        failpoint("after_candidate");
        match ask_hook(store, &e, &v, &main, &candidate, [&main_tree, &merged.tree])? {
            Decision::Canceled => {}
            Decision::Deny(why) => finish(store, &e, "rejected", "hook", json!({"message": why, "candidate": candidate}))?,
            Decision::Pending(why) => store.write(|db| {
                let n = db.execute(
                    "UPDATE queue SET state='waiting', reason='hook', detail=?2, updated=?3 WHERE id=?1 AND state='asking'",
                    params![e.id, json!({"message": why}).to_string(), now()],
                )?;
                if n > 0 {
                    event(db, "waiting", Some(&e.change), json!({"entry": e.id, "version": e.version, "message": why}))?;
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
                    view.park(store)?;
                    let landed = store.git.update_ref(&store.main_ref(), &candidate, Some(&main))?;
                    if landed {
                        failpoint("after_land");
                        store.reconcile()?; // records the landing and marks the entry
                    }
                    if !landed && e.attempts + 1 >= MAX_ATTEMPTS {
                        finish(store, &e, "rejected", "main_moved", json!({"attempts": e.attempts + 1}))?;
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

/// More output than this from a hook, and it is stopped and counted as a refusal.
const HOOK_OUTPUT_MAX: u64 = 4 << 20;

enum Decision {
    Allow,
    Deny(String),
    Pending(String),
    Canceled,
}

/// Ask `hooks/pre-land` about one exact candidate, which turns the tree of
/// main (`trees[0]`) into `trees[1]`. No hook: allow. Timeout, crash, or
/// failure to start: deny.
fn ask_hook(
    store: &Store,
    e: &Entry,
    v: &Version,
    main: &str,
    candidate: &str,
    trees: [&str; 2],
) -> Result<Decision> {
    let Some(hook) = platform::find_hook(&store.dir.join("hooks"), "pre-land") else {
        return Ok(Decision::Allow);
    };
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
    let input = json!({
        "stage": "land", "entry": e.id, "attempt": e.attempts + 1,
        "change": {"id": e.change, "title": title, "name": v.who.name, "labels": v.labels},
        "version": e.version, "base": v.latest.base, "main": main,
        "candidate": candidate, "tree": tree, "paths": paths,
    });
    let file = |ext: &str| store.dir.join(format!("hook-{}.{ext}", e.id));
    let (inp, out, errf) = (file("in"), file("out"), file("err"));
    fs::write(&inp, input.to_string())?;
    let mut cmd = platform::hook_command(&hook);
    cmd.current_dir(&store.dir)
        .env("GIT_DIR", &store.git.common)
        .env("AIGIT_DIR", &store.dir)
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .stdin(File::open(&inp)?)
        .stdout(File::create(&out)?)
        .stderr(File::create(&errf)?);
    platform::own_group(&mut cmd);
    let cleanup = || {
        for p in [&inp, &out, &errf] {
            let _ = fs::remove_file(p);
        }
    };
    let spawned = cmd.spawn();
    drop(cmd); // it holds the three files open
    let mut child = match spawned {
        Ok(c) => c,
        Err(err) => {
            cleanup();
            return Ok(Decision::Deny(format!("hook 无法启动：{err}")));
        }
    };
    let too_much = || {
        let size = |p: &std::path::PathBuf| fs::metadata(p).map(|m| m.len()).unwrap_or(0);
        size(&out) + size(&errf) > HOOK_OUTPUT_MAX
    };
    let flood = || {
        Decision::Deny(format!(
            "hook 的输出超过 {} MB，已终止",
            HOOK_OUTPUT_MAX >> 20
        ))
    };
    let deadline = Instant::now() + store.config_secs("aigit.hookTimeout", 3600);
    let mut ticks = 0u32;
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if Instant::now() >= deadline {
            platform::kill_tree(&mut child);
            cleanup();
            return Ok(Decision::Deny("hook 超时".to_string()));
        }
        if too_much() {
            platform::kill_tree(&mut child);
            cleanup();
            return Ok(flood());
        }
        ticks += 1;
        if ticks.is_multiple_of(10) && entry_state(&store.db, e.id)? != "asking" {
            platform::kill_tree(&mut child);
            cleanup();
            return Ok(Decision::Canceled);
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    if too_much() {
        cleanup();
        return Ok(flood());
    }
    let stdout = fs::read_to_string(&out).unwrap_or_default();
    let stderr = fs::read_to_string(&errf).unwrap_or_default();
    cleanup();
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
    let tail: String = why
        .chars()
        .rev()
        .take(4000)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    Ok(Decision::Deny(tail))
}
