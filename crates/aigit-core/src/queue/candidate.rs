//! What a request comes to on main as it is now: a version landed, a
//! landing taken back, main put back to a commit (`rollback.rs`).
use super::order::newer_than;
use super::rollback;
use super::runner::{Entry, finish, try_land};
use super::{Kind, title};
use crate::error::{Result, err};
use crate::git::Merge;
use crate::merges;
use crate::message;
use crate::names::{self, Who};
use crate::publish::VersionSnap;
use crate::store::{Store, one, parsed, row};
use rusqlite::Connection;
use serde_json::{Value, json};

pub(super) struct Version {
    pub(super) latest: VersionSnap,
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
                latest: VersionSnap {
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
            latest: VersionSnap {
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
    let sql = "SELECT change_id, version, message, attempts, COALESCE(files, 0), kind FROM queue
               WHERE id=?1 AND state='queued'";
    let Some(e) = Entry::read(db, sql, id)? else {
        return Ok(()); // landed or canceled meanwhile
    };
    let main_tree = store.git.tree_of(&main)?;
    let on = On {
        main: &main,
        tree: &main_tree,
    };
    match e.kind {
        Kind::Land => {
            let version = Version::read(db, &e)?;
            land_version(store, &e, version, on)
        }
        Kind::Revert => {
            let Some((landing, who)): Option<(String, Option<String>)> =
                row(db, "SELECT landing, who FROM reverts WHERE entry=?1", [id])?
            else {
                return err("db", format!("排队记录 {id} 缺少撤回信息"));
            };
            let version = Version::read(db, &e)?;
            let who = who.and_then(|s| Who::from_json(&parsed(s)));
            take_back(store, &e, &landing, initiator(store, who), version, on)
        }
        Kind::Rollback => {
            let Some(back) = rollback::of(db, id)? else {
                return err("db", format!("排队记录 {id} 缺少退回信息"));
            };
            // Put main back to a commit (`rollback.rs`): its candidate is made
            // there; the rest goes as for any other.
            let made = match rollback::make(store, &e.message, &back, &main, &main_tree)? {
                Ok(made) => made,
                Err((state, reason, detail)) => return finish(store, &e, state, reason, detail),
            };
            // About no one change and no version: the hook is told what it puts back.
            let v = Version::bare(&e, back.upto, made.who.clone());
            try_land(store, &e, &v, &main, &main_tree, made)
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
        let detail = json!({"message": "中心里已经没有这个版本了", "infra": true});
        return finish(store, e, "rejected", "missing", detail);
    };
    // A newer version landed meanwhile, from main's history (`order.rs`).
    if let Some(newer) = newer_than(&store.db, &e.change, Some(e.id), v.latest.seq)? {
        return finish(store, e, "canceled", "replaced", newer);
    }
    let merged = merges::merge_onto(store, &v.latest, on.tree)?;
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
        None => {
            let mut missing = detail;
            missing["message"] = json!("主干上已经没有它说的那个提交了");
            missing["infra"] = json!(true);
            return finish(store, e, "rejected", "missing", missing);
        }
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
