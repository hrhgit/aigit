//! `advance`: move main to commits made outside the queue.
//!
//! Main moves in two ways: the queue lands a candidate, or commits made
//! with git come in (the `main` branch, another center's main). The second
//! way used to be done by whoever needed it, with `git update-ref` and a
//! merge of its own (multi-machine sync did both). This is that way, once,
//! for everyone, by the rules main follows anyway:
//!
//! - The caller says which main it saw (`base`). Main that no longer has it
//!   was put back since: the commits would bring back what was taken out,
//!   so it is refused (`rewound`), and nothing moves.
//! - Main moves forward along its first-parent line: to the commit itself
//!   when main is its first-parent ancestor (following a center that lands,
//!   `landings: true`: any ancestor, its main is taken as it is); else,
//!   asked to (`merge`), to a
//!   merge commit whose first parent is main, made by the one merge rule
//!   (`merges/`). So the landings on the first-parent line stay as they
//!   are. A conflict is refused with the files (`conflict`).
//! - Commits from outside are not landings: one that carries a landing's
//!   trailers is refused (`landing_outside`), unless the caller follows a
//!   center that lands (`landings: true`) or vouches for commits reachable from
//!   a given commit (`landings_from`); even then only versions this center has
//!   count (`landing.rs`).
//! - Main moves only from the main it was read at; moved meanwhile, it is
//!   all read again, a few times at most (`main_moved`).
use crate::error::{Error, Result, err};
use crate::git::{RefUpdate, trailers};
use crate::message::trailers as key;
use crate::names::{Who, local_who};
use crate::store::{MAIN, Store, now};
use serde_json::{Value, json};

/// How often it starts over when main moves under it.
const TRIES: usize = 5;

/// Optional git config naming a ref whose reachable landing commits are vouched
/// for whenever `advance` is called without `landings: true` or explicit
/// `landings_from`. Unset by default; a missing ref is treated as unset.
pub const LANDINGS_FROM_KEY: &str = "aigit.landingsFrom";

/// Resolve `aigit.landingsFrom` to a commit id when configured and present.
/// Missing or unresolvable refs return `Ok(None)`.
pub fn configured_landings_from(store: &Store) -> Result<Option<String>> {
    let Some(spec) = store.git.config(LANDINGS_FROM_KEY)? else {
        return Ok(None);
    };
    if spec.starts_with('-') || spec.contains(['\n', '\r', '\0']) {
        return Ok(None);
    }
    store.git.rev(&spec)
}

/// What an `advance` request asks for.
pub struct Ask<'a> {
    pub commit: &'a str,
    pub base: Option<&'a str>,
    pub merge: bool,
    pub landings: bool,
    pub landings_from: Option<&'a str>,
    pub rewind: bool,
    pub message: Option<&'a str>,
    pub why: Option<&'a str>,
    pub who: Option<Who>,
}

pub fn advance(store: &Store, ask: &Ask) -> Result<Value> {
    if ask.rewind && ask.merge {
        return err("usage", "rewind 和 merge 不能同时写");
    }
    if ask.landings && ask.landings_from.is_some() {
        return err("usage", "landings 和 landings_from 不能同时写");
    }
    let found = |spec: &str| -> Result<String> {
        if spec.is_empty() || spec.starts_with('-') || spec.contains(['\n', '\r', '\0']) {
            return err("not_found", format!("找不到提交 {spec}"));
        }
        store
            .git
            .rev(spec)?
            .ok_or_else(|| Error::new("not_found", format!("找不到提交 {spec}")))
    };
    let commit = found(ask.commit)?;
    if ask.rewind {
        let Some(base) = ask.base else {
            return err("usage", "rewind 为 true 时必须给出 base");
        };
        return advance_rewind(store, &commit, base, ask.why);
    }
    let base = ask.base.map(found).transpose()?;
    let landings_from = match ask.landings_from {
        Some(spec) => Some(found(spec)?),
        None if !ask.landings => configured_landings_from(store)?,
        None => None,
    };
    for _ in 0..TRIES {
        let main = store.reconcile_for_write()?;
        if let Some(base) = &base
            && !store.git.is_ancestor(base, &main)?
        {
            let text = format!(
                "主干已经不在 {} 后面了（中间被退回过），不并：先跟上现在的主干 {}",
                short(base),
                short(&main)
            );
            return Err(Error::new("rewound", text).with(json!({"base": base, "main": main})));
        }
        if store.git.is_ancestor(&commit, &main)? {
            return answer(store, &main, &main, false);
        }
        if !ask.landings {
            outside_only(store, &main, &commit, landings_from.as_deref())?;
        }
        // Following a center that lands (`landings: true`), its main is taken
        // as it is: its first-parent line is the one that counts. With
        // `landings_from`, `commit` is still an outside commit (e.g. a local
        // conflict-resolution merge), so main must stay on its own first-parent
        // line (`is_first_parent_ancestor`).
        let continues = if ask.landings {
            store.git.is_ancestor(&main, &commit)?
        } else {
            store.git.is_first_parent_ancestor(&main, &commit)?
        };
        let new = if continues {
            commit.clone()
        } else if ask.merge {
            merged(store, ask, &main, &commit)?
        } else {
            let text = format!(
                "主干 {} 不在 {} 的第一父提交线上：要并进来请求时写 \"merge\": true",
                short(&main),
                short(&commit)
            );
            return Err(Error::new("not_fast_forward", text).with(json!({"main": main})));
        };
        if store
            .git
            .update_ref(MAIN, &new, Some(&main), None)?
            .require_moved(MAIN)?
        {
            let now = store.reconcile_for_write()?;
            return answer(store, &now, &main, new != commit);
        }
    }
    err("main_moved", "主干一直在动，没并进去，再请求一次")
}

/// What `advance` answers: main now and before, and whether a merge commit
/// was made. Its events are on the disk before it is told.
fn answer(store: &Store, main: &str, from: &str, merged: bool) -> Result<Value> {
    store.durable_to(crate::events::last_event(store)?)?;
    Ok(json!({"main": main, "from": from, "advanced": main != from, "merged": merged}))
}

/// Refuse commits in `commit` and not in `main` (nor reachable from
/// `landings_from`, when vouched by the caller) that carry a landing's
/// trailers: only the queue lands.
fn outside_only(
    store: &Store,
    main: &str,
    commit: &str,
    landings_from: Option<&str>,
) -> Result<()> {
    let out = match landings_from {
        Some(from) => {
            store
                .git
                .run(&["log", "-z", "--format=%H%n%B", commit, "--not", main, from])?
        }
        None => {
            let range = format!("{main}..{commit}");
            store.git.run(&["log", "-z", "--format=%H%n%B", &range])?
        }
    };
    let keys = [key::CHANGE, key::VERSION, key::REVERT, key::ROLLBACK];
    let marked: Vec<&str> = out
        .split('\0')
        .filter_map(|rec| {
            let rec = rec.trim_start_matches(['\n', '\r']);
            let (id, message) = rec.split_once('\n')?;
            let marks = keys.iter().any(|k| !trailers(message, k).is_empty());
            marks.then_some(id)
        })
        .collect();
    if marked.is_empty() {
        return Ok(());
    }
    let shown: Vec<&str> = marked.iter().map(|c| short(c)).collect();
    let text = format!(
        "提交 {} 带着落地的说明行（Aigit-Change、Aigit-Version、Aigit-Revert、Aigit-Rollback），落地只能经队列，不并：改掉提交说明再来",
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
        None => local_who(store, &store.git)?,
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

/// Move `refs/aigit/main` directly to `commit` (allowing non-fast-forward moves),
/// guarded by `queue.lock` and `branch.lock` and checking `base == main` first.
///
/// Holding `queue.lock` prevents a running queue step from suffering a torn read
/// between reading `main_tree` and querying `landings` in `effective_base` (a
/// rewind wipes `landings`, which would reject a clean candidate with a phantom
/// conflict). Reuses `reconcile`'s `record_main_with_why` path so `main_advanced`,
/// `landings_dropped` (both carrying `why`), and conflict refresh match an
/// external move of `refs/aigit/main`.
fn advance_rewind(store: &Store, commit: &str, base: &str, why: Option<&str>) -> Result<Value> {
    let why = why.map(str::trim).filter(|s| !s.is_empty());

    // Global lock order: `queue.lock` -> `branch.lock` -> SQLite write;
    // release both before `recorded()` (`refresh.lock`) and `prune_deferred_dropped` (`dropped.lock`).
    let (main_now, from, dropped, owe_refresh) = {
        let _queue_lock = store.take_lock("queue.lock")?;
        let _branch_lock = store.take_lock("branch.lock")?;
        let (main, pre_news) = store.record_main()?;
        let base_matches = base == main
            || (!base.is_empty()
                && !base.starts_with('-')
                && !base.contains(['\n', '\r', '\0'])
                && store.git.rev(base)?.as_deref() == Some(main.as_str()));
        if !base_matches {
            let text = format!("主干已经不在 {}，在 {}", short(base), short(&main));
            return Err(Error::new("stale", text).with(json!({"main": main, "base": base})));
        }
        if commit == main {
            (main.clone(), main, vec![], pre_news)
        } else {
            match store.git.update_ref(MAIN, commit, Some(&main), None)? {
                RefUpdate::Moved | RefUpdate::AlreadyThere => {
                    let (now_main, post_news, dropped) = store.record_main_with_why(why)?;
                    (now_main, main, dropped, pre_news || post_news)
                }
                RefUpdate::Raced { now } => {
                    let cur = now.or_else(|| store.git.ref_commit(MAIN).ok().flatten());
                    let shown = cur.as_deref().map(short).unwrap_or("?");
                    let text = format!("主干已经不在 {}，在 {shown}", short(base));
                    return Err(Error::new("stale", text).with(json!({"main": cur, "base": base})));
                }
                RefUpdate::LockBusy { detail } => {
                    let text = format!("更新引用 {MAIN} 失败：{detail}");
                    return Err(Error::new("git", text).with(json!({"detail": detail})));
                }
            }
        }
    };

    if owe_refresh {
        store.recorded(main_now.clone())?;
    }
    store.prune_deferred_dropped(&main_now)?;
    store.durable_to(crate::events::last_event(store)?)?;
    Ok(json!({
        "main": main_now,
        "from": from,
        "advanced": main_now != from,
        "merged": false,
        "dropped": dropped,
    }))
}
