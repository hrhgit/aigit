//! `advance`: move main forward to commits made outside the queue.
//!
//! Main moves in two ways: the queue lands a candidate, or commits made
//! with git come in (the `main` branch or an explicit `advance` request).
//! The rules main follows:
//!
//! - The caller may say which main it saw (`expect.main`). Main that no longer
//!   has it in its history is refused (`changed`), and nothing moves.
//! - Main moves forward along its first-parent line: to the commit itself
//!   when main is its first-parent ancestor; else, when asked (`merge`), to a
//!   merge commit whose first parent is main, made by the one merge rule
//!   (`merges/`). A conflict is refused with the files (`conflict`).
//! - Commits from outside are not landings: any commit in `main..commit` that
//!   carries a landing's trailers is refused (`landing_outside`).
//! - Runs under `queue.lock` held by `request::run_locked`, which performs
//!   the opening reconcile/pass (if main moved), post-op pass, conflict
//!   refresh/catch-up, and durability flush.
use crate::error::{Error, Result, err};
use crate::message::CommitTrailers;
use crate::names::{Who, store_local_who};
use crate::queue;
use crate::request::{LockedOutcome, PostPassReply, expect};
use crate::store::{MAIN, Store, failpoint, now};
use serde_json::json;

/// How often it starts over when an external ref move races `update_ref`.
const TRIES: usize = 5;

/// What an `advance` request asks for.
pub(crate) struct Ask<'a> {
    pub commit: &'a str,
    pub expect_main: Option<&'a str>,
    pub merge: bool,
    pub shared: bool,
    pub message: Option<&'a str>,
    pub who: Option<Who>,
}

pub(crate) fn advance(
    store: &Store,
    ask: &Ask,
    cur_main: &mut String,
    main_moved: &mut bool,
) -> Result<LockedOutcome> {
    if ask.shared && ask.merge {
        return err("usage", "advance 请求里 shared 和 merge 不能同时写");
    }
    let commit = queue::safe_rev(store, ask.commit)?
        .ok_or_else(|| Error::new("not_found", format!("找不到提交 {}", ask.commit)))?;
    // Nonexistent `expect.main` is a mismatch (`changed`), not `not_found`.
    let expect_main_sha = match ask.expect_main {
        Some(raw) => Some((raw, queue::safe_rev(store, raw)?)),
        None => None,
    };

    for attempt in 0..TRIES {
        if attempt > 0 {
            let (m, moved) = store.opening_reconcile_locked()?;
            *cur_main = m;
            *main_moved |= moved;
        }

        if let Some((raw, sha)) = &expect_main_sha {
            let ok = match sha {
                Some(base) => store.git.is_ancestor(base, cur_main)?,
                None => false,
            };
            if !ok {
                let text = format!(
                    "主干已经不在 {} 后面了（中间被退回过），不并：先跟上现在的主干 {}",
                    short(raw),
                    short(cur_main)
                );
                return Err(expect::changed("main", json!(cur_main.as_str()), text));
            }
        }

        if commit == *cur_main {
            return Ok(LockedOutcome::PostPass(PostPassReply::Advance {
                from: cur_main.clone(),
                advanced: false,
                merged: false,
            }));
        }

        let new =
            if ask.shared {
                // Check lockstep first-parent LCA before general `is_ancestor`:
                // fast-forward along the first-parent line stays O(new commits)
                // even on deep histories with colliding commit timestamps.
                let lca = store.git.first_parent_lca(&commit, cur_main)?;
                if lca.as_deref() == Some(commit.as_str()) {
                    return Ok(LockedOutcome::PostPass(PostPassReply::Advance {
                        from: cur_main.clone(),
                        advanced: false,
                        merged: false,
                    }));
                }
                if lca.as_deref() == Some(cur_main.as_str()) {
                    commit.clone()
                } else if store.git.is_ancestor(&commit, cur_main)? {
                    return Ok(LockedOutcome::PostPass(PostPassReply::Advance {
                        from: cur_main.clone(),
                        advanced: false,
                        merged: false,
                    }));
                } else if store.git.is_ancestor(cur_main, &commit)? {
                    commit.clone()
                } else {
                    let text = format!(
                        "提交 {} 不是当前主干 {} 的后代，不推进",
                        short(&commit),
                        short(cur_main)
                    );
                    return Err(Error::new("not_fast_forward", text)
                        .with(json!({"main": cur_main.as_str()})));
                }
            } else {
                if store.git.is_ancestor(&commit, cur_main)? {
                    return Ok(LockedOutcome::PostPass(PostPassReply::Advance {
                        from: cur_main.clone(),
                        advanced: false,
                        merged: false,
                    }));
                }
                outside_only(store, cur_main, &commit)?;
                let continues = store.git.is_first_parent_ancestor(cur_main, &commit)?;
                if continues {
                    commit.clone()
                } else if ask.merge {
                    merged(store, ask, cur_main, &commit)?
                } else {
                    let text = format!(
                        "主干 {} 不在 {} 的第一父提交线上：要并进来请求时写 \"merge\": true",
                        short(cur_main),
                        short(&commit)
                    );
                    return Err(Error::new("not_fast_forward", text)
                        .with(json!({"main": cur_main.as_str()})));
                }
            };

        if store
            .git
            .update_ref(MAIN, &new, Some(cur_main), None)?
            .require_moved(MAIN)?
        {
            failpoint("advance_ref");
            let (after, news2) = store.record_main()?;
            let from = std::mem::replace(cur_main, after);
            *main_moved |= news2;
            return Ok(LockedOutcome::PostPass(PostPassReply::Advance {
                from,
                advanced: true,
                merged: new != commit,
            }));
        }
    }
    err("main_moved", "主干一直在动，没并进去，再请求一次")
}

/// Refuse commits in `main..commit` that carry any landing/revert/rollback trailer:
/// only the queue lands (`CommitTrailers::parse`).
fn outside_only(store: &Store, main: &str, commit: &str) -> Result<()> {
    let range = format!("{main}..{commit}");
    let out = store.git.run(&["log", "-z", "--format=%H%n%B", &range])?;
    let marked: Vec<&str> = out
        .split('\0')
        .filter_map(|rec| {
            let rec = rec.trim_start_matches(['\n', '\r']);
            let (id, message) = rec.split_once('\n')?;
            CommitTrailers::parse(message).has_any.then_some(id)
        })
        .collect();
    if marked.is_empty() {
        return Ok(());
    }
    let shown: Vec<&str> = marked.iter().map(|c| short(c)).collect();
    let text = format!(
        "提交 {} 带着落地的说明行（Aigit-Change、Aigit-Version、Aigit-Revert、Aigit-Rollback、Aigit-Rollback-Upto），落地只能经队列，不并：改掉提交说明再来",
        shown.join("、")
    );
    Err(Error::new("landing_outside", text).with(json!({"commits": marked, "main": main})))
}

/// A merge commit of `main` (first parent) and `commit`, by the one merge rule.
fn merged(store: &Store, ask: &Ask, main: &str, commit: &str) -> Result<String> {
    let Some(fork) = store.git.merge_base(main, commit)? else {
        let text = format!("{} 和主干没有共同的历史，不并", short(commit));
        return Err(Error::new("unrelated", text).with(json!({"main": main})));
    };
    let trees = [fork.as_str(), main, commit].map(|c| store.git.tree_of(c));
    let [fork_tree, main_tree, their_tree] = trees;
    let merged = store.merge3(&fork_tree?, &main_tree?, &their_tree?)?;
    if !merged.clean() {
        let text = format!("{} 和主干冲突，不并", short(commit));
        let data = json!({"paths": merged.conflicts, "main": main});
        return Err(Error::new("conflict", text).with(data));
    }
    let who = match &ask.who {
        Some(who) => who.clone(),
        None => store_local_who(store)?,
    };
    let message = match ask.message.filter(|m| !m.trim().is_empty()) {
        Some(message) => message.to_string(),
        None => format!("并入 {}", short(commit)),
    };
    store
        .git
        .commit_tree(&merged.tree, &[main, commit], &message, &who.ident(), now())
}

fn short(id: &str) -> &str {
    &id[..id.len().min(12)]
}
