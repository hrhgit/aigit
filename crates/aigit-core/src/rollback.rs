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
use crate::queue::{Made, entry_json};
use crate::store::{Store, event, now};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};

/// The line on a commit that puts main back, naming the commit it goes back to.
pub const TRAILER: &str = "Aigit-Rollback";

fn short(id: &str) -> &str {
    &id[..12.min(id.len())]
}

/// Ask for main to be put back to `to`, which has to be on main's
/// first-parent line. Main as it is now is noted: what lands after that is
/// left alone.
pub fn enqueue(store: &Store, to: &str, message: &str) -> Result<Value> {
    let main = store.reconcile()?;
    let Some(target) = store.git.rev(to)? else {
        return err("not_found", format!("没有提交 {to}"));
    };
    if target == main {
        return err("empty", "主干就在这个提交上，没有要退的");
    }
    // On the line when it is the first parent of the oldest commit after it.
    let line = store.git.log_first_parent(Some(&target), &main)?;
    if line.first().and_then(|c| c.parent.as_deref()) != Some(target.as_str()) {
        let text = format!(
            "{} 不在主干的第一父提交这条线上，主干退不到那里",
            short(&target)
        );
        return Err(Error::new("not_on_main", text).with(json!({"to": target, "main": main})));
    }
    let id = store.write(|db| {
        db.execute(
            "INSERT INTO queue(change_id, version, message, state, enqueued, updated)
             VALUES('', '', ?1, 'queued', ?2, ?2)",
            params![message, now()],
        )?;
        let id = db.last_insert_rowid();
        store.durable_entry(id)?;
        db.execute(
            "INSERT INTO rollbacks(entry, target, upto) VALUES(?1, ?2, ?3)",
            params![id, target, main],
        )?;
        let data = json!({"entry": id, "version": "", "to": target, "upto": main});
        event(db, "enqueued", None, data)?;
        Ok(id)
    })?;
    entry_json(&store.db, id)?.ok_or_else(|| Error::new("db", "刚写入的排队记录不见了"))
}

/// A request to put main back: to which commit, and main when it was asked.
pub(crate) struct Back {
    pub target: String,
    pub upto: String,
}

pub(crate) fn of(db: &Connection, entry: i64) -> Result<Option<Back>> {
    Ok(db
        .query_row(
            "SELECT target, upto FROM rollbacks WHERE entry=?1",
            [entry],
            |r| {
                Ok(Back {
                    target: r.get(0)?,
                    upto: r.get(1)?,
                })
            },
        )
        .optional()?)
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
    if !store.git.is_ancestor(&back.target, main).unwrap_or(false) {
        return Ok(Err(("rejected", "missing", detail))); // main was rewritten past it
    }
    // The landings in that stretch that are still in effect.
    let mut landings = vec![];
    for c in store.git.log_first_parent(Some(&back.target), &back.upto)? {
        if trailers(&c.message, "Aigit-Version").is_empty() {
            continue;
        }
        let live: bool = store.db.query_row(
            "SELECT EXISTS(SELECT 1 FROM landings WHERE main_commit=?1
               AND main_commit NOT IN (SELECT landing FROM reverted))",
            [&c.id],
            |r| r.get(0),
        )?;
        if live {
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
    let mut text = message.trim().to_string();
    if text.is_empty() {
        let subject = store.git.commit_info(&back.target)?.subject().to_string();
        text = format!("退回到 {}：{subject}", short(&back.target));
    }
    text.push_str(&format!("\n\n{TRAILER}: {}\n", back.target));
    for landing in &landings {
        text.push_str(&format!("Aigit-Revert: {landing}\n"));
    }
    let extra = json!({"reverts": null, "to": back.target, "landings": landings});
    Ok(Ok(Made {
        merged,
        message: text,
        who: store.git.ident(),
        extra,
        always: true,
    }))
}
