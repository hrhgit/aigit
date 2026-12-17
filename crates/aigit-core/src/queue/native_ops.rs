use super::{End, EntryFields, Kind, LandMatch, NewEntry};
use crate::error::{Error, Result, err};
use crate::names::Who;
use crate::queue::verdicts::VerdictWrite;
use crate::request::{LockedOutcome, PostPassReply, expect};
use crate::store::native::{Index, Version};
use crate::store::{Connection, Store, now, parsed};
use serde_json::{Value, json};

fn matching_end(store: &Store, request: LandMatch<'_>, main: &str) -> Result<Option<i64>> {
    let Some((id, outcome, reason, detail)) = super::native::terminal(&store.db, request, main)?
        .into_iter()
        .next()
    else {
        return Ok(None);
    };
    let Some(mut entry) = super::native::entries(store, super::Selection::Id(id))?.pop() else {
        return Ok(None);
    };
    let tree = store.git.tree_of(main)?;
    let mut batch = crate::merges::MergeBatch::default();
    let evaluated = super::candidate::evaluate(store, &entry, main, &tree, &mut batch)?;
    if batch.has_pending() {
        store.write(|db| batch.flush(db))?;
    }
    if let super::candidate::BuildOutcome::Ended {
        outcome: current,
        reason: current_reason,
        detail: current_detail,
    } = evaluated
        && current == outcome
        && current_reason == reason
        && crate::store::parsed(detail) == current_detail
    {
        return Ok(Some(id));
    }
    Ok(None)
}

pub(crate) struct Asked<'a> {
    pub message: &'a str,
    pub files: i64,
    pub observed: Option<&'a Value>,
}

pub(crate) fn safe_rev(store: &Store, raw: &str) -> Result<Option<String>> {
    if raw.is_empty() || raw.starts_with('-') || raw.contains(['\0', '\n', '\r']) {
        return Ok(None);
    }
    store.git.rev(raw)
}

pub(crate) fn read_entry(store: &Store, id: i64) -> Result<Value> {
    let required = super::required_checks(store)?;
    super::native::entry_json(&store.db, id, &required)?
        .ok_or_else(|| Error::new("not_found", format!("没有排队记录 {id}")))
}

fn insert(
    store: &Store,
    request: LandMatch<'_>,
    change: &str,
    version: &str,
    message: &str,
    files: i64,
    who: Option<&str>,
    kind: &str,
) -> Result<LockedOutcome> {
    let id = store.write(|db| {
        let id = super::native::insert(
            db,
            NewEntry {
                request,
                change,
                version,
                message,
                files,
                who,
            },
        )?;
        crate::store::event(
            db,
            "enqueued",
            (!change.is_empty()).then_some(change),
            json!({"entry": id, "kind": kind, "version": version}),
        )?;
        Ok(id)
    })?;
    Ok(LockedOutcome::PostPass(PostPassReply::Entry(id)))
}

pub(crate) fn enqueue_land(
    store: &Store,
    change_prefix: &str,
    version: &str,
    asked: Asked<'_>,
    _cur_main: &str,
) -> Result<LockedOutcome> {
    let change = crate::publish::resolve(&store.db, change_prefix)?;
    let Some(v) = Version::get(&store.db, version)?.filter(|v| v.change == change) else {
        return err("not_found", "这个改动没有这个版本");
    };
    if let Some(expected) = asked.observed {
        let required = super::required_checks(store)?;
        let actual = super::native::last_entry(&store.db, &change, &required)?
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
    if let Some(id) = super::native::active_matches(
        &store.db,
        LandMatch::Land {
            change: &change,
            version,
        },
    )?
    .into_iter()
    .next()
    {
        return Ok(LockedOutcome::PostPass(PostPassReply::Entry(id)));
    }
    if let Some((id, old_version, old_candidate)) = super::native::active_land(&store.db, &change)?
        .into_iter()
        .next()
    {
        store.write(|db| {
            if let Some(old) = old_candidate.as_deref() {
                super::verdicts::delete_for_commit(db, old)?;
            }
            super::native::replace(db, id, version, asked.message, asked.files)?;
            crate::store::event(
                db,
                "enqueued",
                Some(&change),
                json!({"entry":id,"kind":"land","version":version,"replaces":old_version}),
            )?;
            Ok(())
        })?;
        store.delete_candidate_ref(id);
        return Ok(LockedOutcome::PostPass(PostPassReply::Entry(id)));
    }
    if let Some(id) = matching_end(
        store,
        LandMatch::Land {
            change: &change,
            version,
        },
        _cur_main,
    )? {
        return Ok(LockedOutcome::Done(read_entry(store, id)?));
    }
    insert(
        store,
        LandMatch::Land {
            change: &change,
            version,
        },
        &change,
        version,
        asked.message,
        asked.files,
        None,
        "land",
    )
}

pub(crate) fn enqueue_revert(
    store: &Store,
    landing: &str,
    message: &str,
    who: Option<Who>,
    cur_main: &str,
) -> Result<LockedOutcome> {
    let found = crate::store::landings::commit_landing(&store.db, landing)?
        .ok_or_else(|| Error::new("not_found", "主干上没有这次落地"))?;
    let who = who.map(|w| w.to_json().to_string());
    if let Some(id) = matching_end(store, LandMatch::Revert { landing }, cur_main)? {
        return Ok(LockedOutcome::Done(read_entry(store, id)?));
    }
    insert(
        store,
        LandMatch::Revert { landing },
        &found.change_id,
        &found.version,
        message,
        0,
        who.as_deref(),
        "revert",
    )
}

pub(crate) fn enqueue_rollback(
    store: &Store,
    target: &str,
    upto: &str,
    message: &str,
    who: Option<Who>,
    cur_main: &str,
) -> Result<LockedOutcome> {
    let Some(expected) = safe_rev(store, upto)? else {
        return Err(expect::changed(
            "main",
            json!(cur_main),
            "主干已经改变，未排退回",
        ));
    };
    if expected != cur_main {
        return Err(expect::changed(
            "main",
            json!(cur_main),
            "主干已经改变，未排退回",
        ));
    }
    let who = who.map(|w| w.to_json().to_string());
    insert(
        store,
        LandMatch::Rollback { target, upto },
        "",
        "",
        message,
        0,
        who.as_deref(),
        "rollback",
    )
}

pub(crate) fn cancel(
    store: &Store,
    id: i64,
    expect_version: Option<Option<&str>>,
    cur_main: &str,
) -> Result<LockedOutcome> {
    if let Some(expected) = expect_version {
        let actual = store.read_snapshot(|db| {
            Ok(super::native::cancel_fields(db, id)?
                .and_then(|(kind, version, _)| (kind == "land").then_some(version)))
        })?;
        if actual.as_deref() != expected {
            return Err(expect::changed(
                "version",
                json!(actual),
                "这条想落排的版本已经变了，未取消",
            ));
        }
    }
    let moved = store.write(|db| {
        super::end_entry_in(
            db,
            id,
            End {
                outcome: "canceled",
                reason: "canceled",
                detail: &Value::Null,
                main_at: Some(cur_main),
            },
        )
    })?;
    if !moved && super::native::is_active(&store.db, id)? {
        return Err(Error::new("db", "队列记录状态没有改变"));
    }
    Ok(LockedOutcome::Done(read_entry(store, id)?))
}

pub(crate) fn verdict(
    store: &Store,
    write: &VerdictWrite<'_>,
    cur_main: &str,
) -> Result<LockedOutcome> {
    let resolved = safe_rev(store, write.commit)?;
    if let Some(sha) = resolved.as_deref() {
        super::native_pass::recheck_target(store, sha, cur_main)?;
    }
    let used = match resolved.as_deref() {
        Some(sha) => crate::queue::verdicts::is_active_verdict_target(&store.db, sha)?,
        None => false,
    };
    let is_target = match resolved.as_deref() {
        Some(sha) => crate::queue::verdicts::is_verdict_target(store, sha, cur_main)?,
        None => false,
    };
    if is_target {
        let commit = resolved.as_deref().unwrap();
        let adjusted = VerdictWrite {
            by: write.by,
            commit,
            decision: write.decision,
            message: write.message,
            paths: write.paths.clone(),
            auto: write.auto,
            infra: write.infra,
        };
        store.write(|db| crate::queue::verdicts::commit_verdict_in(db, &adjusted))?;
    }
    Ok(LockedOutcome::PostPass(PostPassReply::Value(json!({
        "used": used,
        "by": write.by,
        "commit": resolved.as_deref().unwrap_or(write.commit),
        "decision": write.decision.map(|d| d.as_str()),
    }))))
}
