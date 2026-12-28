//! Per-test-case comparison and "no-regression" (只进不退) handling.
//!
//! Compares a block's newly parsed JUnit test cases against the stored baseline
//! in `test_cases`, detects newly failed, disappeared, skipped, and added tests,
//! locates the landing responsible, sends a non-todo note to its author, and
//! records an auto-expiring `tests_gone` alarm.

use crate::Result;
use crate::bisect::EvalCtx;
use crate::case_store::{GoneHeld, StoredTestCase};
use crate::config::{Config, TestUnit};
use crate::git::Repo;
use crate::git::trailers;
use crate::junit::{CaseStatus, TestCase};
use crate::notify;
use crate::state::StateDb;
use std::collections::{BTreeSet, HashMap, HashSet};

/// Comparison between a block's stored baseline and a new JUnit report.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct CaseDiff {
    /// Previously `Pass`, now `Fail`.
    pub newly_failed: Vec<String>,
    /// All tests that are `Fail` in the new report.
    pub all_failed: Vec<String>,
    /// Previously `Pass`, absent in the new report.
    pub gone: Vec<String>,
    /// Previously `Pass`, now `Skip`.
    pub skipped: Vec<String>,
    /// Not present in the previous baseline, present in the new report.
    pub added: Vec<String>,
    /// Normalized `file` attributes associated with `gone`, `skipped`, and `added` tests.
    pub gone_files: Vec<String>,
    /// Normalized `file` attributes associated with failed tests.
    pub failed_files: Vec<String>,
}

impl CaseDiff {
    /// Failed test names to include in a "please fix" message: prefer tests that
    /// regressed from `Pass` to `Fail`, falling back to all failed tests.
    pub fn failed_for_report(&self) -> &[String] {
        if self.newly_failed.is_empty() {
            &self.all_failed
        } else {
            &self.newly_failed
        }
    }

    pub fn has_regression(&self) -> bool {
        !self.gone.is_empty() || !self.skipped.is_empty()
    }
}

/// Compare stored baseline `prev` against the newly parsed JUnit `curr`.
pub fn diff_cases(prev: &HashMap<String, StoredTestCase>, curr: &[TestCase]) -> CaseDiff {
    let mut diff = CaseDiff::default();
    let mut seen: HashSet<&str> = HashSet::with_capacity(curr.len());
    let mut gone_files = BTreeSet::new();
    let mut newly_failed_files = BTreeSet::new();
    let mut all_failed_files = BTreeSet::new();

    for case in curr {
        seen.insert(case.name.as_str());
        let old = prev.get(&case.name);
        if case.status == CaseStatus::Fail {
            diff.all_failed.push(case.name.clone());
            if let Some(f) = case
                .file
                .as_ref()
                .or_else(|| old.and_then(|o| o.file.as_ref()))
            {
                all_failed_files.insert(f.clone());
            }
        }
        match old {
            None => {
                diff.added.push(case.name.clone());
                if let Some(f) = &case.file {
                    gone_files.insert(f.clone());
                }
            }
            Some(old_case) if old_case.status == CaseStatus::Pass => match case.status {
                CaseStatus::Fail => {
                    diff.newly_failed.push(case.name.clone());
                    if let Some(f) = case.file.as_ref().or(old_case.file.as_ref()) {
                        newly_failed_files.insert(f.clone());
                    }
                }
                CaseStatus::Skip => {
                    diff.skipped.push(case.name.clone());
                    if let Some(f) = case.file.as_ref().or(old_case.file.as_ref()) {
                        gone_files.insert(f.clone());
                    }
                }
                CaseStatus::Pass => {}
            },
            Some(_) => {}
        }
    }

    let mut gone: Vec<(&str, Option<&str>)> = prev
        .iter()
        .filter(|(name, old)| old.status == CaseStatus::Pass && !seen.contains(name.as_str()))
        .map(|(name, old)| (name.as_str(), old.file.as_deref()))
        .collect();
    gone.sort_by_key(|(name, _)| *name);
    for (name, file) in gone {
        diff.gone.push(name.to_string());
        if let Some(f) = file {
            gone_files.insert(f.to_string());
        }
    }

    if diff.has_regression() {
        diff.gone_files = gone_files.into_iter().collect();
    }
    diff.failed_files = if diff.newly_failed.is_empty() {
        all_failed_files.into_iter().collect()
    } else {
        newly_failed_files.into_iter().collect()
    };
    diff
}

/// Extract the failed test names and associated JUnit `file` paths for a failing run.
/// Does not overwrite `test_cases` so deleting a broken test later is still caught.
pub fn failed_tests_for_run(
    db: &StateDb,
    block_key: &str,
    cases: &[TestCase],
) -> Result<(Vec<String>, Vec<String>)> {
    let prev = db.list_test_cases(block_key)?;
    let diff = diff_cases(&prev, cases);
    Ok((diff.failed_for_report().to_vec(), diff.failed_files))
}

/// How a newly detected `tests_gone` note should be delivered after round commit.
pub enum GoneDelivery {
    Send {
        dir: String,
        change: String,
        text: String,
        paths: Vec<String>,
    },
    Hold(GoneHeld),
    Remote,
}

/// Staged `tests_gone` alarm to persist inside the atomic round transaction.
pub struct GonePlan {
    pub created_at: i64,
    pub display_name: String,
    pub culprit: String,
    pub alarm_text: String,
    pub gone: Vec<String>,
    pub skipped: Vec<String>,
    pub added: Vec<String>,
    pub delivery: GoneDelivery,
}

/// Staged JUnit updates for a passing unit, committed atomically at round end.
pub struct PassingReportPlan {
    pub block_key: String,
    pub prev: HashMap<String, StoredTestCase>,
    pub curr: Vec<TestCase>,
    pub gone: Option<GonePlan>,
}

/// Plan updates for a passing run's JUnit report without mutating `state.db`
/// or calling `aigit agent tell` yet. Bisect probes (when batched landings
/// hid the culprit) run here while leaving `test_cases` and `gone_alarms`
/// untouched until the whole round commits atomically. With `judge_gone`
/// off (the unit was redefined) the report only becomes the new baseline:
/// tests that went with the old definition are no landing's doing.
pub fn plan_passing_report(
    ctx: &mut EvalCtx<'_>,
    unit: &TestUnit,
    prev_passed_commit: Option<&str>,
    main_commit: &str,
    curr: Vec<TestCase>,
    judge_gone: bool,
) -> Result<PassingReportPlan> {
    let prev = ctx.db.list_test_cases(&unit.key)?;
    let diff = diff_cases(&prev, &curr);
    let gone = if judge_gone && diff.has_regression() {
        let culprit = find_gone_culprit(
            ctx,
            unit,
            prev_passed_commit,
            main_commit,
            &diff.gone,
            &diff.skipped,
        )?;
        Some(plan_gone(
            ctx.repo,
            ctx.config,
            unit,
            culprit,
            diff,
            crate::now(),
        ))
    } else {
        None
    };
    Ok(PassingReportPlan {
        block_key: unit.key.clone(),
        prev,
        curr,
        gone,
    })
}

pub(crate) fn plan_gone(
    repo: &Repo,
    config: &Config,
    unit: &TestUnit,
    culprit: String,
    diff: CaseDiff,
    created_at: i64,
) -> GonePlan {
    let note_text =
        notify::format_gone_text(&unit.name, &culprit, &diff.gone, &diff.skipped, &diff.added);
    let alarm_text = notify::format_gone_alarm_text(
        &unit.name,
        &culprit,
        &diff.gone,
        &diff.skipped,
        &diff.added,
    );
    let delivery = plan_gone_delivery(repo, config, unit, &culprit, note_text, &diff.gone_files);
    GonePlan {
        created_at,
        display_name: unit.name.clone(),
        culprit,
        alarm_text,
        gone: diff.gone,
        skipped: diff.skipped,
        added: diff.added,
        delivery,
    }
}

fn plan_gone_delivery(
    repo: &Repo,
    config: &Config,
    unit: &TestUnit,
    culprit: &str,
    text: String,
    junit_files: &[String],
) -> GoneDelivery {
    let mut paths: BTreeSet<String> = repo
        .commit_paths(culprit)
        .unwrap_or_default()
        .into_iter()
        .collect();
    paths.extend(junit_files.iter().cloned());
    if paths.is_empty() {
        paths.extend(fallback_unit_paths(&unit.paths));
    }
    let paths: Vec<String> = paths.into_iter().collect();

    let msg = repo.commit_message(culprit).unwrap_or_default();
    let Some(change) = trailers(&msg, "Aigit-Change").pop() else {
        return GoneDelivery::Hold(GoneHeld {
            dir: None,
            change: None,
            paths,
            text,
            reason: "external_commit".to_string(),
        });
    };
    let dir = match notify::dir_of(repo, &change) {
        Ok(dir) => dir,
        Err(miss) if miss.belongs_elsewhere(config) => return GoneDelivery::Remote,
        Err(miss) => {
            return GoneDelivery::Hold(GoneHeld {
                dir: miss.path,
                change: Some(change),
                paths,
                text,
                reason: miss.reason.to_string(),
            });
        }
    };
    if paths.is_empty() {
        return GoneDelivery::Hold(GoneHeld {
            dir: Some(dir),
            change: Some(change),
            paths,
            text,
            reason: "no_paths".to_string(),
        });
    }
    GoneDelivery::Send {
        dir,
        change,
        text,
        paths,
    }
}

/// Concrete fallback paths / directory prefixes from a block's `paths` globs
/// when neither the culprit commit nor JUnit `file` attributes gave any path.
fn fallback_unit_paths(patterns: &[String]) -> Vec<String> {
    let mut out = BTreeSet::new();
    for raw in patterns {
        let norm = raw
            .trim()
            .replace('\\', "/")
            .trim_start_matches("./")
            .trim_start_matches('/')
            .trim_end_matches('/')
            .to_string();
        if norm.is_empty() || norm == "." || norm == ".." {
            continue;
        }
        let mut parts = Vec::new();
        for seg in norm.split('/') {
            if seg.is_empty()
                || seg == "."
                || seg == ".."
                || seg == "**"
                || seg.contains(['*', '?', '['])
            {
                break;
            }
            parts.push(seg);
        }
        if !parts.is_empty() {
            out.insert(parts.join("/"));
        }
    }
    out.into_iter().collect()
}

/// Find the first commit after `prev_passed` where any of `gone` became absent
/// or any of `skipped` became `Skip`. For a single non-merge landing, returns
/// `main_commit` immediately without extra runs; for batched landings or merges,
/// uses cached bisect along first-parent steps and drills into merge side branches.
fn find_gone_culprit(
    ctx: &mut EvalCtx<'_>,
    unit: &TestUnit,
    prev_passed: Option<&str>,
    main_commit: &str,
    gone: &[String],
    skipped: &[String],
) -> Result<String> {
    let Some(prev) = prev_passed else {
        return Ok(main_commit.to_string());
    };
    let Some(after) = ctx.repo.first_parent_chain(prev, main_commit)? else {
        return Ok(main_commit.to_string());
    };
    if after.is_empty() {
        return Ok(main_commit.to_string());
    }
    let chain: Vec<String> = std::iter::once(prev.to_string()).chain(after).collect();
    let Some((mut cur_good, mut cur_bad)) = bisect_gone_chain(ctx, unit, &chain, gone, skipped)?
    else {
        return Ok(main_commit.to_string());
    };
    while let Some((sub_good, sub_bad)) =
        drill_merge_gone(ctx, unit, &cur_good, &cur_bad, gone, skipped)?
    {
        cur_good = sub_good;
        cur_bad = sub_bad;
    }
    Ok(cur_bad)
}

fn bisect_gone_chain(
    ctx: &mut EvalCtx<'_>,
    unit: &TestUnit,
    chain: &[String],
    gone: &[String],
    skipped: &[String],
) -> Result<Option<(String, String)>> {
    let (mut lo, mut hi) = (0usize, chain.len() - 1);
    while hi - lo > 1 {
        let mid = lo + (hi - lo) / 2;
        let eval = ctx.eval(unit, &chain[mid], "bisecting", true)?;
        let Some(cases) = eval.outcome.test_cases.as_deref() else {
            return Ok(None);
        };
        if has_gone_or_skipped(cases, gone, skipped) {
            hi = mid;
        } else {
            lo = mid;
        }
    }
    Ok(Some((chain[lo].clone(), chain[hi].clone())))
}

fn drill_merge_gone(
    ctx: &mut EvalCtx<'_>,
    unit: &TestUnit,
    good: &str,
    bad: &str,
    gone: &[String],
    skipped: &[String],
) -> Result<Option<(String, String)>> {
    for (branch_good, after) in ctx.repo.merge_drill_chains(good, bad)? {
        let Some(branch_tip) = after.last() else {
            continue;
        };
        let tip_eval = ctx.eval(unit, branch_tip, "bisecting", true)?;
        let Some(tip_cases) = tip_eval.outcome.test_cases.as_deref() else {
            continue;
        };
        if !has_gone_or_skipped(tip_cases, gone, skipped) {
            continue;
        }
        if branch_good != good {
            let good_eval = ctx.eval(unit, &branch_good, "bisecting", true)?;
            let Some(good_cases) = good_eval.outcome.test_cases.as_deref() else {
                continue;
            };
            if has_gone_or_skipped(good_cases, gone, skipped) {
                continue;
            }
        }
        let chain: Vec<String> = std::iter::once(branch_good).chain(after).collect();
        if let Some(pair) = bisect_gone_chain(ctx, unit, &chain, gone, skipped)? {
            return Ok(Some(pair));
        }
    }
    Ok(None)
}

fn has_gone_or_skipped(cases: &[TestCase], gone: &[String], skipped: &[String]) -> bool {
    let by_name: HashMap<&str, CaseStatus> =
        cases.iter().map(|c| (c.name.as_str(), c.status)).collect();
    gone.iter().any(|name| !by_name.contains_key(name.as_str()))
        || skipped
            .iter()
            .any(|name| by_name.get(name.as_str()) == Some(&CaseStatus::Skip))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stored(status: CaseStatus, file: Option<&str>) -> StoredTestCase {
        StoredTestCase {
            status,
            file: file.map(str::to_string),
        }
    }

    fn tc(name: &str, status: CaseStatus, file: Option<&str>) -> TestCase {
        let (class, case) = name.split_once("::").unwrap_or(("", name));
        TestCase::new(class, case, status, file.map(str::to_string))
    }

    #[test]
    fn detects_newly_failed_gone_skipped_and_renamed() {
        let mut prev = HashMap::new();
        prev.insert("s::keep".into(), stored(CaseStatus::Pass, Some("a.rs")));
        prev.insert("s::broken".into(), stored(CaseStatus::Pass, Some("b.rs")));
        prev.insert("s::old_name".into(), stored(CaseStatus::Pass, Some("c.rs")));
        prev.insert("s::to_skip".into(), stored(CaseStatus::Pass, Some("d.rs")));
        prev.insert("s::already_skip".into(), stored(CaseStatus::Skip, None));

        let curr = vec![
            tc("s::broken", CaseStatus::Fail, Some("b.rs")),
            tc("s::keep", CaseStatus::Pass, Some("a.rs")),
            tc("s::new_name", CaseStatus::Pass, Some("c2.rs")),
            tc("s::to_skip", CaseStatus::Skip, Some("d.rs")),
        ];

        let d = diff_cases(&prev, &curr);
        assert_eq!(d.newly_failed, vec!["s::broken"]);
        assert_eq!(d.gone, vec!["s::old_name"]);
        assert_eq!(d.skipped, vec!["s::to_skip"]);
        assert_eq!(d.added, vec!["s::new_name"]);
        assert_eq!(d.gone_files, vec!["c.rs", "c2.rs", "d.rs"]);
        assert_eq!(d.failed_files, vec!["b.rs"]);
    }
}
