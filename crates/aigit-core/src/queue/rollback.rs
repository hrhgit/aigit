//! Putting main back to what an earlier commit had (docs/core/merge.md,
//! "退回到某个提交"): what happened on main's first-parent line after that
//! commit, up to main as it was when asked, is undone by one new commit on
//! main. History is kept, and the directories that took the dropped
//! landings in lose them too when they next take main in.
//!
//! It is a request in the queue like a revert, and goes the same way: a
//! candidate on main as it is now, the hook, main moved only from where it
//! was. The commit names every landing it takes back (`Aigit-Revert`), so
//! reading main records them as taken back the way it does for one revert.
use crate::error::{Error, Result, err};
use crate::git::trailers;
use crate::names::{self, Who};
use crate::queue::{Asked, Kind, Made, add};
use crate::store::{Store, event, parsed, row};
use rusqlite::{Connection, params};
use serde_json::{Value, json};

/// The line on a commit that puts main back, naming the commit it goes back to.
pub const TRAILER: &str = "Aigit-Rollback";

pub(crate) fn short(id: &str) -> &str {
    &id[..12.min(id.len())]
}

/// Validated git-side facts for a `revert --to` rollback, prepared outside
/// SQLite's write lock.
pub(crate) struct PreparedRollback {
    pub target: String,
    pub main: String,
    pub message: String,
    pub who_text: String,
    pub request_id: Option<String>,
}

/// What a request to put main back says besides where to: main as whoever
/// asked saw it (`upto`, optional), its text, who asked, its number.
pub(crate) struct RollbackAsk<'a> {
    pub upto: Option<&'a str>,
    pub message: &'a str,
    pub who: Option<Who>,
    pub request_id: Option<&'a str>,
}

/// Phase 1 of `rollback::enqueue`: reconcile main, check it is still main
/// as whoever asked saw it (when the request says, `upto`: so that what is
/// put back is only what they saw), check `to` is on main's first-parent
/// line, and resolve the initiator (`who`, defaulting to local).
pub(crate) fn prepare_enqueue(
    store: &Store,
    to: &str,
    ask: RollbackAsk,
) -> Result<PreparedRollback> {
    let main = store.reconcile()?;
    if let Some(upto) = ask.upto
        && store.git.rev(upto)?.as_deref() != Some(main.as_str())
    {
        let text = format!(
            "主干已经不在 {}，在 {}：退回会把请求时没看到的落地也退掉",
            short(upto),
            short(&main)
        );
        return Err(Error::new("main_moved", text).with(json!({"upto": upto, "main": main})));
    }
    let Some(target) = store.git.rev(to)? else {
        return err("not_found", format!("没有提交 {to}"));
    };
    if target == main {
        return err("empty", "主干就在这个提交上，没有要退的");
    }
    // On the line when it is the first parent of the oldest commit after it.
    // One that main does not have at all is told without reading main's
    // whole history for it.
    let on_line = store.git.is_ancestor(&target, &main)? && {
        let line = store.git.log_first_parent(Some(&target), &main)?;
        line.first().and_then(|c| c.parent.as_deref()) == Some(target.as_str())
    };
    if !on_line {
        let at = short(&target);
        let text = format!("{at} 不在主干的第一父提交这条线上，主干退不到那里");
        return Err(Error::new("not_on_main", text).with(json!({"to": target, "main": main})));
    }
    let initiator = match ask.who {
        Some(w) => w,
        None => names::local_who(store, &store.git)?,
    };
    Ok(PreparedRollback {
        target,
        main,
        message: ask.message.to_string(),
        who_text: initiator.to_json().to_string(),
        request_id: ask.request_id.map(str::to_string),
    })
}

/// Phase 2 of `rollback::enqueue`: pure-SQLite write transaction.
pub(crate) fn commit_enqueue(db: &Connection, p: &PreparedRollback) -> Result<i64> {
    let asked = Asked {
        message: &p.message,
        files: 0,
        request_id: p.request_id.as_deref(),
    };
    let id = add(db, Kind::Rollback, "", "", asked)?;
    let sql = "INSERT INTO rollbacks(entry, target, upto, who) VALUES(?1, ?2, ?3, ?4)";
    db.execute(sql, params![id, p.target, p.main, p.who_text])?;
    let data = json!({"entry": id, "version": "", "to": p.target, "upto": p.main,
                      "request_id": p.request_id});
    event(db, "enqueued", None, data)?;
    Ok(id)
}

/// A request to put main back: to which commit, and main when it was asked.
pub(crate) struct Back {
    pub target: String,
    pub upto: String,
    pub who: Option<Who>,
}

pub(crate) fn of(db: &Connection, entry: i64) -> Result<Option<Back>> {
    let sql = "SELECT target, upto, who FROM rollbacks WHERE entry=?1";
    Ok(
        row::<(String, String, Option<String>)>(db, sql, [entry])?.map(|(target, upto, who)| {
            Back {
                target,
                upto,
                who: who.and_then(|s| Who::from_json(&parsed(s))),
            }
        }),
    )
}

/// How the request ends without a candidate: state, reason, detail.
pub(crate) type Ended = (&'static str, &'static str, Value);

/// The candidate's content and message on main as it is now: the
/// difference from `upto` back to `target`, merged onto main. What landed
/// since and touched the same lines makes it conflict: nothing is done.
pub(crate) fn make(
    store: &Store,
    message: &str,
    back: &Back,
    main: &str,
    main_tree: &str,
) -> Result<std::result::Result<Made, Ended>> {
    let detail = json!({"main": main, "to": back.target});
    // Main was rewritten or put back with git past the commit to go back to,
    // or past main as it was when asked: what the stretch undoes is no
    // longer what main has. Nothing is guessed; the request goes back.
    for end in [&back.target, &back.upto] {
        if !store.git.is_ancestor(end, main).unwrap_or(false) {
            let mut detail = detail;
            detail["upto"] = json!(back.upto);
            return Ok(Err(("rejected", "missing", detail)));
        }
    }
    // The landings in that stretch that are still in effect.
    let mut landings = vec![];
    for c in store.git.log_first_parent(Some(&back.target), &back.upto)? {
        if trailers(&c.message, "Aigit-Version").is_empty() {
            continue;
        }
        let live = "SELECT 1 FROM landings WHERE main_commit=?1
                    AND main_commit NOT IN (SELECT landing FROM reverted)";
        if crate::store::one::<i64>(&store.db, live, [&c.id])?.is_some() {
            landings.push(c.id);
        }
    }
    let upto_tree = store.git.tree_of(&back.upto)?;
    let target_tree = store.git.tree_of(&back.target)?;
    let merged = store.merge3(&upto_tree, &target_tree, main_tree)?;
    if !merged.clean() {
        let detail = json!({"paths": merged.conflicts, "main": main, "to": back.target});
        return Ok(Err(("rejected", "conflict", detail)));
    }
    if merged.tree == main_tree && landings.is_empty() {
        return Ok(Err(("noop", "empty", detail)));
    }
    // The subject of the commit gone back to, only for a request that gave
    // no message of its own.
    let subject = match message.trim().is_empty() {
        true => store.git.commit_info(&back.target)?.subject().to_string(),
        false => String::new(),
    };
    let who = super::candidate::initiator(store, back.who.clone());
    let text = crate::message::rollback(message, &back.target, &subject, &landings, &who);
    let extra = json!({"reverts": null, "to": back.target, "landings": landings});
    Ok(Ok(Made {
        merged,
        message: text,
        who,
        extra,
        always: true,
    }))
}
