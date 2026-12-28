//! Capture JUnit evidence while it still belongs to the finished check.

use crate::core::check_cmd;
use aigit_plugin_kit::diagnostics::{fingerprint, review::Test};
use aigit_plugin_kit::git::config_regexp_in;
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
    let reports = if local {
        fields.iter().any(|(key, value)| key.ends_with(".report") && !value.trim().is_empty())
    } else {
        simple_check && select(&fields, None, direct).is_some()
    };
    if !reports
        && !(local || compiler)
    {
        return None;
    }
    fields.iter().any(|(key, value)| {
        (key.ends_with(".cmd") || key.ends_with(".fastcmd")) && !value.trim().is_empty()
    }).then_some(())?;
    Some(Start {
        definition: fingerprint(&fields).ok()?,
        report_since: reports.then(SystemTime::now),
    })
}

pub(super) fn select(
    fields: &[(String, String)],
    block: Option<&str>,
    command: &str,
) -> Option<(String, Vec<String>)> {
    let commands: BTreeMap<_, _> = fields.iter().filter_map(|(key, value)| {
        let stem = key.strip_suffix(".cmd")?;
        (stem == "aigit-test" || stem.starts_with("aigit-test.block."))
            .then_some((stem, value.trim()))
    }).collect();
    let mut eligible = commands.into_iter().filter_map(|(stem, cmd)| {
        let key = stem.strip_prefix("aigit-test.block.")
            .map_or_else(|| "@all".to_owned(), |name| format!("block:{name}"));
        if command != cmd || block.is_some_and(|block| block != key) {
            return None;
        }
        let report_key = format!("{stem}.report");
        let reports: Vec<_> = fields.iter().filter(|(key, _)| key == &report_key)
            .map(|(_, value)| value.trim())
            .filter(|value| !value.is_empty())
            .map(str::to_owned)
            .collect();
        (!reports.is_empty()).then_some((key, reports))
    });
    let selected = eligible.next()?;
    (selected.0 == "@all" || eligible.next().is_none()).then_some(selected)
}

/// Copy fresh XML into a bounded buffer. Only its failed cases need to be
/// persisted for the worker, so replacing a report cannot change its input.
pub(super) fn failures(root: &Path, patterns: &[String], since: SystemTime) -> Option<Vec<Test>> {
    let root = root.canonicalize().ok()?;
    let mut tests = BTreeMap::new();
    let mut remaining = MAX_REPORT_BYTES;
    for rel in find_reports(&root, patterns).ok()? {
        let path = root.join(rel).canonicalize().ok()?;
        if !path.starts_with(&root) {
            return None;
        }
        let file = File::open(path).ok()?;
        let metadata = file.metadata().ok()?;
        if metadata.modified().ok()? <= since {
            continue;
        }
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
    (!tests.is_empty()).then(|| tests.into_values().collect())
}
