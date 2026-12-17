//! `advance`: move main forward to commits made outside the queue or brought in
//! from a shared trunk (`shared: true`).
//!
//! Main moves in two ways: the queue lands a candidate, or commits come in via
//! `advance` (the `main` branch mirror or a shared-trunk sync). The rules:
//!
//! - The caller may say which main it saw (`expect.main`). Main that no longer
//!   has it in its history is refused (`changed`), and nothing moves.
//! - Without `shared`: main moves forward along its first-parent line (to the
//!   commit itself when main is its first-parent ancestor; else, when `merge`
//!   is true, to a merge commit whose first parent is main). Any commit in
//!   `main..commit` carrying landing/revert/rollback trailers is refused
//!   (`landing_outside`).
//! - With `shared: true` (mutually exclusive with `merge: true`): landing/revert
//!   trailers are accepted, and `commit` may be any descendant of `main`
//!   (including when `main` sits on a merge's second parent). Every commit,
//!   tree, and blob in `main..commit` is verified present before `refs/aigit/main`
//!   moves; missing objects fail without moving main.
//! - A shared advance to a full SHA can verify objects before acquiring `queue.lock`.
//!   `request::run_locked` rechecks the source and target under the lock and performs
//!   opening reconcile, post-op `pass_locked`, conflict refresh, and durability
//!   flush. Consequently, when active queue entries land in the post-op pass,
//!   the returned `main` may already be ahead of `commit`.
use crate::error::{Error, Result, err};
use crate::names::{Who, store_local_who};
use crate::queue;
use crate::request::{LockedOutcome, PostPassReply, expect};
use crate::store::{MAIN, MainTransition, Store, failpoint, now};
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

enum Resolved {
    AlreadyIncluded,
    MoveTo(String),
}

/// The queue lock protects decisions about the current main. Verification only
/// reads immutable git objects. Reuse its result under the lock iff both IDs
/// still match after the opening reconcile and pass.
pub(crate) struct PreparedRange {
    from: String,
    to: String,
    descendant: Result<bool>,
}

pub(crate) fn prepare_shared(
    store: &Store,
    req: &serde_json::Value,
) -> Result<Option<PreparedRange>> {
    if req["shared"] != true || req["merge"] == true {
        return Ok(None);
    }
    let Some(to) = req["commit"].as_str().filter(|c| crate::git::is_id(c)) else {
        return Ok(None);
    };
    let Some(from) = store.git.ref_commit(MAIN)? else {
        return Ok(None);
    };
    if from == to {
        return Ok(None);
    }
    let verified = store.read_snapshot(|db| -> Result<Option<(String, Result<bool>)>> {
        if store.meta(crate::store::TRUNK_MAIN)?.as_deref() != Some(from.as_str())
            || crate::store::landings::trunk_position(db, to)?.is_some()
        {
            return Ok(None);
        }
        let Some(to) = queue::safe_rev(store, to)? else {
            return Ok(None);
        };
        let descendant = check_shared_range(store, &from, &to);
        Ok(Some((to, descendant)))
    })?;
    let Some((to, descendant)) = verified else {
        return Ok(None);
    };
    crate::store::test_pause("advance_verified");
    Ok(Some(PreparedRange {
        from,
        to,
        descendant,
    }))
}

pub(crate) fn advance(
    store: &Store,
    ask: &Ask,
    mut prepared: Option<PreparedRange>,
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
            let mut batch = crate::merges::MergeBatch::default();
            let (m, moved) = store.opening_reconcile_locked(&mut batch)?;
            *cur_main = m;
            *main_moved |= moved;
        }
        check_expect_main(store, expect_main_sha.as_ref(), cur_main)?;

        let target = if commit == *cur_main {
            Resolved::AlreadyIncluded
        } else if ask.shared {
            resolve_shared_target(store, cur_main, &commit, prepared.take())?
        } else {
            resolve_outside_target(store, ask, cur_main, &commit)?
        };
        let new = match target {
            Resolved::AlreadyIncluded => {
                return Ok(LockedOutcome::PostPass(PostPassReply::Advance {
                    from: cur_main.clone(),
                    advanced: false,
                    merged: false,
                }));
            }
            Resolved::MoveTo(sha) => sha,
        };
        if store
            .git
            .update_ref(MAIN, &new, Some(cur_main), None)?
            .require_moved(MAIN)?
        {
            failpoint("advance_ref");
            let transition = if ask.shared {
                MainTransition::shared()
            } else {
                MainTransition::normal()
            };
            let (after, news2) = store.record_main_transition(transition)?;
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

fn check_expect_main(
    store: &Store,
    expect_main_sha: Option<&(&str, Option<String>)>,
    cur_main: &str,
) -> Result<()> {
    let Some((raw, sha)) = expect_main_sha else {
        return Ok(());
    };
    let ok = match sha {
        Some(base) => crate::store::landings::trunk_position(&store.db, base)?.is_some(),
        None => false,
    };
    if !ok {
        let text = format!(
            "主干已经不在 {} 后面了（中间被退回过），不并：先跟上现在的主干 {}",
            short(raw),
            short(cur_main)
        );
        return Err(expect::changed("main", json!(cur_main), text));
    }
    Ok(())
}

fn resolve_shared_target(
    store: &Store,
    cur_main: &str,
    commit: &str,
    prepared: Option<PreparedRange>,
) -> Result<Resolved> {
    if crate::store::landings::trunk_position(&store.db, commit)?.is_some() {
        return Ok(Resolved::AlreadyIncluded);
    }
    let descendant = match prepared {
        Some(range) if range.from == cur_main && range.to == commit => range.descendant?,
        _ => check_shared_range(store, cur_main, commit)?,
    };
    if !descendant {
        let text = format!(
            "提交 {} 不是当前主干 {} 的后代，不推进",
            short(commit),
            short(cur_main)
        );
        return Err(Error::new("not_fast_forward", text).with(json!({"main": cur_main})));
    }
    Ok(Resolved::MoveTo(commit.to_string()))
}

fn check_shared_range(store: &Store, cur_main: &str, commit: &str) -> Result<bool> {
    // If all parents are indexed, this candidate can only be a descendant
    // through the current tip itself. In particular an orphan costs one commit,
    // however deep the old trunk. Otherwise the verified range contains an edge
    // from the tip iff it is a fast-forward (including via a second parent).
    let tip = store.git.step_commit(commit)?;
    let mut new_parent = false;
    for parent in &tip.parents {
        if parent != cur_main
            && crate::store::landings::trunk_position(&store.db, parent)?.is_none()
        {
            new_parent = true;
            break;
        }
    }
    if !new_parent && !tip.parents.iter().any(|p| p == cur_main) {
        return Ok(false);
    }
    store.git.verify_range_complete(cur_main, commit)
}

fn resolve_outside_target(
    store: &Store,
    ask: &Ask,
    cur_main: &str,
    commit: &str,
) -> Result<Resolved> {
    if crate::store::landings::trunk_position(&store.db, commit)?.is_some() {
        return Ok(Resolved::AlreadyIncluded);
    }
    let commits = store.git.range_commits(Some(cur_main), commit)?;
    let mut boundary = commit;
    for c in commits.iter().rev() {
        if c.id == boundary {
            boundary = c.parents.first().map_or("", String::as_str);
        }
    }
    let is_fp_ff = boundary == cur_main;
    outside_only(store, &commits, cur_main)?;
    if is_fp_ff {
        return Ok(Resolved::MoveTo(commit.to_string()));
    }
    if ask.merge {
        let merge = merged(store, ask, cur_main, commit)?;
        let mut range = commits;
        range.push(store.git.step_commit(&merge)?);
        store.git.cache_range(cur_main, &merge, range);
        return Ok(Resolved::MoveTo(merge));
    }
    let text = format!(
        "主干 {} 不在 {} 的第一父提交线上：要并进来请求时写 \"merge\": true",
        short(cur_main),
        short(commit)
    );
    Err(Error::new("not_fast_forward", text).with(json!({"main": cur_main})))
}

/// Refuse commits in `main..commit` that carry any landing/revert/rollback trailer:
/// only the queue lands (`CommitTrailers::parse`). Reports offending commits in
/// newest-first order matching `git log` / `6a1fab4bd~1` (R-44), and reuses the
/// cached `step_batches` walk on first-parent fast-forward (R-38).
fn outside_only(store: &Store, commits: &[crate::git::StepCommit], main: &str) -> Result<()> {
    let marked: Vec<_> = commits
        .iter()
        .rev()
        .filter(|c| store.git.commit_trailers(c).has_any)
        .map(|c| &c.id)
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
