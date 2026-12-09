//! Duty 1: record the versions of a change and what each is based on.
mod latest;
mod query;
pub use crate::events::{Ask, Kinds, events, last_event};
pub(crate) use latest::{LatestAsk, latest};
pub use query::{ChangeVersions, VersionMeta};
pub(crate) use query::{change_meta, change_versions, changes, resolve, show, status, status_in};

use crate::conflict;
use crate::error::{Error, Result, err};
use crate::message::trailers;
use crate::queue;
use crate::store::{Store, column, event, failpoint, mark_stale, now, one, row, rows};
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

/// Parse one `key=value` label line (shared by `Aigit-Label` trailers and
/// CLI `--label`): must be single-line without NUL, contain `=`, and have a
/// non-empty trimmed key.
pub fn parse_label(raw: &str) -> Option<(&str, &str)> {
    if raw.contains(['\n', '\r', '\0']) {
        return None;
    }
    let (k, v) = raw.split_once('=')?;
    let (k, v) = (k.trim(), v.trim());
    (!k.is_empty()).then_some((k, v))
}

/// Validated git-side facts for `publish`, prepared outside any SQLite write lock.
pub(crate) struct PreparedPublish {
    pub change: String,
    pub commit: String,
    pub base: String,
    pub tree: String,
    pub author_name: String,
    pub author_email: String,
    pub subject: String,
    pub who: crate::names::Who,
    pub labels: Map<String, Value>,
    pub previous: Option<String>,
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
    previous: Option<&str>,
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
    // `stale`), `request::answer` deletes `version_ref` when `created_ref` is true.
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
        author_name: info.author.name.clone(),
        author_email: info.author.email.clone(),
        subject: info.subject().to_string(),
        who,
        labels,
        previous: previous.map(str::to_string),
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
    match state.as_deref() {
        None => {
            let shown_title = p.title.as_deref().unwrap_or(&p.subject);
            db.execute(
                "INSERT INTO changes(id, title, name, created) VALUES(?1, ?2, ?3, ?4)",
                params![change, shown_title, p.author_name, now()],
            )?;
            event(
                db,
                "opened",
                Some(change),
                json!({"title": shown_title, "name": p.author_name, "who": who_json}),
            )?;
        }
        Some("open") => {
            if let Some(t) = p.title.as_deref().filter(|t| !t.is_empty()) {
                db.execute(
                    "UPDATE changes SET title=?2, name=?3 WHERE id=?1",
                    [change, t, p.author_name.as_str()],
                )?;
            } else {
                db.execute(
                    "UPDATE changes SET name=?2 WHERE id=?1",
                    [change, p.author_name.as_str()],
                )?;
            }
        }
        Some(_) => return err("closed", "这个改动已经关闭，不能再发布版本"),
    }
    let latest = latest_version(db, change)?;
    if let Some(expected) = p.previous.as_deref() {
        let actual = latest.as_ref().map(|l| l.version.as_str()).unwrap_or("");
        if actual != expected {
            return Err(
                Error::new("stale", "这个改动已经有了更新的版本，先接上它再发布")
                    .with(json!({"latest": actual})),
            );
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
            p.author_name,
            p.author_email,
            p.subject,
            Value::Object(p.labels.clone()).to_string(),
            now(),
            p.who.machine,
            p.who.machine_id,
            p.who.agent,
            p.head,
        ],
    )?;
    // A commit on main that named this version before it was here lands it now.
    crate::landing::settle(db, change, &p.commit)?;
    note_origin(db, change, p.dir.as_ref())?;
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

/// A `publish` sent again under its request id gets what a fresh one gets:
/// reconcile main first, refresh this change's conflicts only if this change
/// itself is still marked stale (e.g. the first attempt died before it ran,
/// #15), and compute the status answer fresh from the database. Only `added`
/// comes from `requests.response`.
pub(crate) fn after_replay(store: &Store, op: &str, req: &Value, cached: Value) -> Result<Value> {
    if op != "publish" {
        return Ok(cached);
    }
    let Some(change) = req.get("change").and_then(Value::as_str) else {
        return Ok(cached);
    };
    store.reconcile_for_write()?;
    let owed = "SELECT 1 FROM stale WHERE change_id=?1 LIMIT 1";
    if one::<i64>(&store.db, owed, [change])?.is_some()
        && let Err(error) = conflict::refresh(store, Some(change))
    {
        store.note_refresh_error(error);
    }
    let mut fresh = status(store, change)?;
    fresh["added"] = cached["added"].clone();
    Ok(fresh)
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
        "INSERT INTO origins(change_id, dir, time, machine, path, dir_id, git_dir, attached)
         VALUES(?1, '', ?2, ?3, ?4, ?5, ?6, 1)
         ON CONFLICT(change_id) DO UPDATE SET dir='', time=excluded.time,
           machine=excluded.machine, path=excluded.path, dir_id=excluded.dir_id,
           git_dir=excluded.git_dir, attached=1",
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

/// Pure-SQLite close transaction; returns ids of canceled queue entries whose
/// candidate refs may need cleanup after commit.
pub(crate) fn commit_close(
    db: &Connection,
    change: &str,
    reason: &str,
    unless_queued: bool,
) -> Result<Vec<i64>> {
    let asked = format!(
        "SELECT 1 FROM queue WHERE change_id=?1 AND state IN {} AND kind='land'",
        queue::listed(queue::IN_LINE)
    );
    if unless_queued && one::<i64>(db, &asked, [change])?.is_some() {
        return Ok(vec![]);
    }
    let n = db.execute(
        "UPDATE changes SET state='closed', closed=?2, close_reason=?3 WHERE id=?1 AND state='open'",
        params![change, now(), reason],
    )?;
    if n == 0 {
        // Idempotent cleanup: ensure an already-closed change never stays attached.
        db.execute(
            "UPDATE origins SET attached=0
             WHERE change_id=?1 AND EXISTS(SELECT 1 FROM changes WHERE id=?1 AND state<>'open')",
            [change],
        )?;
        return Ok(vec![]);
    }
    // Nobody is at work on it any more, wherever it was published from.
    db.execute("UPDATE origins SET attached=0 WHERE change_id=?1", [change])?;
    let asked = column::<i64>(
        db,
        "SELECT id FROM queue WHERE change_id=?1 AND kind='land'",
        [change],
    )?;
    let to = queue::To::Ended {
        state: "canceled",
        reason: "closed",
        detail: &Value::Null,
    };
    let canceled = queue::shift_all(db, &asked, queue::UNSTARTED, to)?;
    event(db, "closed", Some(change), json!({"reason": reason}))?;
    conflict::purge(db)?;
    Ok(canceled)
}
