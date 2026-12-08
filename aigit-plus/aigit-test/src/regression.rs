//! Per-test-case comparison and "no-regression" (只进不退) handling.
//!
//! Compares a block's newly parsed JUnit test cases against the stored baseline
//! in `test_cases`, detects newly failed, disappeared, skipped, and added tests,
//! locates the landing responsible, sends a non-todo note to its author, and
//! records an auto-expiring `tests_gone` alarm.

use crate::Result;
use crate::bisect::EvalCtx;
use crate::case_store::{GoneHeld, StoredTestCase};
use crate::config::TestUnit;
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

/// Process a passing run's parsed JUnit report: detect disappeared/skipped tests,
/// notify the landing author with a non-todo note, record a `tests_gone` alarm,
/// clear any restored alarms, and incrementally sync `test_cases`.
pub fn handle_passing_report(
    ctx: &mut EvalCtx<'_>,
    unit: &TestUnit,
    prev_passed_commit: Option<&str>,
    main_commit: &str,
    curr: &[TestCase],
) -> Result<()> {
    let prev = ctx.db.list_test_cases(&unit.key)?;
    ctx.db.resolve_restored_gone_alarms(&unit.key, curr)?;
    let diff = diff_cases(&prev, curr);

    if diff.has_regression() {
        let culprit = find_gone_culprit(
            ctx,
            unit,
            prev_passed_commit,
            main_commit,
            &diff.gone,
            &diff.skipped,
        )?;
        let note_text =
            notify::format_gone_text(&unit.name, &culprit, &diff.gone, &diff.skipped, &diff.added);
        let alarm_text = notify::format_gone_alarm_text(
            &unit.name,
            &culprit,
            &diff.gone,
            &diff.skipped,
            &diff.added,
        );
        let held = tell_gone_author(ctx, unit, &culprit, &note_text, &diff.gone_files);
        let cutoff = crate::now() - i64::from(ctx.config.gone_days) * 86400;
        ctx.db.add_gone_alarm(
            &unit.key,
            &unit.name,
            &culprit,
            &alarm_text,
            &diff.gone,
            &diff.skipped,
            &diff.added,
            held.as_ref(),
            cutoff,
        )?;
    }

    ctx.db.sync_test_cases(&unit.key, &prev, curr)?;
    Ok(())
}

fn tell_gone_author(
    ctx: &EvalCtx<'_>,
    unit: &TestUnit,
    culprit: &str,
    text: &str,
    junit_files: &[String],
) -> Option<GoneHeld> {
    let mut paths: BTreeSet<String> = ctx
        .repo
        .commit_paths(culprit)
        .unwrap_or_default()
        .into_iter()
        .collect();
    paths.extend(junit_files.iter().cloned());
    if paths.is_empty() {
        paths.extend(fallback_unit_paths(&unit.paths));
    }
    let paths: Vec<String> = paths.into_iter().collect();

    let msg = ctx.repo.commit_message(culprit).unwrap_or_default();
    let Some(change) = trailers(&msg, "Aigit-Change").pop() else {
        return Some(GoneHeld {
            dir: None,
            change: None,
            paths,
            text: text.to_string(),
            reason: "external_commit".to_string(),
        });
    };
    let target = match notify::target_of(ctx.repo, &change) {
        Ok(t) => t,
        Err(reason) => {
            return Some(GoneHeld {
                dir: None,
                change: Some(change),
                paths,
                text: text.to_string(),
                reason: reason.to_string(),
            });
        }
    };
    let display_dir = match &target.via {
        Some(_) => target.dir.split_once(':').map_or("", |(_, p)| p),
        None => &target.dir,
    };
    match notify::send_gone_note(ctx.repo, &target, &unit.name, text, &paths) {
        Ok(()) => None,
        Err(reason) => Some(GoneHeld {
            dir: Some(display_dir.to_string()),
            change: Some(change),
            paths,
            text: text.to_string(),
            reason: reason.to_string(),
        }),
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
/// or any of `skipped` became `Skip`. For a single landing, returns `main_commit`
/// immediately without extra runs; for batched landings, uses cached bisect.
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
    if after.len() <= 1 {
        return Ok(main_commit.to_string());
    }
    let chain: Vec<String> = std::iter::once(prev.to_string()).chain(after).collect();
    let (mut lo, mut hi) = (0usize, chain.len() - 1);
    while hi - lo > 1 {
        let mid = lo + (hi - lo) / 2;
        let eval = ctx.eval(unit, &chain[mid], "bisecting", true)?;
        let Some(cases) = eval.outcome.test_cases.as_deref() else {
            return Ok(main_commit.to_string());
        };
        if has_gone_or_skipped(cases, gone, skipped) {
            hi = mid;
        } else {
            lo = mid;
        }
    }
    Ok(chain[hi].clone())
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
        TestCase {
            name: name.to_string(),
            status,
            file: file.map(str::to_string),
        }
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
