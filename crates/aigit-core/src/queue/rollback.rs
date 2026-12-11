//! Putting main back to what an earlier commit had (`kind = 'rollback'`):
//! what happened on main's first-parent line after `target` up to `upto` is
//! undone by one new commit on main.
use crate::error::Result;
use crate::message::{CommitKind, CommitTrailers};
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
    if store.meta(crate::store::TRUNK_MAIN)?.as_deref() == Some(main)
        && let Some(cl) = crate::store::landings::commit_landing(&store.db, commit)?
    {
        return Ok(cl.on_first_parent);
    }
    if store
        .git
        .first_parent_dist_from(main, commit, 512)?
        .is_some()
    {
        return Ok(true);
    }
    store.git.is_first_parent_ancestor(commit, main)
}

/// A rollback request's target commit, pinned `upto` commit, and initiator.
pub(crate) struct Back {
    pub target: String,
    pub upto: String,
    pub who: Option<Who>,
    pub intent: Option<String>,
}

/// How the request ends without a candidate: `(outcome, reason, detail)`.
pub(crate) type Ended = (&'static str, &'static str, Value);

/// Build the rollback candidate's tree and message on `main`.
/// Conflict and `noop` checks are handled uniformly in `candidate::build`.
pub(crate) fn make(
    store: &Store,
    message: &str,
    back: &Back,
    main: &str,
    main_tree: &str,
) -> Result<std::result::Result<Made, Ended>> {
    for end in [&back.target, &back.upto] {
        if !on_main_line(store, end, main).unwrap_or(false) {
            let detail = json!({
                "main": main,
                "to": back.target,
                "upto": back.upto,
                "message": "主干上已经没有它说的那个提交了",
                "infra": true,
            });
            return Ok(Err(("rejected", "missing", detail)));
        }
    }
    let mut landings = vec![];
    for c in store.git.range_commits(Some(&back.target), &back.upto)? {
        if !matches!(
            CommitTrailers::parse(&c.message).into_kind(),
            CommitKind::Landing { .. }
        ) {
            continue;
        }
        if store.is_live_landing(&c.id)? {
            landings.push(c.id);
        }
    }
    let upto_tree = store.git.tree_of(&back.upto)?;
    let target_tree = store.git.tree_of(&back.target)?;
    let merged = store.merge3(&upto_tree, &target_tree, main_tree)?;
    let always = !landings.is_empty();
    let who = super::candidate::initiator(store, back.who.clone());
    let text = if merged.clean() && (merged.tree != main_tree || always) {
        let subject = match message.trim().is_empty() {
            true => store.git.commit_info(&back.target)?.subject().to_string(),
            false => String::new(),
        };
        crate::message::rollback(
            message,
            &back.target,
            &back.upto,
            &subject,
            &landings,
            back.intent.as_deref(),
            &who,
        )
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
