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
//! - After advancing (or confirming already present), `advance` runs one queue
//!   pass under `queue.lock` (`docs/plan-queue.md`). It does NOT run a pass
//!   before writing so the caller's observed main is not moved away first.
use crate::error::{Error, Result, err};
use crate::git::trailers;
use crate::message::trailers as key;
use crate::names::{Who, store_local_who};
use crate::platform::LockGuard;
use crate::queue::{self, PassPhase};
use crate::request::expect;
use crate::store::{MAIN, Store, failpoint, now};
use serde_json::{Value, json};

/// How often it starts over when an external ref move races `update_ref`.
const TRIES: usize = 5;

/// What an `advance` request asks for.
pub struct Ask<'a> {
    pub commit: &'a str,
    pub expect_main: Option<&'a str>,
    pub merge: bool,
    pub message: Option<&'a str>,
    pub who: Option<Who>,
}

pub fn advance(store: &Store, ask: &Ask) -> Result<Value> {
    let commit = queue::safe_rev(store, ask.commit)?
        .ok_or_else(|| Error::new("not_found", format!("找不到提交 {}", ask.commit)))?;
    // Nonexistent `expect.main` is a mismatch (`changed`), not `not_found`.
    let expect_main_sha = match ask.expect_main {
        Some(raw) => Some((raw, queue::safe_rev(store, raw)?)),
        None => None,
    };

    let rules_changed = store.sync_merge_rules()?;
    let lock = LockGuard::take(&store.dir.join("queue.lock"))?;
    let mut main_moved = false;
    let mut last_main = String::new();

    let result: Result<Value> = (|| {
        for _ in 0..TRIES {
            let (mut main, news) = store.record_main()?;
            main_moved |= news;
            if news && queue::has_active(&store.db)? {
                let (m, p_moved) = queue::pass_locked(store, &main, PassPhase::Before)?;
                main = m;
                main_moved |= p_moved;
            }
            last_main = main.clone();

            if let Some((raw, sha)) = &expect_main_sha {
                let ok = match sha {
                    Some(base) => store.git.is_ancestor(base, &main)?,
                    None => false,
                };
                if !ok {
                    let text = format!(
                        "主干已经不在 {} 后面了（中间被退回过），不并：先跟上现在的主干 {}",
                        short(raw),
                        short(&main)
                    );
                    return Err(expect::changed("main", json!(main), text));
                }
            }

            if store.git.is_ancestor(&commit, &main)? {
                let (final_main, p_moved) = queue::pass_locked(store, &main, PassPhase::After)?;
                main_moved |= p_moved;
                last_main = final_main.clone();
                return Ok(json!({
                    "main": final_main,
                    "from": main,
                    "advanced": false,
                    "merged": false,
                }));
            }

            outside_only(store, &main, &commit)?;
            let continues = store.git.is_first_parent_ancestor(&main, &commit)?;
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
                failpoint("advance_ref");
                let (after, news2) = store.record_main()?;
                main_moved |= news2;
                let (final_main, p_moved) = queue::pass_locked(store, &after, PassPhase::After)?;
                main_moved |= p_moved;
                last_main = final_main.clone();
                return Ok(json!({
                    "main": final_main,
                    "from": main,
                    "advanced": true,
                    "merged": new != commit,
                }));
            }
        }
        err("main_moved", "主干一直在动，没并进去，再请求一次")
    })();

    drop(lock);
    if main_moved && !last_main.is_empty() {
        store.recorded(last_main)?;
    } else if rules_changed {
        crate::conflict::catch_up(store);
    }
    let out = result?;
    store.durable_to(crate::events::last_event(store)?)?;
    Ok(out)
}

/// Refuse commits in `main..commit` that carry a landing's trailers:
/// only the queue lands.
fn outside_only(store: &Store, main: &str, commit: &str) -> Result<()> {
    let range = format!("{main}..{commit}");
    let out = store.git.run(&["log", "-z", "--format=%H%n%B", &range])?;
    let keys = [
        key::CHANGE,
        key::VERSION,
        key::REVERT,
        key::ROLLBACK,
        key::ROLLBACK_UPTO,
    ];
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
