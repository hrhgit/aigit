//! Capture JUnit evidence while it still belongs to the finished check.

use crate::core::check_cmd;
use aigit_plugin_kit::diagnostics::{fingerprint, review::Test};
use aigit_plugin_kit::git::config_regexp_in;
use aigit_plugin_kit::glob;
use aigit_plugin_kit::junit::{CaseStatus, find_reports, xml::parse_junit_xml};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs::File;
use std::io::Read;
use std::path::Path;
use std::time::SystemTime;

const MAX_REPORT_BYTES: u64 = 5_000_000;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) struct Start {
    pub(super) definition: String,
    pub(super) report_since: Option<SystemTime>,
}

pub(super) fn start(root: &Path, command: &str, checks: &[String]) -> Option<Start> {
    let local = check_cmd::is_local(command);
    let direct = super::inherited::direct_command(command);
    let compiler = direct.starts_with("cargo ") && direct.contains("--message-format");
    let simple_check = check_cmd::simple_words(command).is_some()
        && check_cmd::analyze_lazy(command, || checks).is_some();
    if !local && !compiler && !simple_check {
        return None;
    }
    let fields = config_regexp_in(root, r"^aigit-test\.").ok()?;
    let reports = (local || simple_check)
        && fields
            .iter()
            .any(|(key, value)| key.ends_with(".report") && !value.trim().is_empty());
    if !(reports || local || compiler) {
        return None;
    }
    fields
        .iter()
        .any(|(key, value)| {
            (key.ends_with(".cmd") || key.ends_with(".fastcmd")) && !value.trim().is_empty()
        })
        .then_some(())?;
    Some(Start {
        definition: fingerprint(&fields).ok()?,
        report_since: reports.then(SystemTime::now),
    })
}

struct Unit<'a> {
    key: String,
    command: &'a str,
    patterns: Vec<String>,
}

fn units<'a>(fields: &'a [(String, String)], block: Option<&str>) -> Vec<Unit<'a>> {
    let commands: BTreeMap<_, _> = fields
        .iter()
        .filter_map(|(key, value)| {
            let stem = key.strip_suffix(".cmd")?;
            (stem == "aigit-test" || stem.starts_with("aigit-test.block."))
                .then_some((stem, value.trim()))
        })
        .collect();
    commands
        .into_iter()
        .filter_map(|(stem, command)| {
            let key = stem
                .strip_prefix("aigit-test.block.")
                .map_or_else(|| "@all".to_owned(), |name| format!("block:{name}"));
            if block.is_some_and(|block| block != key) {
                return None;
            }
            let report_key = format!("{stem}.report");
            let patterns: Vec<_> = fields
                .iter()
                .filter(|(key, _)| key == &report_key)
                .map(|(_, value)| value.trim())
                .filter(|value| !value.is_empty())
                .map(str::to_owned)
                .collect();
            (!command.is_empty() && !patterns.is_empty()).then_some(Unit {
                key,
                command,
                patterns,
            })
        })
        .collect()
}

pub(super) struct Captured<'a> {
    pub(super) block: String,
    pub(super) configured_command: &'a str,
    pub(super) tests: Vec<Test>,
}

/// Copy fresh XML into a bounded buffer. Only its failed cases need to be
/// persisted for the worker, so replacing a report cannot change its input.
pub(super) fn capture<'a>(
    root: &Path,
    fields: &'a [(String, String)],
    block: Option<&str>,
    command: &str,
    since: SystemTime,
) -> Option<Captured<'a>> {
    let root = root.canonicalize().ok()?;
    let units = units(fields, block);
    let patterns = units
        .iter()
        .flat_map(|unit| unit.patterns.iter().cloned())
        .collect::<Vec<_>>();
    let mut fresh = Vec::new();
    let mut tests = BTreeMap::new();
    let mut remaining = MAX_REPORT_BYTES;
    for rel in find_reports(&root, &patterns).ok()? {
        let path = root.join(&rel).canonicalize().ok()?;
        if !path.starts_with(&root) {
            return None;
        }
        let file = File::open(path).ok()?;
        let metadata = file.metadata().ok()?;
        if metadata.modified().ok()? <= since {
            continue;
        }
        fresh.push(rel);
        if metadata.len() > remaining {
            return None;
        }
        let mut xml = String::new();
        let len = file.take(remaining + 1).read_to_string(&mut xml).ok()?;
        remaining = remaining.checked_sub(len as u64)?;
        for case in parse_junit_xml(&xml, Some(&root)).ok()? {
            if case.status == CaseStatus::Fail {
                let key = (case.class().to_owned(), case.raw_name().to_owned());
                let test = tests.entry(key).or_insert_with_key(|(class, name)| Test {
                    class: class.clone(),
                    name: name.clone(),
                    file: None,
                });
                if test.file.is_none() {
                    test.file = case.file;
                }
            }
        }
    }
    if tests.is_empty() {
        return None;
    }
    // A filtered foreground run can use the same report as the full command.
    // Every report must belong to one unit before comparing any of its cases.
    let precedence = |unit: &Unit<'_>| (unit.command != command, unit.key != "@all");
    let covering: Vec<_> = units
        .into_iter()
        .filter(|unit| {
            fresh
                .iter()
                .all(|path| glob::matches_any(&unit.patterns, path))
        })
        .collect();
    let unit = covering.iter().min_by_key(|unit| precedence(unit))?;
    if covering
        .iter()
        .filter(|other| precedence(other) == precedence(unit))
        .count()
        != 1
    {
        return None;
    }
    Some(Captured {
        block: unit.key.clone(),
        configured_command: unit.command,
        tests: tests.into_values().collect(),
    })
}
