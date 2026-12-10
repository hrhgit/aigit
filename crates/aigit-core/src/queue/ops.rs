//! Queue write operations (`enqueue` for land/revert/rollback, `cancel`, `verdict`).
//!
//! Every write acquires `queue.lock`, reconciles `refs/aigit/main`, runs the
//! model-required pre-pass (`enqueue`, `verdict`) or reconcile-pass (`cancel`),
//! applies the SQLite write, runs the post-pass (`enqueue`, `verdict`), drops
//! `queue.lock`, and refreshes conflicts once if main moved.
use super::pass::{PassPhase, pass_locked};
use super::state::{End, end_entry_in};
use super::{
    Kind, delete_cand_ref, entry_json, order, required_checks, rollback, verdicts,
    verdicts::VerdictWrite,
};
use crate::error::{Error, Result, err};
use crate::locks::LockGuard;
use crate::names::{self, Who};
use crate::request::expect;
use crate::store::{Store, event, now, one, row, rows};
use rusqlite::{Connection, params};
use serde_json::{Value, json};

/// Resolve a commit spec to its 40-char SHA, returning `Ok(None)` for empty,
/// flag-like, control-char, or nonexistent specs (never errors `not_found`).
pub(crate) fn safe_rev(store: &Store, spec: &str) -> Result<Option<String>> {
    if spec.is_empty() || spec.starts_with('-') || spec.contains(['\n', '\r', '\0']) {
        return Ok(None);
    }
    store.git.rev(spec)
}

/// Optional commit message and file-count hint for `enqueue`.
#[derive(Clone, Copy)]
pub(crate) struct Asked<'a> {
    pub message: &'a str,
    pub files: i64,
}

fn finish_main(store: &Store, main: String, moved: bool, rules_changed: bool) -> Result<()> {
    if moved {
        store.recorded(main)?;
    } else if rules_changed {
        crate::conflict::catch_up(store);
    }
    Ok(())
}

/// Lock `queue.lock`, sync merge rules, run `record_main` and pre-pass (`enqueue`/`verdict` order).
fn lock_and_pre_pass(store: &Store) -> Result<(LockGuard, String, bool, bool)> {
    let rules_changed = store.sync_merge_rules()?;
    let lock = LockGuard::take(&store.dir.join("queue.lock"))?;
    let (main, mut moved) = store.record_main()?;
    let (main, p_moved) = pass_locked(store, &main, PassPhase::Before)?;
    moved |= p_moved;
    Ok((lock, main, moved, rules_changed))
}

/// Check if an ended entry already recorded `noop`, `rejected/conflict`, or
/// (for `land`) `rejected/hook` with an active version-level `fail` at `cur_main`.
fn matching_ended_land(
    db: &Connection,
    required: &[String],
    change: &str,
    version: &str,
    cur_main: &str,
) -> Result<Option<i64>> {
    let list: Vec<(i64, String, String)> = rows(
        db,
        "SELECT id, outcome, reason FROM queue
         WHERE kind='land' AND change_id=?1 AND version=?2 AND main_at=?3
           AND outcome IS NOT NULL
         ORDER BY id DESC",
        params![change, version, cur_main],
    )?;
    for (id, outcome, reason) in list {
        if outcome == "noop" || (outcome == "rejected" && reason == "conflict") {
            return Ok(Some(id));
        }
        if outcome == "rejected"
            && reason == "hook"
            && verdicts::has_version_fail(db, required, version)?
        {
            return Ok(Some(id));
        }
    }
    Ok(None)
}

fn matching_ended_revert(db: &Connection, landing: &str, cur_main: &str) -> Result<Option<i64>> {
    one(
        db,
        "SELECT id FROM queue
         WHERE kind='revert' AND reverts=?1 AND main_at=?2
           AND (outcome='noop' OR (outcome='rejected' AND reason='conflict'))
         ORDER BY id DESC LIMIT 1",
        params![landing, cur_main],
    )
}

fn matching_ended_rollback(
    db: &Connection,
    target: &str,
    upto: &str,
    cur_main: &str,
) -> Result<Option<i64>> {
    one(
        db,
        "SELECT id FROM queue
         WHERE kind='rollback' AND target=?1 AND upto=?2 AND main_at=?3
           AND (outcome='noop' OR (outcome='rejected' AND reason='conflict'))
         ORDER BY id DESC LIMIT 1",
        params![target, upto, cur_main],
    )
}

/// Synthetic `landed` entry JSON when `(change, version)` landed externally on
/// main without any `queue` row.
fn synthetic_landed(
    store: &Store,
    required: &[String],
    change: &str,
    version: &str,
    main_commit: &str,
    created: i64,
) -> Result<Value> {
    let (checks, _) = verdicts::checks_and_state(
        &store.db,
        required,
        Some("landed"),
        Some(main_commit),
        Some(version),
    )?;
    let head: Option<String> = one(
        &store.db,
        "SELECT head FROM versions WHERE commit_sha=?1",
        [version],
    )?;
    Ok(json!({
        "entry": Value::Null,
        "kind": "land",
        "change": change,
        "version": version,
        "message": "",
        "state": "landed",
        "reason": "",
        "detail": Value::Null,
        "candidate": main_commit,
        "main": main_commit,
        "attempts": 0,
        "enqueued": created,
        "ended": created,
        "reverts": Value::Null,
        "to": Value::Null,
        "upto": Value::Null,
        "files": 0,
        "head": head,
        "who": Value::Null,
        "checks": checks,
    }))
}

enum LandWrite {
    Entry { id: i64, mutated: bool },
    Synthetic { main_commit: String, created: i64 },
}

fn mutate_enqueue_land(
    store: &Store,
    required: &[String],
    change_prefix: &str,
    version: &str,
    asked: Asked<'_>,
    cur_main: &str,
) -> Result<LandWrite> {
    let change = crate::publish::resolve(&store.db, change_prefix)?;
    let owner: Option<(String, i64)> = row(
        &store.db,
        "SELECT change_id, seq FROM versions WHERE commit_sha=?1",
        [version],
    )?;
    let Some(seq) = owner.filter(|(c, _)| c == &change).map(|(_, seq)| seq) else {
        return err("not_found", "这个改动没有这个版本");
    };
    let state: Option<String> = one(
        &store.db,
        "SELECT state FROM changes WHERE id=?1",
        [&change],
    )?;
    if state.as_deref() != Some("open") {
        return err("closed", "这个改动已经关闭");
    }

    let active: Vec<(i64, String, Option<String>)> = rows(
        &store.db,
        "SELECT id, version, candidate FROM queue
         WHERE change_id=?1 AND outcome IS NULL AND kind='land'
         ORDER BY id",
        [&change],
    )?;
    if let Some((id, _, _)) = active.iter().find(|(_, v, _)| v == version) {
        return Ok(LandWrite::Entry {
            id: *id,
            mutated: false,
        });
    }
    if let Some((main_commit, created)) = order::live_landing_of(&store.db, &change, version)? {
        return match order::landed_entry_id(&store.db, &change, version)? {
            Some(id) => Ok(LandWrite::Entry { id, mutated: false }),
            None => Ok(LandWrite::Synthetic {
                main_commit,
                created,
            }),
        };
    }
    if let Some(newer) = order::newer_than(&store.db, &change, None, seq)? {
        return Err(order::older(newer));
    }
    if let Some((id, old_ver, old_cand)) = active.into_iter().next() {
        store.write(|db| {
            if let Some(old) = old_cand.as_deref() {
                verdicts::delete_for_commit(db, old)?;
            }
            db.execute(
                "UPDATE queue
                 SET version=?2, message=?3, files=?4, candidate=NULL, main_at=NULL
                 WHERE id=?1 AND outcome IS NULL",
                params![id, version, asked.message, asked.files],
            )?;
            let data = json!({
                "entry": id, "kind": "land", "version": version, "replaces": old_ver,
            });
            event(db, "enqueued", Some(&change), data)?;
            Ok(())
        })?;
        delete_cand_ref(store, id);
        return Ok(LandWrite::Entry { id, mutated: true });
    }
    if let Some(id) = matching_ended_land(&store.db, required, &change, version, cur_main)? {
        return Ok(LandWrite::Entry { id, mutated: false });
    }
    let id = store.write(|db| {
        db.execute(
            "INSERT INTO queue(kind, change_id, version, message, files, enqueued)
             VALUES('land', ?1, ?2, ?3, ?4, ?5)",
            params![change, version, asked.message, asked.files, now()],
        )?;
        let id = db.last_insert_rowid();
        let data = json!({"entry": id, "kind": "land", "version": version});
        event(db, "enqueued", Some(&change), data)?;
        Ok(id)
    })?;
    Ok(LandWrite::Entry { id, mutated: true })
}

/// Enqueue a `land` request (`change` + `version`).
pub(crate) fn enqueue_land(
    store: &Store,
    change_prefix: &str,
    version: &str,
    asked: Asked<'_>,
) -> Result<Value> {
    let (lock, cur_main, mut main_moved, rules_changed) = lock_and_pre_pass(store)?;
    let required = required_checks(store)?;

    let res = mutate_enqueue_land(store, &required, change_prefix, version, asked, &cur_main);
    let write = match res {
        Ok(v) => v,
        Err(e) => {
            drop(lock);
            finish_main(store, cur_main, main_moved, rules_changed)?;
            return Err(e);
        }
    };

    let mutated = matches!(write, LandWrite::Entry { mutated: true, .. });
    let final_main = if mutated {
        let (fm, p_moved) = pass_locked(store, &cur_main, PassPhase::After)?;
        main_moved |= p_moved;
        store.hand_out(&store.db)?;
        fm
    } else {
        store.ensure_events_durable()?;
        cur_main
    };
    drop(lock);
    finish_main(store, final_main, main_moved, rules_changed)?;

    match write {
        LandWrite::Synthetic {
            main_commit,
            created,
        } => {
            let change = crate::publish::resolve(&store.db, change_prefix)?;
            synthetic_landed(store, &required, &change, version, &main_commit, created)
        }
        LandWrite::Entry { id, .. } => entry_json(&store.db, id, &required)?
            .ok_or_else(|| Error::new("db", "刚写入的排队记录不见了")),
    }
}

/// Enqueue a `revert` request (`revert` = landing commit on main).
pub(crate) fn enqueue_revert(
    store: &Store,
    raw_landing: &str,
    message: &str,
    who: Option<Who>,
) -> Result<Value> {
    let (lock, cur_main, mut main_moved, rules_changed) = lock_and_pre_pass(store)?;
    let required = required_checks(store)?;

    let res: Result<(i64, bool)> = (|| {
        let found: Option<(String, String, String)> = match row(
            &store.db,
            "SELECT main_commit, change_id, version FROM landings WHERE main_commit=?1",
            [raw_landing],
        )? {
            Some(r) => Some(r),
            None => match safe_rev(store, raw_landing)? {
                Some(sha) => row(
                    &store.db,
                    "SELECT main_commit, change_id, version FROM landings WHERE main_commit=?1",
                    [sha],
                )?,
                None => None,
            },
        };
        let Some((landing, change, version)) = found else {
            return err("not_found", "主干上没有这次落地");
        };
        if let Some(by) = one::<String>(
            &store.db,
            "SELECT main_commit FROM reverted WHERE landing=?1",
            [&landing],
        )? {
            let text = format!("这次落地已经被 {} 撤回了", rollback::short(&by));
            return Err(Error::new("reverted", text).with(json!({"landing": landing, "by": by})));
        }
        if let Some(id) = one::<i64>(
            &store.db,
            "SELECT id FROM queue WHERE kind='revert' AND reverts=?1 AND outcome IS NULL LIMIT 1",
            [&landing],
        )? {
            return Ok((id, false));
        }
        if let Some(id) = matching_ended_revert(&store.db, &landing, &cur_main)? {
            return Ok((id, false));
        }
        let initiator = match who {
            Some(w) => w,
            None => names::local_who(store, &store.git)?,
        };
        let who_text = initiator.to_json().to_string();
        let id = store.write(|db| {
            db.execute(
                "INSERT INTO queue(kind, change_id, version, reverts, who, message, files, enqueued)
                 VALUES('revert', ?1, ?2, ?3, ?4, ?5, 0, ?6)",
                params![change, version, landing, who_text, message, now()],
            )?;
            let id = db.last_insert_rowid();
            let data =
                json!({"entry": id, "kind": "revert", "version": version, "reverts": landing});
            event(db, "enqueued", Some(&change), data)?;
            Ok(id)
        })?;
        Ok((id, true))
    })();

    let (id, mutated) = match res {
        Ok(v) => v,
        Err(e) => {
            drop(lock);
            finish_main(store, cur_main, main_moved, rules_changed)?;
            return Err(e);
        }
    };
    let final_main = if mutated {
        let (fm, p_moved) = pass_locked(store, &cur_main, PassPhase::After)?;
        main_moved |= p_moved;
        store.hand_out(&store.db)?;
        fm
    } else {
        store.ensure_events_durable()?;
        cur_main
    };
    drop(lock);
    finish_main(store, final_main, main_moved, rules_changed)?;
    entry_json(&store.db, id, &required)?.ok_or_else(|| Error::new("db", "刚写入的排队记录不见了"))
}

/// Enqueue a `rollback` request (`to` + required `expect.main`).
pub(crate) fn enqueue_rollback(
    store: &Store,
    to: &str,
    expect_main: &str,
    message: &str,
    who: Option<Who>,
) -> Result<Value> {
    let (lock, cur_main, mut main_moved, rules_changed) = lock_and_pre_pass(store)?;
    let required = required_checks(store)?;

    let res: Result<(i64, bool)> = (|| {
        let exp_sha = safe_rev(store, expect_main)?;
        if exp_sha.as_deref() != Some(cur_main.as_str()) {
            let text = format!(
                "主干已经不在 {}，在 {}：退回会把请求时没看到的落地也退掉",
                rollback::short(expect_main),
                rollback::short(&cur_main)
            );
            return Err(expect::changed("main", json!(cur_main), text));
        }
        let Some(target) = safe_rev(store, to)? else {
            return err("not_found", format!("没有提交 {to}"));
        };
        if target == cur_main {
            return err("empty", "主干就在这个提交上，没有要退的");
        }
        if !store.git.is_first_parent_ancestor(&target, &cur_main)? {
            let at = rollback::short(&target);
            let text = format!("{at} 不在主干的第一父提交这条线上，主干退不到那里");
            return Err(
                Error::new("not_on_main", text).with(json!({"to": target, "main": cur_main}))
            );
        }
        if let Some(id) = one::<i64>(
            &store.db,
            "SELECT id FROM queue
             WHERE kind='rollback' AND target=?1 AND upto=?2 AND outcome IS NULL
             LIMIT 1",
            params![target, cur_main],
        )? {
            return Ok((id, false));
        }
        if let Some(id) = matching_ended_rollback(&store.db, &target, &cur_main, &cur_main)? {
            return Ok((id, false));
        }
        let initiator = match who {
            Some(w) => w,
            None => names::local_who(store, &store.git)?,
        };
        let who_text = initiator.to_json().to_string();
        let id = store.write(|db| {
            db.execute(
                "INSERT INTO queue(kind, change_id, version, target, upto, who, message, files, enqueued)
                 VALUES('rollback', '', '', ?1, ?2, ?3, ?4, 0, ?5)",
                params![target, cur_main, who_text, message, now()],
            )?;
            let id = db.last_insert_rowid();
            let data = json!({
                "entry": id, "kind": "rollback", "version": "", "to": target, "upto": cur_main,
            });
            event(db, "enqueued", None, data)?;
            Ok(id)
        })?;
        Ok((id, true))
    })();

    let (id, mutated) = match res {
        Ok(v) => v,
        Err(e) => {
            drop(lock);
            finish_main(store, cur_main, main_moved, rules_changed)?;
            return Err(e);
        }
    };
    let final_main = if mutated {
        let (fm, p_moved) = pass_locked(store, &cur_main, PassPhase::After)?;
        main_moved |= p_moved;
        store.hand_out(&store.db)?;
        fm
    } else {
        store.ensure_events_durable()?;
        cur_main
    };
    drop(lock);
    finish_main(store, final_main, main_moved, rules_changed)?;
    entry_json(&store.db, id, &required)?.ok_or_else(|| Error::new("db", "刚写入的排队记录不见了"))
}

/// Cancel queue entry `id` under `queue.lock`, optionally checking `expect.version`.
pub(crate) fn cancel(
    store: &Store,
    id: i64,
    expect_version: Option<Option<&str>>,
) -> Result<Value> {
    let rules_changed = store.sync_merge_rules()?;
    let lock = LockGuard::take(&store.dir.join("queue.lock"))?;
    let (mut cur_main, mut main_moved) = store.record_main()?;
    if main_moved && super::has_active(&store.db)? {
        let (fm, p_moved) = pass_locked(store, &cur_main, PassPhase::After)?;
        cur_main = fm;
        main_moved |= p_moved;
    }

    let res: Result<bool> = (|| {
        type Row = (String, String, String, Option<String>, Option<String>);
        let Some((kind_str, change, version, candidate, outcome)) = row::<Row>(
            &store.db,
            "SELECT kind, change_id, version, candidate, outcome FROM queue WHERE id=?1",
            [id],
        )?
        else {
            return err("not_found", format!("没有排队记录 {id}"));
        };
        if outcome.is_some() {
            return Ok(false);
        }
        let kind = Kind::parse(&kind_str)?;
        if let Some(expected) = expect_version {
            let actual = (kind == Kind::Land).then_some(version.as_str());
            if actual != expected {
                return Err(expect::changed(
                    "version",
                    json!(actual),
                    "这条想落排的版本已经变了，未取消",
                ));
            }
        }
        let moved = store.write(|db| {
            if let Some(cand) = candidate.as_deref() {
                verdicts::delete_for_commit(db, cand)?;
            }
            let moved = end_entry_in(
                db,
                id,
                End {
                    outcome: "canceled",
                    reason: "canceled",
                    detail: &Value::Null,
                    main_at: Some(&cur_main),
                    clear_candidate: false,
                },
            )?;
            if moved {
                let said_of = match kind {
                    Kind::Rollback => None,
                    Kind::Land | Kind::Revert => Some(change.as_str()).filter(|c| !c.is_empty()),
                };
                event(
                    db,
                    "canceled",
                    said_of,
                    json!({"entry": id, "kind": kind_str}),
                )?;
                store.hand_out(db)?;
            }
            Ok(moved)
        })?;
        Ok(moved)
    })();

    let moved = match res {
        Ok(v) => v,
        Err(e) => {
            drop(lock);
            finish_main(store, cur_main, main_moved, rules_changed)?;
            return Err(e);
        }
    };
    if moved {
        delete_cand_ref(store, id);
    }
    drop(lock);
    finish_main(store, cur_main, main_moved, rules_changed)?;
    let required = required_checks(store)?;
    entry_json(&store.db, id, &required)?
        .ok_or_else(|| Error::new("not_found", format!("没有排队记录 {id}")))
}

/// Write or withdraw a verdict under `queue.lock`, reconciling and running
/// pre- and post-`pass`.
pub(crate) fn verdict(store: &Store, write: &VerdictWrite<'_>) -> Result<Value> {
    let (lock, cur_main, mut main_moved, rules_changed) = lock_and_pre_pass(store)?;
    let resolved = safe_rev(store, write.commit)?;

    // `used` is evaluated on the reconciled, pre-pass state before mutation (`Trace.lean`).
    let used = match resolved.as_deref() {
        Some(sha) => verdicts::is_active_verdict_target(&store.db, sha)?,
        None => false,
    };
    let is_target = match resolved.as_deref() {
        Some(sha) => verdicts::is_verdict_target(store, sha, &cur_main)?,
        None => false,
    };

    let mut changed = false;
    if is_target && let Some(sha) = resolved.as_deref() {
        let adjusted = VerdictWrite {
            by: write.by,
            commit: sha,
            decision: write.decision,
            message: write.message,
            paths: write.paths.clone(),
            auto: write.auto,
            infra: write.infra,
        };
        changed = store.write(|db| verdicts::commit_verdict_in(db, &adjusted))?;
    }

    let (final_main, p_moved) = pass_locked(store, &cur_main, PassPhase::After)?;
    main_moved |= p_moved;
    let _ = changed;
    drop(lock);
    finish_main(store, final_main, main_moved, rules_changed)?;

    Ok(json!({
        "used": used,
        "by": write.by,
        "commit": resolved.as_deref().unwrap_or(write.commit),
        "decision": write.decision.map(verdicts::Decision::as_str),
    }))
}
