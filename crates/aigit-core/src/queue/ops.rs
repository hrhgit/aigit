//! Queue write operations (`enqueue` for land/revert/rollback, `cancel`, `verdict`).
//!
//! All five run under `queue.lock` held by `request::run_locked`, which owns
//! opening reconcile/pass, post-op pass, conflict catch-up, and durability.
use super::state::{End, end_entry};
use super::verdicts::{self, VerdictWrite};
use super::{
    EntryFields, Kind, candidate, delete_cand_ref, entry_json, format_entry, order, pass,
    required_checks, rollback,
};
use crate::error::{Error, Result, err};
use crate::names::{self, Who};
use crate::request::{LockedOutcome, PostPassReply, expect};
use crate::store::{Store, event, now, one, row, rows};
use rusqlite::params;
use serde_json::{Value, json};

/// Safely resolve a commit name to a full commit SHA (`None` when invalid or missing).
pub(crate) fn safe_rev(store: &Store, raw: &str) -> Result<Option<String>> {
    if raw.is_empty() || raw.starts_with('-') || raw.contains(['\0', '\n', '\r']) {
        return Ok(None);
    }
    store.git.rev(raw)
}

/// What the caller wrote when asking to land a version (`enqueue` for `land`).
pub(crate) struct Asked<'a> {
    pub message: &'a str,
    pub files: i64,
    pub observed: Option<&'a Value>,
}

/// Reuse a terminal merge result only if the same inputs evaluated now
/// still yield that outcome, reason and detail. Check refusals are valid
/// only for a still-required check that rejected this exact version.
fn matching_end(
    store: &Store,
    filter: &str,
    args: impl rusqlite::Params,
    main: &str,
    checks: &[String],
) -> Result<Option<i64>> {
    let sql = format!(
        "SELECT id, outcome, reason, detail FROM queue WHERE {filter}
         AND (outcome='noop' OR (outcome='rejected' AND reason IN ('conflict','hook')))
         ORDER BY id DESC"
    );
    let ends: Vec<(i64, String, String, String)> = rows(&store.db, &sql, args)?;
    let Some(&(last, ..)) = ends.first() else {
        return Ok(None);
    };
    // Each filter selects one logical request. All its terminal rows share
    // the version (or revert target and range), regardless of the message.
    let Some(entry) = pass::entries(store, "id=?1", [last])?.pop() else {
        return Ok(None);
    };
    let mut evaluated = None;
    let mut hook_failed = None;
    for (id, outcome, reason, detail) in ends {
        if reason == "hook" {
            if hook_failed.is_none() {
                hook_failed = Some(verdicts::has_version_fail(
                    &store.db,
                    checks,
                    &entry.version,
                )?);
            }
            if hook_failed == Some(true) {
                return Ok(Some(id));
            }
            continue;
        }
        if evaluated.is_none() {
            let tree = store.git.tree_of(main)?;
            let mut batch = crate::merges::MergeBatch::default();
            evaluated = Some(candidate::evaluate(store, &entry, main, &tree, &mut batch)?);
            if batch.has_pending() {
                store.write(|db| batch.flush(db))?;
            }
        }
        if let Some(candidate::BuildOutcome::Ended {
            outcome: o,
            reason: r,
            detail: d,
        }) = &evaluated
            && outcome == *o
            && reason == *r
            && crate::store::parsed(detail) == *d
        {
            return Ok(Some(id));
        }
    }
    Ok(None)
}

/// Format an external landing (recorded in `trunk_landings`, no `queue` row) via the
/// single `format_entry` path: `entry` is `null`, `main` is the landing commit's
/// first parent (main before the landing), and `who` comes from `trunk_landings`.
fn external_landed_entry(
    store: &Store,
    required: &[String],
    change: &str,
    version: &str,
    main_commit: &str,
    created: i64,
) -> Result<Value> {
    let head = one::<Option<String>>(
        &store.db,
        "SELECT head FROM versions WHERE commit_sha=?1",
        [version],
    )?
    .flatten();
    let prev_main = store
        .git
        .commit_info(main_commit)?
        .parents
        .into_iter()
        .next();
    let who = names::landing_who(&store.db, main_commit)?
        .map(|w| w.to_json())
        .unwrap_or(Value::Null);
    format_entry(
        &store.db,
        EntryFields {
            entry: None,
            kind: "land".to_string(),
            change_id: change.to_string(),
            version: version.to_string(),
            message: String::new(),
            outcome: Some("landed".to_string()),
            reason: String::new(),
            detail: Value::Null,
            candidate: Some(main_commit.to_string()),
            main: prev_main,
            attempts: 0,
            enqueued: created,
            ended: Some(created),
            reverts: None,
            to: None,
            upto: None,
            files: 0,
            head,
            who,
        },
        required,
    )
}

/// Read one queue entry by id, failing with `db` if missing.
pub(crate) fn read_entry(store: &Store, id: i64) -> Result<Value> {
    let required = required_checks(store)?;
    entry_json(&store.db, id, &required)?.ok_or_else(|| Error::new("db", "刚写入的排队记录不见了"))
}

/// Enqueue a `land` request (`change` + `version`) under `queue.lock`.
pub(crate) fn enqueue_land(
    store: &Store,
    change_prefix: &str,
    version: &str,
    asked: Asked<'_>,
    cur_main: &str,
) -> Result<LockedOutcome> {
    let required = required_checks(store)?;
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

    // Compare under the same queue lock as insertion or replacement. An
    // empty active queue alone cannot distinguish "never sent" from a
    // request made and canceled between the caller's read and this write.
    if let Some(expected) = asked.observed {
        let actual = super::last_entry(&store.db, &change, &required)?
            .map(|e| json!({"entry":e["entry"],"version":e["version"],"state":e["state"]}))
            .unwrap_or(Value::Null);
        if expected != &actual {
            return Err(expect::changed(
                "queue",
                actual,
                "这个改动的排队记录已经改变，请核对后再决定是否落地",
            ));
        }
    }
    let active: Vec<(i64, String, Option<String>)> = rows(
        &store.db,
        "SELECT id, version, candidate FROM queue
         WHERE change_id=?1 AND outcome IS NULL AND kind='land'
         ORDER BY id",
        [&change],
    )?;
    if let Some((id, _, _)) = active.iter().find(|(_, v, _)| v == version) {
        return Ok(LockedOutcome::PostPass(PostPassReply::Entry(*id)));
    }
    if let Some((main_commit, created)) = order::live_landing_of(&store.db, &change, version)? {
        return match order::landed_entry_id(&store.db, &change, &main_commit)? {
            Some(id) => Ok(LockedOutcome::Done(read_entry(store, id)?)),
            None => Ok(LockedOutcome::Done(external_landed_entry(
                store,
                &required,
                &change,
                version,
                &main_commit,
                created,
            )?)),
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
        return Ok(LockedOutcome::PostPass(PostPassReply::Entry(id)));
    }
    if let Some(id) = matching_end(
        store,
        "kind='land' AND change_id=?1 AND version=?2 AND main_at=?3",
        params![change, version, cur_main],
        cur_main,
        &required,
    )? {
        return Ok(LockedOutcome::Done(read_entry(store, id)?));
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
    Ok(LockedOutcome::PostPass(PostPassReply::Entry(id)))
}

/// Enqueue a `revert` request (`revert` = landing commit on main) under `queue.lock`.
pub(crate) fn enqueue_revert(
    store: &Store,
    raw_landing: &str,
    message: &str,
    who: Option<Who>,
    cur_main: &str,
) -> Result<LockedOutcome> {
    let found = match crate::store::landings::commit_landing(&store.db, raw_landing)? {
        Some(r) => Some(r),
        None => match safe_rev(store, raw_landing)? {
            Some(sha) => crate::store::landings::commit_landing(&store.db, &sha)?,
            None => None,
        },
    };
    let Some(cl) = found else {
        return err("not_found", "主干上没有这次落地");
    };
    // Any landing in `trunk_landings` can be reverted, including one whose version
    // has not reached this center yet (landed on another machine): `rollback`
    // already reverts those, and the revert commit only needs the landing commit.
    let (landing, change, version) = (cl.main_commit, cl.change_id, cl.version);
    if let Some(by) = cl.reverted_by {
        let text = format!("这次落地已经被 {} 撤回了", rollback::short(&by));
        return Err(Error::new("reverted", text).with(json!({"landing": landing, "by": by})));
    }
    if let Some(id) = one::<i64>(
        &store.db,
        "SELECT id FROM queue WHERE kind='revert' AND reverts=?1 AND outcome IS NULL LIMIT 1",
        [&landing],
    )? {
        return Ok(LockedOutcome::PostPass(PostPassReply::Entry(id)));
    }
    if let Some(id) = matching_end(
        store,
        "kind='revert' AND reverts=?1 AND main_at=?2",
        params![landing, cur_main],
        cur_main,
        &[],
    )? {
        return Ok(LockedOutcome::Done(read_entry(store, id)?));
    }
    let initiator = match who {
        Some(w) => w,
        None => names::store_local_who(store)?,
    };
    let who_text = initiator.to_json().to_string();
    let id = store.write(|db| {
        db.execute(
            "INSERT INTO queue(kind, change_id, version, reverts, who, message, files, enqueued)
             VALUES('revert', ?1, ?2, ?3, ?4, ?5, 0, ?6)",
            params![change, version, landing, who_text, message, now()],
        )?;
        let id = db.last_insert_rowid();
        let data = json!({"entry": id, "kind": "revert", "version": version, "reverts": landing});
        event(db, "enqueued", Some(&change), data)?;
        Ok(id)
    })?;
    Ok(LockedOutcome::PostPass(PostPassReply::Entry(id)))
}

/// Enqueue a `rollback` request (`to` + required `expect.main`) under `queue.lock`.
pub(crate) fn enqueue_rollback(
    store: &Store,
    to: &str,
    expect_main: &str,
    message: &str,
    who: Option<Who>,
    cur_main: &str,
) -> Result<LockedOutcome> {
    let exp_sha = safe_rev(store, expect_main)?;
    if exp_sha.as_deref() != Some(cur_main) {
        let text = format!(
            "主干已经不在 {}，在 {}：退回会把请求时没看到的落地也退掉",
            rollback::short(expect_main),
            rollback::short(cur_main)
        );
        return Err(expect::changed("main", json!(cur_main), text));
    }
    let Some(target) = safe_rev(store, to)? else {
        return err("not_found", format!("没有提交 {to}"));
    };
    if target == cur_main {
        return err("empty", "主干就在这个提交上，没有要退的");
    }
    if !rollback::on_main_line(store, &target, cur_main)? {
        let at = rollback::short(&target);
        let text = format!("{at} 不在主干的第一父提交这条线上，主干退不到那里");
        return Err(Error::new("not_on_main", text).with(json!({"to": target, "main": cur_main})));
    }
    if let Some(id) = one::<i64>(
        &store.db,
        "SELECT id FROM queue
         WHERE kind='rollback' AND target=?1 AND upto=?2 AND outcome IS NULL
         LIMIT 1",
        params![target, cur_main],
    )? {
        return Ok(LockedOutcome::PostPass(PostPassReply::Entry(id)));
    }
    if let Some(id) = matching_end(
        store,
        "kind='rollback' AND target=?1 AND upto=?2 AND main_at=?2",
        params![target, cur_main],
        cur_main,
        &[],
    )? {
        return Ok(LockedOutcome::Done(read_entry(store, id)?));
    }
    let initiator = match who {
        Some(w) => w,
        None => names::store_local_who(store)?,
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
    Ok(LockedOutcome::PostPass(PostPassReply::Entry(id)))
}

/// Cancel queue entry `id` under `queue.lock`, optionally checking `expect.version`.
pub(crate) fn cancel(
    store: &Store,
    id: i64,
    expect_version: Option<Option<&str>>,
    cur_main: &str,
) -> Result<LockedOutcome> {
    type Row = (String, String, Option<String>);
    let Some((kind_str, version, outcome)) = row::<Row>(
        &store.db,
        "SELECT kind, version, outcome FROM queue WHERE id=?1",
        [id],
    )?
    else {
        return err("not_found", format!("没有排队记录 {id}"));
    };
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
    if outcome.is_none() {
        end_entry(
            store,
            id,
            End {
                outcome: "canceled",
                reason: "canceled",
                detail: &Value::Null,
                main_at: Some(cur_main),
            },
        )?;
    }
    let required = required_checks(store)?;
    let item = entry_json(&store.db, id, &required)?
        .ok_or_else(|| Error::new("not_found", format!("没有排队记录 {id}")))?;
    Ok(LockedOutcome::Done(item))
}

/// Write or withdraw a verdict under `queue.lock`.
///
/// A verdict row that does not emit a new event (e.g. a `pass` that waits on
/// another check, or withdrawing a verdict) does not need a standalone fsync:
/// if lost on power cut, the CLI runner re-asks the missing check. Any verdict
/// that produces an event (`waiting`, `rejected`, `landed`, `candidate`) is
/// made durable before the reply leaves by `request::handle`.
pub(crate) fn verdict(
    store: &Store,
    write: &VerdictWrite<'_>,
    cur_main: &str,
) -> Result<LockedOutcome> {
    let resolved = safe_rev(store, write.commit)?;
    if let Some(sha) = resolved.as_deref() {
        pass::recheck_target(store, sha, cur_main)?;
    }
    let used = match resolved.as_deref() {
        Some(sha) => verdicts::is_active_verdict_target(&store.db, sha)?,
        None => false,
    };
    let is_target = match resolved.as_deref() {
        Some(sha) => verdicts::is_verdict_target(store, sha, cur_main)?,
        None => false,
    };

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
        store.write(|db| verdicts::commit_verdict_in(db, &adjusted))?;
    }

    let reply = json!({
        "used": used,
        "by": write.by,
        "commit": resolved.as_deref().unwrap_or(write.commit),
        "decision": write.decision.map(verdicts::Decision::as_str),
    });
    Ok(LockedOutcome::PostPass(PostPassReply::Value(reply)))
}
