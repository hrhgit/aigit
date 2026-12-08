//! What a request comes to on main as it is now: a version landed, a
//! landing taken back, main put back to a commit (`rollback.rs`).
use super::rollback;
use super::runner::{Entry, finish, try_land};
use super::{IN_LINE, listed, title};
use crate::conflict::{self, Latest};
use crate::error::Result;
use crate::git::Merge;
use crate::message;
use crate::names::{self, Who};
use crate::store::{Store, one, parsed, row};
use rusqlite::{Connection, params};
use serde_json::{Value, json};

pub(super) struct Version {
    pub(super) latest: Latest,
    pub(super) who: Who,
    pub(super) title: String,
    pub(super) labels: Value,
}

impl Version {
    /// The version entry `e` asks for, as it was published; none when this
    /// center does not know it.
    fn read(db: &Connection, e: &Entry) -> Result<Option<Version>> {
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
        let found = row::<VersionRow>(db, sql, [&e.version])?;
        Ok(found.map(
            |(seq, tree, base, name, email, machine, machine_id, agent, title, labels)| Version {
                latest: Latest {
                    change: e.change.clone(),
                    version: e.version.clone(),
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
            },
        ))
    }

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
            labels: json!({}),
        }
    }
}

/// Take up queued entry `id`: make what it asks for on main as it is now,
/// and go on to ask about it and land it (`runner::try_land`), or end it.
pub(super) fn step(store: &Store, id: i64) -> Result<()> {
    let (main, _) = store.record_main()?;
    let db = &store.db;
    let sql = "SELECT change_id, version, message, attempts, COALESCE(files, 0) FROM queue
               WHERE id=?1 AND state='queued'";
    let Some(e) = Entry::read(db, sql, id)? else {
        return Ok(()); // landed or canceled meanwhile
    };
    let main_tree = store.git.tree_of(&main)?;
    let on = On {
        main: &main,
        tree: &main_tree,
    };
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
    let version = Version::read(db, &e)?;
    match reverts {
        None => land_version(store, &e, version, on),
        Some((landing, who)) => {
            let who = who.and_then(|s| Who::from_json(&parsed(s)));
            take_back(store, &e, &landing, initiator(store, who), version, on)
        }
    }
}

/// Main as it is now, and its tree.
#[derive(Clone, Copy)]
struct On<'a> {
    main: &'a str,
    tree: &'a str,
}

/// Who asked for a request that is about no one version: as the request
/// said, or this center's own name.
pub(super) fn initiator(store: &Store, said: Option<Who>) -> Who {
    said.unwrap_or_else(|| {
        names::local_who(store, &store.git).unwrap_or_else(|_| Who::from_ident(store.git.ident()))
    })
}

/// A request to land a version: merged onto main by the one rule.
fn land_version(store: &Store, e: &Entry, version: Option<Version>, on: On) -> Result<()> {
    let Some(v) = version else {
        return finish(store, e, "rejected", "missing", Value::Null);
    };
    if let Some(newer) = newer_than(&store.db, e, v.latest.seq)? {
        return finish(store, e, "canceled", "replaced", newer);
    }
    let merged = conflict::merge_onto(store, &v.latest, on.tree)?;
    // Named as the candidate is made: what this landing changes on main
    // as it is now, not what the version holds since its first base.
    let changed = match e.files > 0 && merged.clean() {
        true => store.changed_paths(on.tree, &merged.tree)?,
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
    try_land(store, e, &v, on.main, on.tree, made)
}

/// A request to take `landing` back out of main, asked for by `who`.
fn take_back(
    store: &Store,
    e: &Entry,
    landing: &str,
    who: Who,
    version: Option<Version>,
    on: On,
) -> Result<()> {
    let db = &store.db;
    // Main's history says what is in effect. A landing that is no longer on
    // it, or that was taken back already, leaves nothing to undo.
    let sql =
        "SELECT EXISTS(SELECT 1 FROM reverted WHERE landing=?1) FROM landings WHERE main_commit=?1";
    let detail = json!({"main": on.main, "reverts": landing});
    match one(db, sql, [landing])? {
        None => return finish(store, e, "rejected", "missing", detail),
        Some(true) => return finish(store, e, "noop", "empty", detail),
        Some(false) => {}
    }
    let landed = store.git.commit_info(landing)?;
    // Taking a landing back needs main's history only: the version it came
    // from may not be known here (a center put back from a copy).
    let v = version.unwrap_or_else(|| {
        let landed_who = names::from_commit(&landed.author, &landed.message);
        let base = landed.parents.first().cloned().unwrap_or_default();
        Version::bare(e, base, landed_who)
    });
    let before = crate::dropped::before(store, &landed.parents)?;
    // What the landing did, the other way round, onto main as it is now.
    let made = Made {
        merged: store.merge3(&landed.tree, &before, on.tree)?,
        message: message::revert(&e.message, &e.change, &title(db, &e.change)?, landing, &who),
        who,
        extra: json!({"reverts": landing}),
        // A landing whose changes are out of main already (undone by hand)
        // is still taken back by a commit that says so, if one with no
        // changes: main's history is what says that the change is open again.
        always: true,
    };
    try_land(store, e, &v, on.main, on.tree, made)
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
