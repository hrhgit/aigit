//! A landing is keyed by its exact Git commit. Change and trunk order
//! indexes carry the commit ID, so a revert changes only one fact.
use super::*;
use crate::error::Result;
use crate::git::StepBatch;
use crate::store::native::{Index, Key, Version, decode};
use crate::store::trunk_step::{BatchInsert, BatchPlan};
use crate::store::{Connection, event, meta_get};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet, HashMap};

#[derive(Serialize, Deserialize)]
struct Fact {
    row: BatchInsert,
    created: i64,
}

impl Fact {
    fn get(db: &Connection, commit: &str) -> Result<Option<Self>> {
        Index::Landing.text(commit).get(db)
    }

    fn by_change(&self) -> Key {
        let r = &self.row;
        Index::LandingByChange
            .text(&r.change_id)
            .number(r.step_no)
            .number(r.batch_ord)
    }

    fn by_version(&self) -> Key {
        let r = &self.row;
        Index::LandingByVersion
            .text(&r.change_id)
            .text(&r.version)
            .number(r.step_no)
            .number(r.batch_ord)
    }

    fn by_step(&self) -> Key {
        Index::LandingByStep
            .number(self.row.step_no)
            .number(self.row.batch_ord)
    }

    fn by_revert(&self) -> Option<Key> {
        self.row
            .reverted_step
            .map(|step| Index::RevertedAt.number(step).text(&self.row.main_commit))
    }

    fn save(&self, db: &Connection) -> Result<()> {
        if let Some(revert) = self.by_revert() {
            revert.put(db, &self.row.main_commit)?;
        }
        Index::Landing.text(&self.row.main_commit).put(db, self)
    }

    fn live_at(&self, at: i64) -> bool {
        self.row.step_no <= at && self.row.reverted_step.is_none_or(|step| step > at)
    }

    fn live(self) -> LiveLanding {
        let r = self.row;
        LiveLanding {
            main_commit: r.main_commit,
            change_id: r.change_id,
            version: r.version,
            created: self.created,
            step_no: r.step_no,
            batch_ord: r.batch_ord,
            who: Some(r.who),
        }
    }

    fn known_version(&self, db: &Connection) -> Result<Option<Version>> {
        Ok(Version::get(db, &self.row.version)?.filter(|v| v.change == self.row.change_id))
    }
}

fn facts_for(db: &Connection, prefix: Key, reverse: bool) -> Result<Vec<Fact>> {
    db.read(|db| {
        prefix
            .values::<String>(db, reverse, usize::MAX)?
            .into_iter()
            .map(|commit| Index::Landing.text(&commit).required(db))
            .collect()
    })
}

fn facts(db: &Connection, change: &str, reverse: bool) -> Result<Vec<Fact>> {
    facts_for(db, Index::LandingByChange.text(change), reverse)
}

fn for_version(db: &Connection, change: &str, version: &str, reverse: bool) -> Result<Vec<Fact>> {
    facts_for(
        db,
        Index::LandingByVersion.text(change).text(version),
        reverse,
    )
}

pub(crate) fn insert_positions(db: &Connection, batch: &StepBatch, step: i64) -> Result<()> {
    for commit in &batch.commits {
        Index::Position
            .text(&commit.id)
            .put(db, &(step, commit.id == batch.tip_id))?;
        Index::Step
            .number(step)
            .text(&commit.id)
            .put(db, &commit.id)?;
    }
    Ok(())
}

pub(crate) fn trunk_position(db: &Connection, sha: &str) -> Result<Option<(i64, bool)>> {
    Index::Position.text(sha).get(db)
}

pub(crate) fn apply_plan_to_trunk(
    db: &Connection,
    plan: &BatchPlan,
    ts: i64,
    old_created: &HashMap<String, i64>,
) -> Result<()> {
    for row in &plan.inserts {
        let fact = Fact {
            row: row.clone(),
            created: old_created.get(&row.main_commit).copied().unwrap_or(ts),
        };
        fact.by_change().put(db, &row.main_commit)?;
        fact.by_version().put(db, &row.main_commit)?;
        fact.by_step().put(db, &row.main_commit)?;
        fact.save(db)?;
    }
    for revert in &plan.prior_commit_reverts {
        if let Some(mut fact) = Fact::get(db, &revert.target)?
            && fact.row.reverted_by.is_none()
        {
            fact.row.reverted_by = Some(revert.reverted_by.clone());
            fact.row.reverted_step = Some(revert.reverted_step);
            fact.row.reverted_ord = Some(revert.reverted_ord);
            fact.save(db)?;
        }
    }
    Ok(())
}

pub(crate) fn clear_trunk(db: &Connection) -> Result<()> {
    for index in [
        Index::Position,
        Index::Step,
        Index::Landing,
        Index::LandingByChange,
        Index::LandingByStep,
        Index::LandingByVersion,
        Index::RevertedAt,
    ] {
        index.key().clear(db)?;
    }
    Ok(())
}

fn above(db: &Connection, index: Index, step: i64) -> Result<Vec<String>> {
    index
        .key()
        .between(db, step, i64::MAX, usize::MAX)?
        .into_iter()
        .map(|(_, v)| decode(&v))
        .collect()
}

pub(crate) fn positions_above(db: &Connection, step: i64) -> Result<Vec<String>> {
    above(db, Index::Step, step)
}

pub(crate) fn commits_above_step(db: &Connection, step: i64) -> Result<Vec<String>> {
    let mut out = above(db, Index::LandingByStep, step)?;
    out.extend(above(db, Index::RevertedAt, step)?);
    Ok(out)
}

pub(crate) fn landing_times_above(db: &Connection, step: i64) -> Result<HashMap<String, i64>> {
    above(db, Index::LandingByStep, step)?
        .into_iter()
        .map(|commit| {
            let fact: Fact = Index::Landing.text(&commit).required(db)?;
            Ok((commit, fact.created))
        })
        .collect()
}

pub(crate) fn undo_above_step(db: &Connection, step: i64) -> Result<()> {
    for (key, value) in Index::Step.key().between(db, step, i64::MAX, usize::MAX)? {
        let id: String = decode(&value)?;
        Index::Position.text(&id).delete(db);
        db.delete(key);
    }
    for commit in above(db, Index::LandingByStep, step)? {
        let fact: Fact = Index::Landing.text(&commit).required(db)?;
        fact.by_step().delete(db);
        fact.by_change().delete(db);
        fact.by_version().delete(db);
        if let Some(key) = fact.by_revert() {
            key.delete(db);
        }
        Index::Landing.text(&commit).delete(db);
    }
    for commit in above(db, Index::RevertedAt, step)? {
        let mut fact: Fact = Index::Landing.text(&commit).required(db)?;
        if let Some(key) = fact.by_revert() {
            key.delete(db);
        }
        fact.row.reverted_by = None;
        fact.row.reverted_step = None;
        fact.row.reverted_ord = None;
        fact.save(db)?;
    }
    Ok(())
}

pub(crate) fn has_version(db: &Connection, change: &str, version: &str) -> Result<bool> {
    Ok(Version::get(db, version)?.is_some_and(|v| v.change == change))
}

pub(crate) fn commit_landing(db: &Connection, commit: &str) -> Result<Option<CommitLanding>> {
    Ok(Fact::get(db, commit)?.map(|fact| {
        let r = fact.row;
        CommitLanding {
            main_commit: r.main_commit,
            change_id: r.change_id,
            version: r.version,
            reverted_by: r.reverted_by,
            step_no: r.step_no,
            batch_ord: r.batch_ord,
            on_first_parent: r.on_first_parent,
        }
    }))
}

pub(crate) fn commit_revert_info(db: &Connection, commit: &str) -> Result<Option<RevertInfo>> {
    Ok(Fact::get(db, commit)?.and_then(|fact| {
        let r = fact.row;
        Some(RevertInfo {
            reverted_by: r.reverted_by?,
            reverted_step: r.reverted_step,
            reverted_ord: r.reverted_ord,
            step_no: r.step_no,
            batch_ord: r.batch_ord,
        })
    }))
}

pub(crate) fn is_commit_live(db: &Connection, commit: &str) -> Result<bool> {
    Ok(Fact::get(db, commit)?.is_some_and(|fact| fact.row.reverted_by.is_none()))
}

pub(crate) fn commit_exists(db: &Connection, commit: &str) -> Result<bool> {
    Index::Landing.text(commit).exists(db)
}

pub(crate) fn landing_who(db: &Connection, commit: &str) -> Result<Option<Who>> {
    Ok(Fact::get(db, commit)?.map(|fact| fact.row.who))
}

pub(crate) fn latest_known_live_for_version(
    db: &Connection,
    change: &str,
    version: &str,
) -> Result<Option<(String, i64)>> {
    if !has_version(db, change, version)? {
        return Ok(None);
    }
    Ok(for_version(db, change, version, true)?
        .into_iter()
        .find(|f| f.row.reverted_by.is_none())
        .map(|f| (f.row.main_commit, f.created)))
}

pub(crate) fn live_commit_snapshot(
    db: &Connection,
    commit: &str,
) -> Result<Option<(LiveLanding, bool)>> {
    let Some(fact) = Fact::get(db, commit)?.filter(|f| f.row.reverted_by.is_none()) else {
        return Ok(None);
    };
    let known = fact.known_version(db)?.is_some();
    Ok(Some((fact.live(), known)))
}

pub(crate) fn all_live_from_trunk(
    db: &Connection,
) -> Result<(BTreeMap<String, LiveLanding>, BTreeMap<String, String>)> {
    let mut known = BTreeMap::new();
    let mut all = BTreeMap::new();
    for fact in Index::Landing.key().all::<Fact>(db)? {
        if fact.row.reverted_by.is_none() {
            all.insert(fact.row.main_commit.clone(), fact.row.change_id.clone());
            if fact.known_version(db)?.is_some() {
                known.insert(fact.row.main_commit.clone(), fact.live());
            }
        }
    }
    Ok((known, all))
}

pub(crate) fn version_live_commits(
    db: &Connection,
    change: &str,
    version: &str,
    at: i64,
) -> Result<Vec<(String, i64, bool)>> {
    Ok(for_version(db, change, version, false)?
        .into_iter()
        .filter(|f| f.live_at(at))
        .map(|f| (f.row.main_commit, f.row.step_no, f.row.on_first_parent))
        .collect())
}

fn joined(fact: Fact, v: Version) -> LiveLandedVersionRow {
    (
        fact.row.main_commit,
        fact.row.version,
        v.tree,
        v.base,
        fact.row.step_no,
        v.seq,
    )
}

pub(crate) fn latest_live_landed_version(
    db: &Connection,
    change: &str,
    ceiling: i64,
    at: i64,
) -> Result<Option<LiveLandedVersionRow>> {
    for f in facts(db, change, true)? {
        if f.live_at(at)
            && let Some(v) = f.known_version(db)?
            && v.seq <= ceiling
        {
            return Ok(Some(joined(f, v)));
        }
    }
    Ok(None)
}

pub(crate) fn side_candidates(
    db: &Connection,
    change: &str,
    ceiling: i64,
    at: i64,
) -> Result<Vec<(LiveLandedVersionRow, Option<String>)>> {
    let mut out = Vec::new();
    for f in facts(db, change, true)? {
        if f.row.step_no <= at
            && let Some(v) = f.known_version(db)?
            && v.seq <= ceiling
        {
            let revert = f.row.reverted_by.clone();
            out.push((joined(f, v), revert));
        }
    }
    Ok(out)
}

pub(crate) fn earlier_landings_on(
    db: &Connection,
    change: &str,
    base: &str,
    before_seq: i64,
    at: i64,
) -> Result<Vec<EarlierLandingRow>> {
    let mut out = Vec::new();
    for f in facts(db, change, true)? {
        if f.row.step_no <= at
            && let Some(v) = f.known_version(db)?
            && v.seq < before_seq
            && v.base == base
        {
            out.push((
                f.row.main_commit,
                f.row.step_no,
                v.tree,
                f.row.reverted_by,
                f.row.reverted_step,
            ));
        }
    }
    Ok(out)
}

pub(crate) fn live_landed_heads_before(
    db: &Connection,
    change: &str,
    before_seq: i64,
) -> Result<Vec<String>> {
    let mut out = BTreeSet::new();
    for f in facts(db, change, false)? {
        if f.row.reverted_by.is_none()
            && let Some(v) = f.known_version(db)?
            && v.seq < before_seq
            && let Some(head) = v.head.filter(|h| !h.is_empty())
        {
            out.insert(head);
        }
    }
    Ok(out.into_iter().collect())
}

pub(crate) fn newer_live_landing(
    db: &Connection,
    change: &str,
    seq: i64,
) -> Result<Option<(String, String)>> {
    let mut best = seq;
    let mut result = None;
    for f in facts(db, change, true)? {
        if f.row.reverted_by.is_none()
            && let Some(v) = f.known_version(db)?
            && v.seq > best
        {
            best = v.seq;
            result = Some((f.row.main_commit, f.row.version));
        }
    }
    Ok(result)
}

pub(crate) fn batch_change_landings(
    db: &Connection,
    ids: &[&str],
) -> Result<HashMap<String, Vec<ChangeLandingRow>>> {
    let machine = meta_get(db, "machine")?;
    let mut out: HashMap<String, Vec<ChangeLandingRow>> = HashMap::new();
    for &id in ids {
        for f in facts(db, id, false)? {
            let Some(v) = f.known_version(db)? else {
                continue;
            };
            let r = f.row;
            if r.reverted_step == Some(r.step_no)
                && (machine.is_none() || r.who.machine_id != machine)
            {
                continue;
            }
            let w = r.who;
            out.entry(r.change_id).or_default().push((
                r.version,
                r.main_commit,
                r.reverted_by,
                Some(w.name),
                Some(w.email),
                w.machine,
                w.machine_id,
                w.agent,
                v.head,
            ));
        }
    }
    Ok(out)
}

pub(crate) fn live_between_steps(db: &Connection, from: i64, to: i64) -> Result<Vec<String>> {
    let mut commits = Vec::new();
    for (_, value) in Index::LandingByStep
        .key()
        .between(db, from, to, usize::MAX)?
    {
        let commit: String = decode(&value)?;
        let f: Fact = Index::Landing.text(&commit).required(db)?;
        if f.row.reverted_by.is_none() {
            commits.push(commit);
        }
    }
    Ok(commits)
}

pub(crate) fn promote_on_publish(db: &Connection, change: &str, version: &str) -> Result<bool> {
    let mut found = false;
    for f in for_version(db, change, version, false)? {
        found = true;
        if f.row.reverted_by.is_none() {
            event(
                db,
                "landed",
                Some(change),
                json!({"entry":null,"version":version,"main":f.row.main_commit,"who":f.row.who.to_json()}),
            )?;
        }
    }
    Ok(found)
}

#[derive(Default)]
pub(crate) struct Summary {
    pub count: i64,
    pub latest_landed: bool,
    pub last: Option<(String, Option<String>, String)>,
}

pub(crate) fn summary(db: &Connection, change: &str, latest: Option<&str>) -> Result<Summary> {
    let mut result = Summary::default();
    for f in facts(db, change, false)? {
        if f.row.reverted_by.is_none()
            && let Some(v) = f.known_version(db)?
        {
            result.count += 1;
            result.latest_landed |= Some(v.commit.as_str()) == latest;
            result.last = Some((v.commit, v.head, f.row.main_commit));
        }
    }
    Ok(result)
}
