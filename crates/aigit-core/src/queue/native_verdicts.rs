use crate::error::{Result, err};
use crate::store::{Connection, Store, event, now};
use crate::store::native::{Index, Version, decode};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub(crate) enum Decision { Pass, Fail, Pending }
impl Decision {
    pub(crate) fn as_str(self) -> &'static str { match self { Self::Pass => "pass", Self::Fail => "fail", Self::Pending => "pending" } }
    pub(crate) fn parse(s: &str) -> Result<Self> { match s { "pass" => Ok(Self::Pass), "fail" => Ok(Self::Fail), "pending" => Ok(Self::Pending), _ => err("usage", format!("verdict 的 decision 不合法：{s}")) } }
}

#[derive(Clone, Serialize, Deserialize)]
struct Row { by: String, commit: String, decision: Decision, message: String, paths: Option<Vec<String>>, auto: bool, infra: Option<String>, time: i64 }
pub(crate) struct VerdictWrite<'a> { pub by: &'a str, pub commit: &'a str, pub decision: Option<Decision>, pub message: &'a str, pub paths: Option<Vec<String>>, pub auto: bool, pub infra: Option<&'a str> }

fn key(commit: &str, by: &str) -> crate::store::native::Key { Index::Verdict.text(commit).text(by) }
fn by_commit(db: &Connection, commit: &str) -> Result<Vec<Row>> { Index::Verdict.text(commit).all(db) }
pub(crate) fn delete_for_commit(db: &Connection, commit: &str) -> Result<()> { key(commit, "").clear(db) }

fn effective(db: &Connection, by: &str, candidate: Option<&str>, version: Option<&str>) -> Result<Option<(Row, &'static str)>> {
    let mut cand = candidate.map(|c| by_commit(db, c)).transpose()?.unwrap_or_default().into_iter().find(|r| r.by == by);
    let mut ver = version.map(|c| by_commit(db, c)).transpose()?.unwrap_or_default().into_iter().find(|r| r.by == by);
    for want in [Decision::Fail, Decision::Pass, Decision::Pending] {
        if cand.as_ref().is_some_and(|r| r.decision == want) { return Ok(cand.take().map(|r| (r, "candidate"))); }
        if ver.as_ref().is_some_and(|r| r.decision == want) { return Ok(ver.take().map(|r| (r, "version"))); }
    }
    Ok(None)
}

pub(crate) fn checks_and_state(db: &Connection, required: &[String], outcome: Option<&str>, candidate: Option<&str>, version: Option<&str>) -> Result<(Value, &'static str)> {
    let mut checks = Vec::with_capacity(required.len());
    let mut pending = false;
    for by in required {
        if let Some((r, about)) = effective(db, by, candidate, version)? {
            pending |= r.decision == Decision::Pending;
            checks.push(json!({"by":r.by,"decision":r.decision.as_str(),"about":about,"commit":r.commit,"message":r.message,"paths":r.paths,"auto":r.auto,"infra":r.infra,"time":r.time}));
        } else {
            checks.push(json!({"by":by,"decision":Value::Null,"about":Value::Null,"commit":Value::Null,"message":"","paths":Value::Null,"auto":false,"infra":Value::Null,"time":Value::Null}));
        }
    }
    Ok((Value::Array(checks), match outcome { Some("landed") => "landed", Some("rejected") => "rejected", Some("canceled") => "canceled", Some("noop") => "noop", Some(_) => "ended", None if pending => "waiting", None => "queued" }))
}
pub(crate) fn compute_active_state(db: &Connection, required: &[String], candidate: Option<&str>, version: Option<&str>) -> Result<&'static str> { Ok(checks_and_state(db, required, None, candidate, version)?.1) }
pub(crate) fn all_pass(db: &Connection, required: &[String], candidate: &str, version: Option<&str>) -> Result<bool> { for by in required { if !effective(db, by, Some(candidate), version)?.is_some_and(|(r, _)| r.decision == Decision::Pass) { return Ok(false); } } Ok(true) }
pub(crate) fn first_fail(db: &Connection, required: &[String], candidate: &str, version: Option<&str>) -> Result<Option<(String,String,String)>> { for by in required { if let Some((r, _)) = effective(db, by, Some(candidate), version)? && r.decision == Decision::Fail { return Ok(Some((r.by, r.message, r.commit))); } } Ok(None) }
pub(crate) fn detail_from_verdict(v: &(String,String,String), candidate: Option<&str>) -> Value { let mut d = json!({"by":v.0,"message":v.1}); if let Some(c)=candidate { d["candidate"] = json!(c); } d }

pub(crate) fn is_active_verdict_target(db: &Connection, commit: &str) -> Result<bool> { if !crate::queue::native::candidate_ids(db, commit)?.is_empty() { return Ok(true); } if let Some(v)=Version::get(db, commit)? { return Ok(!crate::queue::native::active_land_ids(db, &v.change)?.is_empty()); } Ok(false) }
pub(crate) fn is_verdict_target(store: &Store, commit: &str, main: &str) -> Result<bool> { Ok(Version::get(&store.db, commit)?.is_some() || crate::store::landings::commit_exists(&store.db, commit)? || is_active_verdict_target(&store.db, commit)? || crate::queue::rollback::on_main_line(store, commit, main)?) }
pub(crate) fn has_version_fail(db: &Connection, required: &[String], version: &str) -> Result<bool> { let rows = by_commit(db, version)?; Ok(required.iter().any(|by| rows.iter().any(|r| r.by == *by && r.decision == Decision::Fail))) }

pub(crate) fn commit_verdict_in(db: &Connection, w: &VerdictWrite<'_>) -> Result<()> {
    if w.decision.is_none() { key(w.commit, w.by).delete(db); return Ok(()); }
    let row = Row { by:w.by.to_owned(), commit:w.commit.to_owned(), decision:w.decision.unwrap(), message:w.message.to_owned(), paths:w.paths.clone(), auto:w.auto, infra:w.infra.map(str::to_owned), time:now() };
    key(w.commit, w.by).put(db, &row)?;
    if row.decision == Decision::Pending {
        for (id, kind, change, version, candidate) in crate::queue::native::verdict_entries(db, w.commit)? {
            let said = (!change.is_empty()).then_some(change.as_str());
            let mut data = json!({"entry":id,"kind":kind,"version":version,"by":row.by,"message":row.message,"commit":row.commit});
            if let Some(c)=candidate { data["candidate"] = json!(c); }
            event(db, "waiting", said, data)?;
        }
    }
    Ok(())
}
