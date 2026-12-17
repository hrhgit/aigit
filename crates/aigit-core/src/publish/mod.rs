//! Duty 1: record the versions of a change and what each is based on.
#[cfg(not(feature = "native-store"))]
mod changes;
#[cfg(feature = "native-store")]
#[path = "changes/native_query.rs"]
mod changes;
mod filter;
#[cfg(feature = "native-store")]
mod native;
mod query;
pub(crate) use changes::{changes, one_change_in};
pub(crate) use filter::{ChangesAsk, With};
pub(crate) use query::resolve;

use crate::conflict;
use crate::error::{Error, Result, err};
use crate::message::trailers;
use crate::names::parse_label;
use crate::queue::{self, End};
use crate::request::LockedOutcome;
use crate::store::Connection;
use crate::store::{Store, event, failpoint, mark_stale, now, one, row, rows, test_pause};
use rusqlite::{Row, params};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

/// What a merge or conflict pass needs to know about one version.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct VersionSnap {
    pub change: String,
    pub version: String,
    pub seq: i64,
    pub tree: String,
    pub base: String,
}

const VERSION_SNAP: &str =
    "SELECT v.change_id, v.commit_sha, v.seq, v.tree, v.base FROM versions v";

impl TryFrom<&Row<'_>> for VersionSnap {
    type Error = rusqlite::Error;
    fn try_from(r: &Row) -> rusqlite::Result<VersionSnap> {
        let (change, version, seq, tree, base) = r.try_into()?;
        Ok(VersionSnap {
            change,
            version,
            seq,
            tree,
            base,
        })
    }
}

/// The newest version of one change.
#[cfg(not(feature = "native-store"))]
pub(crate) fn latest_version(db: &Connection, change: &str) -> Result<Option<VersionSnap>> {
    let sql = format!("{VERSION_SNAP} WHERE v.change_id=?1 ORDER BY v.seq DESC LIMIT 1");
    row(db, &sql, [change])
}

/// The newest version of every open change.
#[cfg(not(feature = "native-store"))]
pub(crate) fn latest_open(db: &Connection) -> Result<Vec<VersionSnap>> {
    let sql = format!(
        "{VERSION_SNAP} JOIN changes c ON c.id=v.change_id WHERE c.state='open'
         AND v.seq=(SELECT MAX(seq) FROM versions WHERE change_id=c.id) ORDER BY v.change_id"
    );
    rows(db, &sql, [])
}

#[cfg(feature = "native-store")]
pub(crate) use native::{latest_open, latest_version};

/// Change ids are lowercase hex, so they are safe inside ref names.
pub(crate) fn check_id(id: &str) -> Result<()> {
    let hex = |b: u8| b.is_ascii_digit() || (b'a'..=b'f').contains(&b);
    if !(8..=64).contains(&id.len()) || !id.bytes().all(hex) {
        return err("invalid", format!("改动号不合法：{id}"));
    }
    Ok(())
}

/// Arguments for `op: "publish"`.
pub(crate) struct PublishAsk<'a> {
    pub change: &'a str,
    pub commit: &'a str,
    pub expect_latest: Option<Option<&'a str>>,
    pub title: Option<&'a str>,
    pub dir: Option<&'a Value>,
    pub head: Option<&'a str>,
}

/// Validated git-side facts for `publish`, prepared outside any SQLite write lock.
struct PreparedPublish {
    change: String,
    commit: String,
    base: String,
    tree: String,
    subject: String,
    who: crate::names::Who,
    labels: String,
    expect_latest: Option<Option<String>>,
    title: Option<String>,
    dir: Option<Value>,
    head: Option<String>,
    version_ref: String,
    created_ref: bool,
}

/// End-to-end `op: "publish"` on an already-reconciled `main`:
/// 1. validate commit/trailers and write `refs/aigit/v/<change>/<commit>` outside SQLite lock;
/// 2. commit SQLite transaction (deleting newly created ref on error);
/// 3. refresh scoped conflicts and return the fresh change view with `added`.
pub(crate) fn publish(store: &Store, main: &str, ask: PublishAsk<'_>) -> Result<Value> {
    let prep = prepare_publish(store, main, ask)?;
    let (added, promoted) = match store.write(|db| commit_publish(db, &prep)) {
        Ok(res) => res,
        Err(error) => {
            if prep.created_ref {
                store.git.delete_ref(&prep.version_ref);
            }
            return Err(error);
        }
    };
    after_publish(store, &prep.change, added, promoted);
    test_pause("publish_after_refresh");
    let required = queue::required_checks(store)?;
    let mut fresh = one_change_in(&store.db, &prep.change, &With::status_like(), &required)?;
    fresh["added"] = json!(added);
    Ok(fresh)
}

fn prepare_publish(store: &Store, main: &str, ask: PublishAsk<'_>) -> Result<PreparedPublish> {
    let change = ask.change;
    check_id(change)?;
    let info = store.git.commit_info(ask.commit)?;
    let commit = info.sha.clone();
    if info.parents.len() != 1 {
        return err("invalid", "版本提交必须恰好有一个父提交，也就是它的基线");
    }
    let base = info.parents[0].clone();
    if !store.git.is_ancestor(&base, main)? {
        return err("invalid", "版本的基线不在主干的历史上")
            .map_err(|e| e.with(json!({"base": base, "main": main})));
    }
    // Submodule pointers are not carried: a version may not add, move or drop one.
    let changed = store.changed(&store.git.tree_of(&base)?, &info.tree)?;
    let links: Vec<String> = changed.into_iter().filter(|f| f.1).map(|f| f.0).collect();
    if !links.is_empty() {
        let text = "这个版本改了子模块（或内嵌仓库）的指向，aigit 现在不带这种改动。如果只是这个目录的子模块没跟上主干，运行 git submodule update 后再试；要改指向，用 git 提交之后把主干移到那个提交上（git update-ref refs/aigit/main <提交>）";
        return Err(Error::new("submodule", text).with(json!({"paths": links})));
    }
    if info.trailers(trailers::CHANGE).last().map(String::as_str) != Some(change) {
        return err(
            "invalid",
            "版本提交的说明里没有写明它属于这个改动（Aigit-Change）",
        );
    }
    let who = crate::names::from_commit_strict(&info.author, &info.message)?;
    let mut labels = Map::new();
    for label in info.trailers(trailers::LABEL) {
        let Some((k, v)) = parse_label(&label) else {
            return err(
                "invalid",
                format!(
                    "Aigit-Label 要写成一行 键=值，键不能空：{}",
                    label.escape_debug()
                ),
            );
        };
        labels.insert(k.to_string(), json!(v));
    }
    // Reject already-closed changes before writing a version ref so a stale
    // caller does not leave an orphan `refs/aigit/v/<change>/<commit>` behind.
    #[cfg(feature = "native-store")]
    let closed = native::change_state(&store.db, change)?.is_some_and(|s| s != "open");
    #[cfg(not(feature = "native-store"))]
    let closed = one::<String>(&store.db, "SELECT state FROM changes WHERE id=?1", [change])?
        .is_some_and(|s| s != "open");
    if closed {
        return err("closed", "这个改动已经关闭，不能再发布版本");
    }
    // The ref first: a ref without a row is harmless, a row without a ref could
    // lose its commit. On transaction failure, `publish()` deletes `version_ref`
    // when `created_ref` is true.
    let version_ref = format!("refs/aigit/v/{change}/{commit}");
    let created_ref = !store.git.has_ref(&version_ref)?;
    store
        .git
        .update_ref(&version_ref, &commit, None, None)?
        .require_moved(&version_ref)?;
    Ok(PreparedPublish {
        change: change.to_string(),
        commit,
        base,
        tree: info.tree.clone(),
        subject: info.subject().to_string(),
        who,
        labels: Value::Object(labels).to_string(),
        expect_latest: ask.expect_latest.map(|e| e.map(str::to_string)),
        title: ask.title.map(str::to_string),
        dir: ask.dir.cloned(),
        head: ask.head.filter(|h| !h.is_empty()).map(str::to_string),
        version_ref,
        created_ref,
    })
}

#[cfg(not(feature = "native-store"))]
fn upsert_change_for_publish(
    db: &Connection,
    p: &PreparedPublish,
    who_json: &Value,
    now_ts: i64,
) -> Result<()> {
    let change = p.change.as_str();
    let state: Option<String> = one(db, "SELECT state FROM changes WHERE id=?1", [change])?;
    let dir_field = |k: &str| {
        p.dir
            .as_ref()
            .and_then(|d| d.get(k))
            .and_then(Value::as_str)
    };
    match state.as_deref() {
        None => {
            let shown_title = p.title.as_deref().unwrap_or(&p.subject);
            let (origin_time, attached) = if p.dir.is_some() {
                (Some(now_ts), 1i64)
            } else {
                (None, 0i64)
            };
            db.execute(
                "INSERT INTO changes(id, title, name, created, time, machine, path, dir_id, git_dir, attached)
                 VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
                params![
                    change,
                    shown_title,
                    p.who.name,
                    now_ts,
                    origin_time,
                    dir_field("machine"),
                    dir_field("path"),
                    dir_field("id"),
                    dir_field("git_dir"),
                    attached,
                ],
            )?;
            event(
                db,
                "opened",
                Some(change),
                json!({"title": shown_title, "name": p.who.name, "who": who_json}),
            )?;
        }
        Some("open") => {
            let new_title = p.title.as_deref().filter(|t| !t.is_empty());
            if p.dir.is_some() {
                db.prepare_cached(
                    "UPDATE changes
                     SET title=COALESCE(?2, title), name=?3,
                         time=?4, machine=?5, path=?6, dir_id=?7, git_dir=?8, attached=1
                     WHERE id=?1",
                )?
                .execute(params![
                    change,
                    new_title,
                    p.who.name.as_str(),
                    now_ts,
                    dir_field("machine"),
                    dir_field("path"),
                    dir_field("id"),
                    dir_field("git_dir"),
                ])?;
            } else if let Some(t) = new_title {
                db.execute(
                    "UPDATE changes SET title=?2, name=?3 WHERE id=?1",
                    [change, t, p.who.name.as_str()],
                )?;
            } else {
                db.execute(
                    "UPDATE changes SET name=?2 WHERE id=?1",
                    [change, p.who.name.as_str()],
                )?;
            }
        }
        Some(_) => return err("closed", "这个改动已经关闭，不能再发布版本"),
    }
    Ok(())
}

/// Phase 2 of `publish`: pure-SQLite write transaction recording the version.
/// Returns `(added, promoted_pending)`.
#[cfg(not(feature = "native-store"))]
fn commit_publish(db: &Connection, p: &PreparedPublish) -> Result<(bool, bool)> {
    let change = p.change.as_str();
    let sql = "SELECT change_id FROM versions WHERE commit_sha=?1";
    if let Some(owner) = one::<String>(db, sql, [&p.commit])? {
        if owner != change {
            return err("invalid", "这个提交已经是另一个改动的版本");
        }
        let state: Option<String> = one(db, "SELECT state FROM changes WHERE id=?1", [change])?;
        if state.as_deref() != Some("open") {
            return err("closed", "这个改动已经关闭，不能再发布版本");
        }
        if let Some(head) = p.head.as_deref() {
            db.execute(
                "UPDATE versions SET head=?2 WHERE commit_sha=?1 AND change_id=?3
                 AND seq=(SELECT MAX(seq) FROM versions WHERE change_id=?3)",
                params![p.commit, head, change],
            )?;
        }
        note_origin(db, change, p.dir.as_ref())?;
        return Ok((false, false));
    }
    let who_json = p.who.to_json();
    let now_ts = now();
    upsert_change_for_publish(db, p, &who_json, now_ts)?;
    let latest = latest_version(db, change)?;
    if let Some(expected) = &p.expect_latest {
        let actual = latest.as_ref().map(|l| l.version.as_str());
        if actual != expected.as_deref() {
            return Err(crate::request::expect::changed(
                "latest",
                json!(actual),
                "这个改动已经有了更新的版本，先接上它再发布",
            ));
        }
    }
    let seq = latest.map(|l| l.seq).unwrap_or(0) + 1;
    db.execute(
        "INSERT INTO versions(commit_sha, change_id, seq, tree, base, name, email, title, labels, created, machine, machine_id, agent, head)
         VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)",
        params![
            p.commit,
            change,
            seq,
            p.tree,
            p.base,
            p.who.name,
            p.who.email,
            p.subject,
            p.labels,
            now_ts,
            p.who.machine,
            p.who.machine_id,
            p.who.agent,
            p.head,
        ],
    )?;
    event(
        db,
        "version",
        Some(change),
        json!({"version": p.commit, "seq": seq, "base": p.base, "tree": p.tree, "who": who_json}),
    )?;
    let promoted = crate::store::landings::promote_on_publish(db, change, &p.commit)?;
    mark_stale(db, if promoted { "" } else { change })?;
    Ok((true, promoted))
}

/// Phase 3 of `publish`: advisory conflict refresh outside SQLite's write lock.
fn after_publish(store: &Store, change: &str, added: bool, promoted: bool) {
    if !added {
        return;
    }
    failpoint("after_version");
    let scope = (!promoted).then_some(change);
    if let Err(error) = conflict::refresh(store, scope) {
        store.note_refresh_error(error);
    }
}

/// Record where `change` was last published from (`dir` of `publish`), and that
/// the directory there is at work on it (`attached`) until closed (`commit_close`).
#[cfg(not(feature = "native-store"))]
fn note_origin(db: &Connection, change: &str, dir: Option<&Value>) -> Result<()> {
    let Some(dir) = dir else {
        return Ok(());
    };
    let field = |k: &str| dir.get(k).and_then(Value::as_str);
    db.prepare_cached(
        "UPDATE changes
         SET time=?2, machine=?3, path=?4, dir_id=?5, git_dir=?6, attached=1
         WHERE id=?1",
    )?
    .execute(params![
        change,
        now(),
        field("machine"),
        field("path"),
        field("id"),
        field("git_dir"),
    ])?;
    Ok(())
}

/// Close `change` under `queue.lock` held by `request::run_locked`.
pub(crate) fn close_change(
    store: &Store,
    change_prefix: &str,
    reason: &str,
    expect_not_queued: bool,
    cur_main: &str,
) -> Result<LockedOutcome> {
    let required = queue::required_checks(store)?;
    let change = resolve(&store.db, change_prefix)?;
    let (out, canceled) = store.write(|db| {
        let canceled = commit_close(db, &change, reason, expect_not_queued, cur_main)?;
        let out = one_change_in(db, &change, &With::status_like(), &required)?;
        Ok((out, canceled))
    })?;
    for id in canceled {
        store.delete_candidate_ref(id);
    }
    Ok(LockedOutcome::Done(out))
}

/// Pure-SQLite close transaction; returns canceled active `land` entry ids.
#[cfg(not(feature = "native-store"))]
fn commit_close(
    db: &Connection,
    change: &str,
    reason: &str,
    expect_not_queued: bool,
    cur_main: &str,
) -> Result<Vec<i64>> {
    if expect_not_queued
        && one::<i64>(
            db,
            "SELECT 1 FROM queue WHERE change_id=?1 AND outcome IS NULL AND kind='land' LIMIT 1",
            [change],
        )?
        .is_some()
    {
        return Err(crate::request::expect::changed(
            "queued",
            json!(true),
            "这个改动还有没结束的落地请求，未关闭",
        ));
    }
    let n = db.execute(
        "UPDATE changes SET state='closed', closed=?2, close_reason=?3, attached=0 WHERE id=?1 AND state='open'",
        params![change, now(), reason],
    )?;
    if n == 0 {
        // Idempotent cleanup: ensure an already-closed change never stays attached.
        db.execute(
            "UPDATE changes SET attached=0 WHERE id=?1 AND state<>'open' AND attached<>0",
            [change],
        )?;
        return Ok(vec![]);
    }
    let active: Vec<i64> = crate::store::column(
        db,
        "SELECT id FROM queue
         WHERE change_id=?1 AND outcome IS NULL AND kind='land'
         ORDER BY id",
        [change],
    )?;
    let mut canceled = Vec::new();
    for id in active {
        let end = End {
            outcome: "canceled",
            reason: "closed",
            detail: &Value::Null,
            main_at: Some(cur_main),
        };
        if queue::end_entry_in(db, id, end)? {
            canceled.push(id);
        }
    }
    event(db, "closed", Some(change), json!({"reason": reason}))?;
    conflict::purge(db)?;
    Ok(canceled)
}

#[cfg(feature = "native-store")]
fn commit_publish(db: &Connection, p: &PreparedPublish) -> Result<(bool, bool)> {
    if let Some(owner) = native::version_owner(db, &p.commit)? {
        if owner.0 != p.change {
            return err("invalid", "这个提交已经是另一个改动的版本");
        }
        if native::change_state(db, &p.change)?.as_deref() != Some("open") {
            return err("closed", "这个改动已经关闭，不能再发布版本");
        }
        native::update_head(db, &p.commit, &p.change, p.head.as_deref().unwrap_or(""))?;
        native::note_origin(db, &p.change, p.dir.as_ref())?;
        return Ok((false, false));
    }
    let who = p.who.to_json();
    let now_ts = now();
    native::upsert_change_for_publish(db, p, &who, now_ts)?;
    let latest = native::latest_version(db, &p.change)?;
    if let Some(expected) = &p.expect_latest {
        let actual = latest.as_ref().map(|v| v.version.as_str());
        if actual != expected.as_deref() {
            return Err(crate::request::expect::changed(
                "latest",
                json!(actual),
                "这个改动已经有了更新的版本，先接上它再发布",
            ));
        }
    }
    let seq = latest.map_or(1, |v| v.seq + 1);
    native::insert_version(db, p, seq, now_ts)?;
    event(
        db,
        "version",
        Some(&p.change),
        json!({
            "version": p.commit, "seq": seq, "base": p.base, "tree": p.tree, "who": who
        }),
    )?;
    let promoted = crate::store::landings::promote_on_publish(db, &p.change, &p.commit)?;
    mark_stale(db, if promoted { "" } else { &p.change })?;
    Ok((true, promoted))
}

#[cfg(feature = "native-store")]
fn upsert_change_for_publish(
    db: &Connection,
    p: &PreparedPublish,
    who: &Value,
    time: i64,
) -> Result<()> {
    native::upsert_change_for_publish(db, p, who, time)
}

#[cfg(feature = "native-store")]
fn note_origin(db: &Connection, change: &str, dir: Option<&Value>) -> Result<()> {
    native::note_origin(db, change, dir)
}

#[cfg(feature = "native-store")]
fn commit_close(
    db: &Connection,
    change: &str,
    reason: &str,
    expect_not_queued: bool,
    cur_main: &str,
) -> Result<Vec<i64>> {
    if expect_not_queued && !queue::active_land_ids(db, change)?.is_empty() {
        return Err(crate::request::expect::changed(
            "queued",
            json!(true),
            "这个改动还有没结束的落地请求，未关闭",
        ));
    }
    if !native::close(db, change, reason)? {
        return Ok(Vec::new());
    }
    let mut canceled = Vec::new();
    for id in queue::active_land_ids(db, change)? {
        let end = End {
            outcome: "canceled",
            reason: "closed",
            detail: &Value::Null,
            main_at: Some(cur_main),
        };
        if queue::end_entry_in(db, id, end)? {
            canceled.push(id);
        }
    }
    conflict::purge(db)?;
    Ok(canceled)
}
