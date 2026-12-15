//! Putting main back to what an earlier commit had (`kind = 'rollback'`):
//! what happened on main's first-parent line after `target` up to `upto` is
//! undone by one new commit on main.
use crate::error::Result;
use crate::merges::MergeBatch;
use crate::names::Who;
use crate::queue::Made;
use crate::store::Store;
use serde_json::{Value, json};

pub(crate) fn short(id: &str) -> &str {
    &id[..12.min(id.len())]
}

/// Whether `commit` lies on `main`'s first-parent line (main's history).
/// Shared by `enqueue_rollback` and `rollback::make`.
pub(crate) fn on_main_line(store: &Store, commit: &str, main: &str) -> Result<bool> {
    if commit == main {
        return Ok(true);
    }
    if store.meta(crate::store::TRUNK_MAIN)?.as_deref() == Some(main) {
        return Ok(
            crate::store::landings::trunk_position(&store.db, commit)?.is_some_and(|(_, fp)| fp)
        );
    }
    store.git.is_first_parent_ancestor(commit, main)
}

/// A rollback request's target commit, pinned `upto` commit, and initiator.
pub(crate) struct Back {
    pub target: String,
    pub upto: String,
    pub who: Option<Who>,
}

/// How the request ends without a candidate: `(outcome, reason, detail)`.
pub(crate) type Ended = (&'static str, &'static str, Value);

/// Build the rollback candidate's tree and message on `main`.
/// Conflict and `noop` checks are handled uniformly in `candidate::evaluate`.
pub(crate) fn make(
    store: &Store,
    message: &str,
    back: &Back,
    main: &str,
    main_tree: &str,
    verified: Option<&str>,
    batch: &mut MergeBatch,
) -> Result<std::result::Result<Made, Ended>> {
    let Some(landings) = rollback_landings(store, back, main)? else {
        let detail = json!({
            "main": main, "to": back.target, "upto": back.upto,
            "message": "主干上已经没有它说的那个提交了", "infra": true,
        });
        return Ok(Err(("rejected", "missing", detail)));
    };
    let upto_tree = store.git.tree_of(&back.upto)?;
    let target_tree = store.git.tree_of(&back.target)?;
    let merged = store.merge_with_known_tree_batched(
        &upto_tree,
        &target_tree,
        main_tree,
        verified,
        batch,
    )?;
    let always = !landings.is_empty();
    let who = super::candidate::initiator(store, back.who.clone());
    let text = if merged.clean() && (merged.tree != main_tree || always) {
        let subject = match message.trim().is_empty() {
            true => store.git.commit_info(&back.target)?.subject().to_string(),
            false => String::new(),
        };
        crate::message::rollback(message, &back.target, &back.upto, &subject, &landings, &who)
    } else {
        String::new()
    };
    Ok(Ok(Made {
        merged,
        message: text,
        who,
        always,
    }))
}

fn rollback_landings(store: &Store, back: &Back, main: &str) -> Result<Option<Vec<String>>> {
    if store.meta(crate::store::TRUNK_MAIN)?.as_deref() == Some(main) {
        let pos = |sha| crate::store::landings::trunk_position(&store.db, sha);
        let (Some((from, true)), Some((to, true))) = (pos(&back.target)?, pos(&back.upto)?) else {
            return Ok(None);
        };
        return crate::store::landings::live_between_steps(&store.db, from, to).map(Some);
    }
    // The caller may still be settling a different main. Keep Git's own
    // membership/error result until the index has caught up to that snapshot.
    for end in [&back.target, &back.upto] {
        if !store.git.is_first_parent_ancestor(end, main)? {
            return Ok(None);
        }
    }
    let mut commits = Vec::new();
    for c in store.git.range_commits(Some(&back.target), &back.upto)? {
        if store.is_live_landing(&c.id)? {
            commits.push(c.id);
        }
    }
    Ok(Some(commits))
}
