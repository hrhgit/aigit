//! Verdicts spoken by checks about commits (`verdicts` table).
//!
//! Each check (`by`) records at most one current decision (`pass`, `fail`,
//! `pending`) per commit; writing again overwrites, and writing `null` removes
//! it. Precedence across candidate and version verdicts matches
//! `QueueV3/Types.lean` (`effVerdictAbout`):
//! `cand fail > ver fail > cand pass > ver pass > cand pending > ver pending > none`.
use super::{Kind, PRE_LAND_HOOK};
use crate::error::{Result, err};
use crate::store::{Store, now, one, parsed, rows};
use rusqlite::{Connection, params};
use serde_json::{Value, json};
use std::collections::HashMap;

/// Decision recorded in `verdicts.decision`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Decision {
    Pass,
    Fail,
    Pending,
}

impl Decision {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Decision::Pass => "pass",
            Decision::Fail => "fail",
            Decision::Pending => "pending",
        }
    }

    pub(crate) fn parse(raw: &str) -> Result<Self> {
        match raw {
            "pass" => Ok(Decision::Pass),
            "fail" => Ok(Decision::Fail),
            "pending" => Ok(Decision::Pending),
            other => err(
                "usage",
                format!("verdict 的 decision 只认 pass、fail、pending 或 null，收到 {other:?}"),
            ),
        }
    }
}

/// Which commit provided an effective verdict (`candidate` or `version`).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum About {
    Candidate,
    Version,
}

impl About {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            About::Candidate => "candidate",
            About::Version => "version",
        }
    }
}

/// One row read from `verdicts`.
#[derive(Clone, Debug)]
pub(crate) struct VerdictRow {
    pub by: String,
    pub commit_sha: String,
    pub decision: Decision,
    pub message: String,
    pub paths: Option<Vec<String>>,
    pub auto: bool,
    pub infra: Option<String>,
    pub time: i64,
}

/// Validated parameters for a `verdict` write.
pub(crate) struct VerdictWrite<'a> {
    pub by: &'a str,
    pub commit: &'a str,
    pub decision: Option<Decision>,
    pub message: &'a str,
    pub paths: Option<Vec<String>>,
    pub auto: bool,
    pub infra: Option<&'a str>,
}

type RawVerdictRow = (
    String,
    String,
    String,
    String,
    Option<String>,
    i64,
    Option<String>,
    i64,
);

fn decode_row(r: RawVerdictRow) -> Result<VerdictRow> {
    let (by, commit_sha, dec, message, paths_raw, auto, infra, time) = r;
    let paths = paths_raw.and_then(|s| match parsed(s) {
        Value::Array(arr) => Some(
            arr.into_iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect(),
        ),
        _ => None,
    });
    Ok(VerdictRow {
        by,
        commit_sha,
        decision: Decision::parse(&dec)?,
        message,
        paths,
        auto: auto != 0,
        infra: infra.filter(|s| !s.is_empty()),
        time,
    })
}

/// Load all verdicts stored for `commit_sha`, keyed by `by`.
pub(crate) fn by_commit(db: &Connection, commit_sha: &str) -> Result<HashMap<String, VerdictRow>> {
    let sql = "SELECT by, commit_sha, decision, message, paths, auto, infra, time
               FROM verdicts WHERE commit_sha=?1";
    let list: Vec<RawVerdictRow> = rows(db, sql, [commit_sha])?;
    let mut map = HashMap::with_capacity(list.len());
    for raw in list {
        let v = decode_row(raw)?;
        map.insert(v.by.clone(), v);
    }
    Ok(map)
}

/// Load candidate and version verdict maps for one entry.
pub(crate) struct EntryVerdicts {
    cand: HashMap<String, VerdictRow>,
    ver: HashMap<String, VerdictRow>,
}

impl EntryVerdicts {
    pub(crate) fn load(
        db: &Connection,
        cand: Option<&str>,
        ver: Option<&str>,
    ) -> Result<EntryVerdicts> {
        let cand_map = match cand {
            Some(c) if !c.is_empty() => by_commit(db, c)?,
            _ => HashMap::new(),
        };
        let ver_map = match ver {
            Some(v) if !v.is_empty() => by_commit(db, v)?,
            _ => HashMap::new(),
        };
        Ok(EntryVerdicts {
            cand: cand_map,
            ver: ver_map,
        })
    }

    /// Effective verdict for check `by` (`cand fail > ver fail > cand pass > ver pass >
    /// cand pending > ver pending > none`).
    pub(crate) fn effective(&self, by: &str) -> Option<(&VerdictRow, About)> {
        let dc = self.cand.get(by);
        let dv = self.ver.get(by);
        for want in [Decision::Fail, Decision::Pass, Decision::Pending] {
            if let Some(r) = dc
                && r.decision == want
            {
                return Some((r, About::Candidate));
            }
            if let Some(r) = dv
                && r.decision == want
            {
                return Some((r, About::Version));
            }
        }
        None
    }
}

/// First required check that says `fail` on the candidate or version.
pub(crate) fn first_fail(
    db: &Connection,
    required: &[String],
    cand: &str,
    ver: Option<&str>,
) -> Result<Option<VerdictRow>> {
    if required.is_empty() {
        return Ok(None);
    }
    let loaded = EntryVerdicts::load(db, Some(cand), ver)?;
    for by in required {
        if let Some((row, _)) = loaded.effective(by)
            && row.decision == Decision::Fail
        {
            return Ok(Some(row.clone()));
        }
    }
    Ok(None)
}

/// Whether every required check says `pass` on the candidate or version (and none fails).
pub(crate) fn all_pass(
    db: &Connection,
    required: &[String],
    cand: &str,
    ver: Option<&str>,
) -> Result<bool> {
    if required.is_empty() {
        return Ok(true);
    }
    let loaded = EntryVerdicts::load(db, Some(cand), ver)?;
    Ok(required.iter().all(|by| {
        loaded
            .effective(by)
            .is_some_and(|(row, _)| row.decision == Decision::Pass)
    }))
}

/// Whether any required check currently says `fail` on `version` itself.
pub(crate) fn has_version_fail(
    db: &Connection,
    required: &[String],
    version: &str,
) -> Result<bool> {
    if required.is_empty() || version.is_empty() {
        return Ok(false);
    }
    let map = by_commit(db, version)?;
    Ok(required
        .iter()
        .any(|by| map.get(by).is_some_and(|r| r.decision == Decision::Fail)))
}

/// Read-time state of an active entry (`waiting` if any required check's
/// effective verdict is `pending`, else `queued`).
pub(crate) fn compute_active_state(
    db: &Connection,
    required: &[String],
    cand: Option<&str>,
    ver: Option<&str>,
) -> Result<&'static str> {
    if required.is_empty() {
        return Ok("queued");
    }
    let loaded = EntryVerdicts::load(db, cand, ver)?;
    let waiting = required.iter().any(|by| {
        loaded
            .effective(by)
            .is_some_and(|(row, _)| row.decision == Decision::Pending)
    });
    Ok(if waiting { "waiting" } else { "queued" })
}

/// Build the `checks` array and read-time `state` for one queue entry.
pub(crate) fn checks_and_state(
    db: &Connection,
    required: &[String],
    outcome: Option<&str>,
    cand: Option<&str>,
    ver: Option<&str>,
) -> Result<(Vec<Value>, String)> {
    let loaded = if required.is_empty() {
        EntryVerdicts {
            cand: HashMap::new(),
            ver: HashMap::new(),
        }
    } else {
        EntryVerdicts::load(db, cand, ver)?
    };
    let mut checks = Vec::with_capacity(required.len());
    let mut has_pending = false;
    for by in required {
        match loaded.effective(by) {
            Some((r, about)) => {
                if r.decision == Decision::Pending {
                    has_pending = true;
                }
                checks.push(json!({
                    "by": r.by,
                    "decision": r.decision.as_str(),
                    "about": about.as_str(),
                    "commit": r.commit_sha,
                    "message": r.message,
                    "paths": r.paths,
                    "auto": r.auto,
                    "infra": r.infra,
                    "time": r.time,
                }));
            }
            None => {
                checks.push(json!({
                    "by": by,
                    "decision": Value::Null,
                    "about": Value::Null,
                    "commit": Value::Null,
                    "message": "",
                    "paths": Value::Null,
                    "auto": false,
                    "infra": Value::Null,
                    "time": Value::Null,
                }));
            }
        }
    }
    let state = match outcome {
        Some(done) => done.to_string(),
        None if has_pending => "waiting".to_string(),
        None => "queued".to_string(),
    };
    Ok((checks, state))
}

/// Format a verdict into the `detail` JSON used by `rejected/hook` entries and
/// `waiting` events (`by` is omitted for `hooks/pre-land`, matching legacy UX).
pub(crate) fn detail_from_verdict(row: &VerdictRow, candidate: Option<&str>) -> Value {
    let mut said = json!({"message": row.message});
    if row.by != PRE_LAND_HOOK {
        said["by"] = json!(row.by);
    }
    if let Some(paths) = &row.paths {
        said["paths"] = json!(paths);
    }
    if row.auto {
        said["auto"] = json!(true);
    }
    if let Some(infra) = &row.infra {
        said["infra"] = json!(true);
        said["kind"] = json!(infra);
    }
    if let Some(c) = candidate {
        said["candidate"] = json!(c);
    }
    said
}

/// Delete all verdicts stored on `commit_sha` (candidate cleanup only).
pub(crate) fn delete_for_commit(db: &Connection, commit_sha: &str) -> Result<()> {
    db.prepare_cached("DELETE FROM verdicts WHERE commit_sha=?1")?
        .execute([commit_sha])?;
    Ok(())
}

/// Whether `commit_sha` is currently the candidate or land-version commit of
/// any active (`outcome IS NULL`) queue entry (`verdict` reply `used`).
pub(crate) fn is_active_verdict_target(db: &Connection, commit_sha: &str) -> Result<bool> {
    let found: i64 = db
        .prepare_cached(
            "SELECT EXISTS(
           SELECT 1 FROM queue
           WHERE outcome IS NULL
             AND (candidate=?1 OR (kind='land' AND version=?1))
         )",
        )?
        .query_row([commit_sha], |r| r.get(0))?;
    Ok(found != 0)
}

/// Whether `commit_sha` (already verified to exist in git) is a recognized
/// verdict target: a recorded version, a commit on main's first-parent line,
/// or an active entry's candidate (`docs/plan-queue.md`).
pub(crate) fn is_verdict_target(store: &Store, commit_sha: &str, main: &str) -> Result<bool> {
    if commit_sha == main {
        return Ok(true);
    }
    if one::<i64>(
        &store.db,
        "SELECT 1 FROM versions WHERE commit_sha=?1",
        [commit_sha],
    )?
    .is_some()
    {
        return Ok(true);
    }
    if one::<i64>(
        &store.db,
        "SELECT 1 FROM landings WHERE main_commit=?1",
        [commit_sha],
    )?
    .is_some()
    {
        return Ok(true);
    }
    if one::<i64>(
        &store.db,
        "SELECT 1 FROM queue WHERE candidate=?1 AND outcome IS NULL LIMIT 1",
        [commit_sha],
    )?
    .is_some()
    {
        return Ok(true);
    }
    store.git.is_first_parent_ancestor(commit_sha, main)
}

/// Inside a write transaction: persist or withdraw one verdict and emit
/// `waiting` events for any active entries whose candidate or land-version is
/// `write.commit` when `decision` is `Pending`. Returns whether the DB changed.
pub(crate) fn commit_verdict_in(db: &Connection, w: &VerdictWrite<'_>) -> Result<bool> {
    let Some(dec) = w.decision else {
        let n = db
            .prepare_cached("DELETE FROM verdicts WHERE by=?1 AND commit_sha=?2")?
            .execute(params![w.by, w.commit])?;
        return Ok(n > 0);
    };
    let ts = now();
    let paths_json = w.paths.as_ref().map(|p| json!(p).to_string());
    db.prepare_cached(
        "INSERT OR REPLACE INTO verdicts(by, commit_sha, decision, message, paths, auto, infra, time)
         VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
    )?
    .execute(params![
        w.by,
        w.commit,
        dec.as_str(),
        w.message,
        paths_json,
        i64::from(w.auto),
        w.infra,
        ts,
    ])?;

    if dec == Decision::Pending {
        let row = VerdictRow {
            by: w.by.to_string(),
            commit_sha: w.commit.to_string(),
            decision: dec,
            message: w.message.to_string(),
            paths: w.paths.clone(),
            auto: w.auto,
            infra: w.infra.map(str::to_string),
            time: ts,
        };
        let matching: Vec<(i64, String, String, String, Option<String>)> = rows(
            db,
            "SELECT id, kind, change_id, version, candidate
             FROM queue
             WHERE outcome IS NULL AND (candidate=?1 OR (kind='land' AND version=?1))
             ORDER BY id",
            [w.commit],
        )?;
        for (id, kind_str, change_id, version, cand) in matching {
            let kind = Kind::parse(&kind_str)?;
            let said_of = match kind {
                Kind::Rollback => None,
                Kind::Land | Kind::Revert => Some(change_id.as_str()).filter(|c| !c.is_empty()),
            };
            let mut data = detail_from_verdict(&row, cand.as_deref());
            data["entry"] = json!(id);
            data["kind"] = json!(kind.as_str());
            data["version"] = json!(version);
            crate::store::event(db, "waiting", said_of, data)?;
        }
    }
    Ok(true)
}
