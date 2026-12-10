//! Putting main back to what an earlier commit had (`kind = 'rollback'`):
//! what happened on main's first-parent line after `target` up to `upto` is
//! undone by one new commit on main.
use crate::error::Result;
use crate::git::trailers;
use crate::message::trailers as trailer_keys;
use crate::names::Who;
use crate::queue::Made;
use crate::store::Store;
use serde_json::{Value, json};

pub(crate) fn short(id: &str) -> &str {
    &id[..12.min(id.len())]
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
pub(crate) fn make(
    store: &Store,
    message: &str,
    back: &Back,
    main: &str,
    main_tree: &str,
) -> Result<std::result::Result<Made, Ended>> {
    let detail = json!({"main": main, "to": back.target});
    for end in [&back.target, &back.upto] {
        if !store.git.is_ancestor(end, main).unwrap_or(false) {
            let mut detail = detail;
            detail["upto"] = json!(back.upto);
            detail["message"] = json!("主干上已经没有它说的那个提交了");
            detail["infra"] = json!(true);
            return Ok(Err(("rejected", "missing", detail)));
        }
    }
    let mut landings = vec![];
    for c in store.git.log_first_parent(Some(&back.target), &back.upto)? {
        if trailers(&c.message, trailer_keys::VERSION).is_empty() {
            continue;
        }
        if store.is_live_landing(&c.id)? {
            landings.push(c.id);
        }
    }
    let upto_tree = store.git.tree_of(&back.upto)?;
    let target_tree = store.git.tree_of(&back.target)?;
    let merged = store.merge3(&upto_tree, &target_tree, main_tree)?;
    if !merged.clean() {
        let detail = json!({
            "paths": merged.conflicts,
            "main": main,
            "to": back.target,
            "message": "后来的落地改过同一处，反过来并不上。主干没动",
        });
        return Ok(Err(("rejected", "conflict", detail)));
    }
    if merged.tree == main_tree && landings.is_empty() {
        return Ok(Err(("noop", "empty", detail)));
    }
    let subject = match message.trim().is_empty() {
        true => store.git.commit_info(&back.target)?.subject().to_string(),
        false => String::new(),
    };
    let who = super::candidate::initiator(store, back.who.clone());
    let text =
        crate::message::rollback(message, &back.target, &back.upto, &subject, &landings, &who);
    Ok(Ok(Made {
        merged,
        message: text,
        who,
        always: true,
    }))
}
