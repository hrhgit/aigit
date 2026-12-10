//! Duty 1: record the versions of a change and what each is based on.
mod changes;
mod filter;
mod query;
pub(crate) use changes::{changes, one_change_in};
pub(crate) use filter::{ChangesAsk, With};
pub(crate) use query::resolve;

use crate::conflict;
use crate::error::{Error, Result, err};
use crate::message::trailers;
use crate::names::parse_label;
use crate::queue;
use crate::store::{Store, event, failpoint, mark_stale, now, one, row, rows};
use rusqlite::{Connection, Row, params};
use serde_json::{Map, Value, json};

/// What a merge or conflict pass needs to know about one version.
#[derive(Clone, Debug)]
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
pub(crate) fn latest_version(db: &Connection, change: &str) -> Result<Option<VersionSnap>> {
    let sql = format!("{VERSION_SNAP} WHERE v.change_id=?1 ORDER BY v.seq DESC LIMIT 1");
    row(db, &sql, [change])
}

/// The newest version of every open change.
pub(crate) fn latest_open(db: &Connection) -> Result<Vec<VersionSnap>> {
    let sql = format!(
        "{VERSION_SNAP} JOIN changes c ON c.id=v.change_id WHERE c.state='open'
         AND v.seq=(SELECT MAX(seq) FROM versions WHERE change_id=c.id) ORDER BY v.change_id"
    );
    rows(db, &sql, [])
}

/// Change ids are lowercase hex, so they are safe inside ref names.
pub(crate) fn check_id(id: &str) -> Result<()> {
    let hex = |b: u8| b.is_ascii_digit() || (b'a'..=b'f').contains(&b);
    if !(8..=64).contains(&id.len()) || !id.bytes().all(hex) {
        return err("invalid", format!("改动号不合法：{id}"));
    }
    Ok(())
}

/// Validated git-side facts for `publish`, prepared outside any SQLite write lock.
pub(crate) struct PreparedPublish {
    pub change: String,
    pub commit: String,
    pub base: String,
    pub tree: String,
    pub subject: String,
    pub who: crate::names::Who,
    pub labels: String,
    pub expect_latest: Option<Option<String>>,
    pub title: Option<String>,
    pub dir: Option<Value>,
    pub head: Option<String>,
    pub version_ref: String,
    pub created_ref: bool,
}

/// Phase 1 of `publish`: validate commit/trailers, reconcile main, and write
/// the content-addressed version ref — all outside SQLite's write lock.
pub(crate) fn prepare_publish(
    store: &Store,
    change: &str,
    commit: &str,
    expect_latest: Option<Option<&str>>,
    title: Option<&str>,
    dir: Option<&Value>,
    head: Option<&str>,
) -> Result<PreparedPublish> {
    check_id(change)?;
    let main = store.reconcile_for_write()?;
    let info = store.git.commit_info(commit)?;
    let commit = info.sha.clone();
    if info.parents.len() != 1 {
        return err("invalid", "版本提交必须恰好有一个父提交，也就是它的基线");
    }
    let base = info.parents[0].clone();
    if !store.git.is_ancestor(&base, &main)? {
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
    if one::<String>(&store.db, "SELECT state FROM changes WHERE id=?1", [change])?
        .is_some_and(|s| s != "open")
    {
        return err("closed", "这个改动已经关闭，不能再发布版本");
    }
    // The ref first: a ref without a row is harmless, a row without a ref could
    // lose its commit. If the write transaction fails (e.g. raced `closed` or
    // `changed`), `request::answer` deletes `version_ref` when `created_ref` is true.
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
        expect_latest: expect_latest.map(|e| e.map(str::to_string)),
        title: title.map(str::to_string),
        dir: dir.cloned(),
        head: head.filter(|h| !h.is_empty()).map(str::to_string),
        version_ref,
        created_ref,
    })
}

/// Phase 2 of `publish`: pure-SQLite write transaction recording the version.
pub(crate) fn commit_publish(db: &Connection, p: &PreparedPublish) -> Result<bool> {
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
        return Ok(false);
    }
    let state: Option<String> = one(db, "SELECT state FROM changes WHERE id=?1", [change])?;
    let who_json = p.who.to_json();
    let dir_field = |k: &str| {
        p.dir
            .as_ref()
            .and_then(|d| d.get(k))
            .and_then(Value::as_str)
    };
    let now_ts = now();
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
    mark_stale(db, change)?;
    Ok(true)
}

/// Phase 3 of `publish`: advisory conflict refresh outside SQLite's write lock.
/// Returns `true` when refresh succeeded and callers may re-read fresh conflicts.
pub(crate) fn after_publish(store: &Store, change: &str, added: bool) -> bool {
    if !added {
        return false;
    }
    failpoint("after_version");
    match conflict::refresh(store, Some(change)) {
        Ok(()) => true,
        Err(error) => {
            store.note_refresh_error(error);
            false
        }
    }
}

/// Where `change` was last published from, as the publisher said (`dir`
/// of `publish`), and that the directory there is at work on it
/// (`attached`) until the change is closed (`commit_close`, same write). Kept
/// after the change is closed: whoever finds a landing of it later still
/// finds where it was worked on. A change a revert opens again stays
/// unattached until some directory publishes it again.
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

/// Close `change` under `queue.lock` so canceling its active `land` entry is
/// mutually exclusive with `queue::pass`.
pub(crate) fn close_change(
    store: &Store,
    change_prefix: &str,
    reason: &str,
    expect_not_queued: bool,
) -> Result<Value> {
    let rules_changed = store.sync_merge_rules()?;
    let lock = crate::platform::LockGuard::take(&store.dir.join("queue.lock"))?;
    let (mut cur_main, mut main_moved) = store.record_main()?;
    if main_moved && queue::has_active(&store.db)? {
        let (fm, p_moved) = queue::pass_locked(store, &cur_main, queue::PassPhase::After)?;
        cur_main = fm;
        main_moved |= p_moved;
    }
    let required = queue::required_checks(store)?;
    let res: Result<(Value, Vec<i64>)> = (|| {
        let change = resolve(&store.db, change_prefix)?;
        store.write(|db| {
            let (closed, canceled) =
                commit_close(db, &change, reason, expect_not_queued, &cur_main)?;
            let out = one_change_in(db, &change, &With::status_like(), &required)?;
            if closed || !canceled.is_empty() {
                store.hand_out(db)?;
            }
            Ok((out, canceled))
        })
    })();
    let (out, canceled) = match res {
        Ok(v) => v,
        Err(e) => {
            drop(lock);
            if main_moved {
                store.recorded(cur_main)?;
            } else if rules_changed {
                conflict::catch_up(store);
            }
            return Err(e);
        }
    };
    for id in canceled {
        queue::delete_cand_ref(store, id);
    }
    drop(lock);
    if main_moved {
        store.recorded(cur_main)?;
    } else if rules_changed {
        conflict::catch_up(store);
    }
    Ok(out)
}

/// Pure-SQLite close transaction; returns `(changed_state, canceled_ids)`.
pub(crate) fn commit_close(
    db: &Connection,
    change: &str,
    reason: &str,
    expect_not_queued: bool,
    cur_main: &str,
) -> Result<(bool, Vec<i64>)> {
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
        return Ok((false, vec![]));
    }
    let active: Vec<(i64, Option<String>)> = rows(
        db,
        "SELECT id, candidate FROM queue
         WHERE change_id=?1 AND outcome IS NULL AND kind='land'
         ORDER BY id",
        [change],
    )?;
    let mut canceled = Vec::new();
    for (id, cand) in active {
        if let Some(c) = cand.as_deref() {
            queue::verdicts::delete_for_commit(db, c)?;
        }
        let end = queue::End {
            outcome: "canceled",
            reason: "closed",
            detail: &Value::Null,
            main_at: Some(cur_main),
            clear_candidate: false,
        };
        if queue::end_entry_in(db, id, end)? {
            canceled.push(id);
        }
    }
    event(db, "closed", Some(change), json!({"reason": reason}))?;
    conflict::purge(db)?;
    Ok((true, canceled))
}
