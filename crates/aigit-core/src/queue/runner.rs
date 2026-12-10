//! The runner: one at a time, takes the first queued request, makes its
//! candidate, asks the hook, lands it. Reading main first is how it
//! recovers from one that died (`docs/core/merge.md`).
use super::candidate::{self, Made, Version};
use super::order::back_in_line;
use super::pre_land::{self, AskOutcome, Decision, Said};
use super::{Kind, To, WORKED_ON, delete_cand_ref, shift};
use super::{health, holders};
use crate::error::{Error, Result};
use crate::overdue;
use crate::store::{MAIN, Store, event, failpoint, now, one, row, test_pause};
use rusqlite::Connection;
use serde_json::{Value, json};

/// How often a candidate may be rebuilt because main moved under it.
const MAX_ATTEMPTS: i64 = 20;

/// Process the queue until it is empty. Only one runner works at a time; a
/// second one returns at once.
///
/// `after` is called each time the queue has been worked through, once this
/// runner has let go of its place: for what the caller wants done once for
/// many landings rather than after each, and that may be slow (git and its
/// hooks) without holding up the next landing.
pub fn run(store: &Store, after: &dyn Fn(&Store)) -> Result<Value> {
    let mut processed = 0;
    loop {
        let Some(lock) = store.try_take_lock("queue.lock")? else {
            return Ok(json!({"running": true, "processed": processed}));
        };
        // Only a runner asks the programs at `pre-land`, and we are it now:
        // what one left in `tmp/` is from a runner that was killed.
        crate::hook::sweep(&store.dir, "hook-", std::time::Duration::ZERO);
        // Read main first: a runner that died after advancing main already
        // landed its candidate, and that entry must not go back to 'queued'.
        // Conflicts are worked out once the batch is done, outside the lock.
        let read = store.record_main();
        let mut owed = matches!(read, Ok((_, true)));
        if let Err(e) = read {
            // Never reset stuck 'asking'/'landing' entries without reading main;
            // queued entries still run through step() -> give_up() to report the error.
            let sql = "SELECT EXISTS(SELECT 1 FROM queue WHERE state IN ('asking', 'landing'))";
            let stuck: bool = store.db.query_row(sql, [], |r| r.get(0))?;
            if stuck {
                return Err(e);
            }
        } else {
            // We hold the lock and main has been checked, so any entry still
            // marked as being worked on belongs to a runner that died before
            // advancing main. Clean up orphaned candidate refs outside the write.
            // Back in line, unless a newer version of its change is in line by now.
            let stuck: Vec<i64> = store.write(|db| {
                let ids = crate::store::column::<i64>(
                    db,
                    "SELECT id FROM queue WHERE state IN ('asking', 'landing')",
                    [],
                )?;
                for &id in &ids {
                    back_in_line(db, id, &["asking", "landing"], To::Queued)?;
                }
                Ok(ids)
            })?;
            for id in stuck {
                delete_cand_ref(store, id);
            }
        }
        // Requests told to wait that nobody came back for are asked again;
        // those in line too long are said (`overdue.rs`). Before each
        // request too: one may come due while the one before is asked about.
        let limits = overdue::Limits::of(store);
        let before = store.meta("last_main")?;
        let one_step = one_step_for_golden();
        let next = "SELECT MIN(id) FROM queue WHERE state='queued'";
        overdue::tend(store, limits)?;
        while let Some(id) = one::<Option<i64>>(&store.db, next, [])?.flatten() {
            if let Err(e) = candidate::step(store, id) {
                give_up(store, id, &e)?;
            }
            processed += 1;
            if one_step {
                break;
            }
            overdue::tend(store, limits)?;
        }
        drop(lock);
        // Main moved in this batch: the conflicts are worked out once, for
        // main as it is after it, and not once for each landing with the
        // next one waiting (the `stale` note left by each recording of main
        // keeps them owed meanwhile).
        let now = store.meta("last_main")?;
        owed |= now != before;
        if let Some(main) = now {
            if owed {
                store.recorded(main.clone())?;
            }
            store.prune_deferred_dropped(&main)?;
        }
        after(store);
        // Someone may have enqueued meanwhile and found the lock taken, or
        // a request told to wait may have come due.
        if one_step || !overdue::has_work(store, limits)? {
            return Ok(json!({"running": false, "processed": processed}));
        }
    }
}

/// Test hook, for `tests/queue_golden/` only: with `AIGIT_TEST_ONE_STEP`
/// set, a runner asks about one entry and stops, as the `QueueV2` model asks
/// one per step. A limit of how many a run takes would be no use outside a
/// replay: what is left waits for the next command to start a runner.
fn one_step_for_golden() -> bool {
    std::env::var_os("AIGIT_TEST_ONE_STEP").is_some()
}

pub(super) struct Entry {
    pub(super) id: i64,
    pub(super) kind: Kind,
    pub(super) change: String,
    pub(super) version: String,
    pub(super) message: String,
    pub(super) attempts: i64,
    /// How many changed files the landing's first line names (0: none).
    pub(super) files: i64,
}

impl Entry {
    /// Entry `id` as `sql` reads it: change, version, message, attempts, files, kind.
    pub(super) fn read(db: &Connection, sql: &str, id: i64) -> Result<Option<Entry>> {
        type EntryRow = (String, String, String, i64, i64, String);
        let Some((change, version, message, attempts, files, kind)) =
            row::<EntryRow>(db, sql, [id])?
        else {
            return Ok(None);
        };
        Ok(Some(Entry {
            id,
            kind: Kind::parse(&kind)?,
            change,
            version,
            message,
            attempts,
            files,
        }))
    }

    /// The change its events are about: none for one that puts main back,
    /// which is about no one change.
    pub(super) fn said_of(&self) -> Option<&str> {
        match self.kind {
            Kind::Rollback => None,
            Kind::Land | Kind::Revert => Some(self.change.as_str()).filter(|c| !c.is_empty()),
        }
    }
}

pub(super) fn finish(
    store: &Store,
    e: &Entry,
    state: &'static str,
    reason: &str,
    detail: Value,
) -> Result<()> {
    store.write(|db| finish_in(db, e, state, reason, detail))
}

fn finish_in(
    db: &Connection,
    e: &Entry,
    state: &'static str,
    reason: &str,
    detail: Value,
) -> Result<()> {
    // Only the version it was taken up with: one put in its place
    // meanwhile is still queued, and is taken up again.
    let sql = "SELECT version FROM queue WHERE id=?1";
    if one::<String>(db, sql, [e.id])?.as_deref() != Some(e.version.as_str()) {
        return Ok(());
    }
    let to = To::Ended {
        state,
        reason,
        detail: &detail,
    };
    if shift(db, e.id, WORKED_ON, to)? {
        let data = json!({
            "entry": e.id, "kind": e.kind.as_str(), "version": e.version,
            "reason": reason, "detail": detail,
        });
        event(db, state, e.said_of(), data)?;
    }
    Ok(())
}

/// An entry that could not be processed goes back to whoever asked, with the
/// reason. It must not stop the queue, nor leave anyone waiting for ever.
///
/// Except one that may be in main already: when main moved and could not be
/// read since, the request stays `landing` and the error stops the runner.
/// Only reading main says what became of it (`run` does that first).
fn give_up(store: &Store, id: i64, error: &Error) -> Result<()> {
    delete_cand_ref(store, id);
    // If it landed before things went wrong, this says so.
    if let Err(unread) = store.record_main() {
        let sql = "SELECT state FROM queue WHERE id=?1";
        if one::<String>(&store.db, sql, [id])?.as_deref() == Some("landing") {
            return Err(unread);
        }
    }
    let sql = "SELECT change_id, version, '', 0, 0, kind FROM queue WHERE id=?1";
    let Some(e) = Entry::read(&store.db, sql, id)? else {
        return Ok(());
    };
    let mut detail = json!({"message": error.message, "code": error.code, "infra": true});
    if !error.data.is_null() {
        detail["data"] = error.data.clone(); // git's own words, when it was git
    }
    finish(store, &e, "rejected", "error", detail)
}

/// Make the candidate, ask the hook, land it.
pub(super) fn try_land(
    store: &Store,
    e: &Entry,
    v: &Version,
    main: &str,
    main_tree: &str,
    made: Made,
) -> Result<()> {
    let merged = &made.merged;
    if !merged.clean() {
        let message = match e.kind {
            Kind::Land => "和主干冲突。运行 aigit merge 解决后再落地",
            Kind::Revert | Kind::Rollback => "后来的落地改过同一处，反过来并不上。主干没动",
        };
        let detail = json!({"paths": merged.conflicts, "main": main, "message": message});
        return finish(store, e, "rejected", "conflict", detail);
    }
    if merged.tree == main_tree && !made.always {
        return finish(store, e, "noop", "empty", json!({"main": main}));
    }
    let candidate = store.git.commit_tree(
        &merged.tree,
        &[main],
        &made.message,
        &made.who.ident(),
        now(),
    )?;
    let candidate_ref = format!("refs/aigit/cand/{}", e.id);
    store
        .git
        .update_ref(&candidate_ref, &candidate, None, None)?
        .require_moved(&candidate_ref)?;
    test_pause("claim");
    // Only if the entry still asks for the version this candidate was made
    // from: asking again meanwhile puts a newer version into a waiting entry.
    // Then it is still queued, and is taken up again with that version.
    let claimed = store.write(|db| {
        let sql = "SELECT version FROM queue WHERE id=?1";
        if one::<String>(db, sql, [e.id])?.as_deref() != Some(e.version.as_str()) {
            return Ok(false);
        }
        let to = To::Asking {
            candidate: &candidate,
            main,
        };
        let claimed = shift(db, e.id, &["queued"], to)?;
        if claimed {
            let data =
                json!({"entry": e.id, "version": e.version, "candidate": candidate, "main": main});
            event(db, "candidate", e.said_of(), data)?;
        }
        Ok(claimed)
    })?;
    if claimed {
        failpoint("after_candidate");
        let trees = [main_tree, merged.tree.as_str()];
        let outcome =
            pre_land::ask_hook(store, e, v, &made.who, main, &candidate, trees, &made.extra)?;
        if answered(store, e, outcome, main, &candidate, &candidate_ref)? {
            return Ok(()); // landed
        }
    }
    store.git.delete_ref(&candidate_ref);
    Ok(())
}

/// Do what the hook decided about `candidate`, made on `main`.
/// Returns whether it landed; otherwise its candidate's ref is left to the
/// caller to remove.
fn answered(
    store: &Store,
    e: &Entry,
    outcome: AskOutcome,
    main: &str,
    candidate: &str,
    candidate_ref: &str,
) -> Result<bool> {
    // A center that does not land (`aigit.landHere` false) never moves main
    // to a candidate, whoever allows it: it waits, for the landing that the
    // center that lands makes; following that center's main marks it landed.
    let (decision, by) = match outcome.decision {
        Decision::Allow if !lands_here(store)? => land_here_wait(),
        other => (other, outcome.by),
    };
    match decision {
        Decision::Canceled => {}
        Decision::Deny(said) => {
            let mut detail = said.detail(&by);
            detail["candidate"] = json!(candidate);
            store.write(|db| {
                health::record_allowed(db, e.id, &outcome.allowed)?;
                health::record_answer(db, e.id, &by, said.infra, &said.why)?;
                finish_in(db, e, "rejected", "hook", detail)
            })?
        }
        // It waits, unless a newer version of its change is in line by now.
        Decision::Pending(said) => store.write(|db| {
            health::record_allowed(db, e.id, &outcome.allowed)?;
            if !is_land_here_wait(&by) {
                health::record_answer(db, e.id, &by, None, "")?;
            }
            let detail = said.detail(&by);
            if back_in_line(db, e.id, &["asking"], To::Waiting(&detail))? {
                for p in &outcome.allowed {
                    holders::release_hold(db, e.id, p)?;
                }
                if !is_land_here_wait(&by) {
                    if said.ask_cancel {
                        holders::set_hold(db, e.id, &by)?;
                    } else {
                        holders::release_hold(db, e.id, &by)?;
                    }
                }
                let mut data = detail.clone();
                data["entry"] = json!(e.id);
                data["kind"] = json!(e.kind.as_str());
                data["version"] = json!(e.version);
                event(db, "waiting", e.said_of(), data)?;
            }
            Ok(())
        })?,
        // From here on the request cannot be taken back: a cancel that
        // comes now is told so, instead of being told "canceled" about
        // something that is in main a moment later.
        Decision::Allow
            if store.write(|db| {
                health::record_allowed(db, e.id, &outcome.allowed)?;
                let moved = shift(db, e.id, &["asking"], To::Landing)?;
                if moved {
                    for p in &outcome.allowed {
                        holders::release_hold(db, e.id, p)?;
                    }
                }
                Ok(moved)
            })? =>
        {
            failpoint("before_land");
            // The answer is for this candidate on this main. If main is no
            // longer that commit, the answer is void and we start over.
            // Main moves and the candidate's ref goes away in one step.
            let landed = store
                .git
                .update_and_drop(MAIN, candidate, main, candidate_ref)?;
            if matches!(landed, crate::git::RefUpdate::AlreadyThere) {
                store.git.delete_ref(candidate_ref);
            }
            if landed.require_moved(MAIN)? {
                test_pause("runner_landed");
                failpoint("after_land");
                store.record_main()?; // records the landing and marks the entry
                return Ok(true);
            }
            if e.attempts + 1 >= MAX_ATTEMPTS {
                let detail = json!({
                    "attempts": e.attempts + 1,
                    "message": "主干一直在变，试了多次都没赶上",
                    "infra": true,
                });
                finish(store, e, "rejected", "main_moved", detail)?;
            } else {
                store.write(|db| back_in_line(db, e.id, &["landing"], To::Queued))?;
            }
        }
        Decision::Allow => {}
    }
    Ok(false)
}

/// The `by` value recorded when a center does not land on its own.
const LAND_HERE_BY: &str = "aigit.landHere";

/// What a request waits with in a center that does not land.
const NOT_HERE: &str = "本机设了不落地，要别处来落";

/// Build the pending decision used when `aigit.landHere` is false.
fn land_here_wait() -> (Decision, String) {
    (
        Decision::Pending(Said::new(format!("{LAND_HERE_BY}：{NOT_HERE}"))),
        LAND_HERE_BY.to_string(),
    )
}

/// Whether a pending wait's `by` marker came from `aigit.landHere = false`
/// rather than a plugin.
pub(super) fn is_land_here_wait(by: &str) -> bool {
    by == LAND_HERE_BY
}

/// Whether this center lands what is allowed (`aigit.landHere`, default
/// true). A center that follows another one which lands says false, so it
/// never lands on its own, whatever plugins are or are not installed.
/// Unreadable or invalid values fail with error code `"config"` instead of
/// falling back to `true`.
pub(crate) fn lands_here(store: &Store) -> Result<bool> {
    store.git.config_bool_strict("aigit.landHere", true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn land_here_wait_matches_predicate() {
        let (decision, by) = land_here_wait();
        assert!(matches!(decision, Decision::Pending(_)));
        assert!(is_land_here_wait(&by));
        assert!(!is_land_here_wait("upstream"));
        assert!(!is_land_here_wait(""));
    }
}
