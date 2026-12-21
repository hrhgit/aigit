//! Duty 1: record the versions of a change and what each is based on.
mod changes;
mod filter;
mod records;
pub(crate) use records::{change_state, latest_open, reopen, version_owner};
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
use crate::store::{Store, event, failpoint, mark_stale, now, test_pause};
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

/// Validate a full change ID.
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

/// Validated git-side facts for `publish`, prepared outside the storage write lock.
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
/// 1. validate commit/trailers and write `refs/aigit/v/<change>/<commit>` outside the storage write lock;
/// 2. commit the storage transaction (deleting newly created ref on error);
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
    let closed = records::change_state(&store.db, change)?.is_some_and(|s| s != "open");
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

/// Phase 3 of `publish`: advisory conflict refresh outside the storage write lock.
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

fn commit_publish(db: &Connection, p: &PreparedPublish) -> Result<(bool, bool)> {
    if let Some(owner) = records::version_owner(db, &p.commit)? {
        if owner.0 != p.change {
            return err("invalid", "这个提交已经是另一个改动的版本");
        }
        if records::change_state(db, &p.change)?.as_deref() != Some("open") {
            return err("closed", "这个改动已经关闭，不能再发布版本");
        }
        if let Some(head) = &p.head {
            records::update_head(db, &p.commit, &p.change, head)?;
        }
        records::note_origin(db, &p.change, p.dir.as_ref())?;
        return Ok((false, false));
    }
    let who = p.who.to_json();
    let now_ts = now();
    records::upsert_change_for_publish(db, p, &who, now_ts)?;
    let latest = records::latest_version(db, &p.change)?;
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
    records::insert_version(db, p, seq, now_ts)?;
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

fn commit_close(
    db: &Connection,
    change: &str,
    reason: &str,
    expect_not_queued: bool,
    cur_main: &str,
) -> Result<Vec<i64>> {
    if std::env::var("AIGIT_TEST_ERRORPOINT").is_ok_and(|point| point == "close_change") {
        return err("db", "test close failed");
    }
    if expect_not_queued && !records::active_land_ids(db, change)?.is_empty() {
        return Err(crate::request::expect::changed(
            "queued",
            json!(true),
            "这个改动还有没结束的落地请求，未关闭",
        ));
    }
    if !records::close(db, change, reason)? {
        return Ok(Vec::new());
    }
    let mut canceled = Vec::new();
    for id in records::active_land_ids(db, change)? {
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
