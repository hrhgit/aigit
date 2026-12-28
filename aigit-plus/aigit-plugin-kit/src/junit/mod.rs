//! JUnit XML test-case types, report file discovery/cleanup, and path normalization.

pub mod xml;

use crate::{Result, glob};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Component, Path};
use xml::parse_junit_xml;

/// Outcome of one test case parsed from JUnit XML.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CaseStatus {
    Pass,
    Fail,
    Skip,
}

impl CaseStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            CaseStatus::Pass => "pass",
            CaseStatus::Fail => "fail",
            CaseStatus::Skip => "skip",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "pass" => Some(CaseStatus::Pass),
            "fail" => Some(CaseStatus::Fail),
            "skip" => Some(CaseStatus::Skip),
            _ => None,
        }
    }

    fn rank(self) -> u8 {
        match self {
            CaseStatus::Pass => 0,
            CaseStatus::Skip => 1,
            CaseStatus::Fail => 2,
        }
    }
}

/// One parsed JUnit test case.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TestCase {
    pub name: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub classname: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub case_name: String,
    pub status: CaseStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
}

impl TestCase {
    pub fn new(
        classname: impl Into<String>,
        case_name: impl Into<String>,
        status: CaseStatus,
        file: Option<String>,
    ) -> Self {
        let classname = classname.into();
        let case_name = case_name.into();
        let name = full_case_name(&classname, &case_name);
        Self {
            name,
            classname,
            case_name,
            status,
            file,
        }
    }

    pub fn class(&self) -> &str {
        &self.classname
    }

    pub fn raw_name(&self) -> &str {
        if self.case_name.is_empty() {
            &self.name
        } else {
            &self.case_name
        }
    }
}

pub fn full_case_name(classname: &str, case_name: &str) -> String {
    if classname.is_empty() {
        case_name.to_string()
    } else {
        format!("{classname}::{case_name}")
    }
}

/// Remove existing files matching `patterns` under `root` before running a test
/// command so stale reports from earlier runs are never read back.
pub fn clean_reports(root: &Path, patterns: &[String]) {
    if patterns.is_empty() {
        return;
    }
    if let Ok(files) = find_reports(root, patterns) {
        for rel in files {
            let _ = fs::remove_file(root.join(rel));
        }
    }
}

/// Reason why reading JUnit XML reports failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReportErr {
    /// No files matched the configured report globs.
    Missing(String),
    /// Reading or parsing a matched report file failed.
    Invalid(String),
}

impl ReportErr {
    pub fn into_message(self) -> String {
        match self {
            Self::Missing(msg) | Self::Invalid(msg) => msg,
        }
    }
}

/// Locate all files matching `patterns` under `root` and parse them as JUnit XML.
/// Returns `Err(reason)` if no files match or any matched file fails to read/parse.
pub fn read_reports(
    root: &Path,
    patterns: &[String],
) -> std::result::Result<Vec<TestCase>, String> {
    read_reports_detail(root, patterns).map_err(ReportErr::into_message)
}

/// Structured variant of [`read_reports`] distinguishing missing report files
/// (valid when a single-test `rerun` command exited 0 with no matching tests)
/// from unreadable or malformed XML.
pub fn read_reports_detail(
    root: &Path,
    patterns: &[String],
) -> std::result::Result<Vec<TestCase>, ReportErr> {
    let files = find_reports(root, patterns)
        .map_err(|e| ReportErr::Invalid(format!("查找测试报告失败：{}", e.message)))?;
    if files.is_empty() {
        return Err(ReportErr::Missing(format!(
            "找不到匹配的测试报告（{}）",
            patterns.join(", ")
        )));
    }
    let mut merged = BTreeMap::new();
    for rel in files {
        let content = fs::read_to_string(root.join(&rel))
            .map_err(|e| ReportErr::Invalid(format!("读取测试报告 {rel} 失败：{e}")))?;
        let cases = parse_junit_xml(&content, Some(root))
            .map_err(|e| ReportErr::Invalid(format!("解析测试报告 {rel} 失败：{e}")))?;
        for case in cases {
            merge_case(&mut merged, case);
        }
    }
    Ok(merged.into_values().collect())
}

/// Find files under `root` (skipping `.git/`) whose `/`-separated relative path
/// matches any pattern in `patterns`. Returns sorted, deduplicated relative paths.
pub fn find_reports(root: &Path, patterns: &[String]) -> Result<Vec<String>> {
    if !root.is_dir() || patterns.is_empty() {
        return Ok(Vec::new());
    }
    let mut found = BTreeSet::new();
    let mut walk_roots = BTreeSet::new();
    for pat in patterns {
        let norm = normalize_pattern(pat);
        if norm.is_empty() {
            continue;
        }
        if !norm.contains(['*', '?', '[']) && !norm.ends_with('/') {
            let candidate = root.join(&norm);
            if candidate.is_file() {
                found.insert(norm);
            } else if candidate.is_dir() {
                walk_roots.insert(norm);
            }
        } else {
            walk_roots.insert(literal_dir_prefix(&norm));
        }
    }
    for prefix in walk_roots {
        let start = if prefix.is_empty() {
            root.to_path_buf()
        } else {
            root.join(&prefix)
        };
        if start.is_dir() {
            walk_dir(&start, &prefix, patterns, &mut found)?;
        }
    }
    Ok(found.into_iter().collect())
}

fn normalize_pattern(pat: &str) -> String {
    pat.trim()
        .replace('\\', "/")
        .trim_start_matches("./")
        .trim_start_matches('/')
        .to_string()
}

fn literal_dir_prefix(norm: &str) -> String {
    let mut parts = Vec::new();
    for seg in norm.trim_end_matches('/').split('/') {
        if seg.is_empty() || seg == "**" || seg.contains(['*', '?', '[']) {
            break;
        }
        parts.push(seg);
    }
    parts.join("/")
}

fn walk_dir(
    dir: &Path,
    rel_prefix: &str,
    patterns: &[String],
    out: &mut BTreeSet<String>,
) -> Result<()> {
    let entries = match fs::read_dir(dir) {
        Ok(e) => e,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e.into()),
    };
    for entry in entries {
        let entry = entry?;
        let name = entry.file_name();
        if name == ".git" {
            continue;
        }
        let Some(name_str) = name.to_str() else {
            continue;
        };
        let rel = if rel_prefix.is_empty() {
            name_str.to_string()
        } else {
            format!("{rel_prefix}/{name_str}")
        };
        let ft = entry.file_type()?;
        if ft.is_dir() {
            walk_dir(&entry.path(), &rel, patterns, out)?;
        } else if ft.is_file() && glob::matches_any(patterns, &rel) {
            out.insert(rel);
        }
    }
    Ok(())
}

/// Merge `case` into `map`, keeping higher severity (`Fail` > `Skip` > `Pass`).
fn merge_case(map: &mut BTreeMap<(String, String), TestCase>, case: TestCase) {
    let key = (case.class().to_owned(), case.raw_name().to_owned());
    match map.get_mut(&key) {
        Some(existing) => {
            if case.status.rank() > existing.status.rank() {
                existing.status = case.status;
            }
            if existing.file.is_none() {
                existing.file = case.file;
            }
        }
        None => {
            map.insert(key, case);
        }
    }
}

/// Normalize a JUnit `file` attribute into a clean repository-relative path
/// suitable for `aigit agent tell --paths-from`, or `None` if unusable.
pub fn normalize_case_file(raw: &str, test_dir: Option<&Path>) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let rel = if let Some(dir) = test_dir {
        strip_dir_prefix(trimmed, dir).unwrap_or(trimmed)
    } else {
        trimmed
    };
    let slash = rel.replace('\\', "/");
    let has_drive = slash.len() >= 2
        && slash.as_bytes()[0].is_ascii_alphabetic()
        && slash.as_bytes()[1] == b':';
    if slash.starts_with('/') || has_drive {
        return None;
    }
    let mut parts = Vec::new();
    for seg in slash.split('/') {
        match seg {
            "" | "." => continue,
            ".." => return None,
            other => parts.push(other),
        }
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join("/"))
    }
}

fn strip_dir_prefix<'a>(raw: &'a str, dir: &Path) -> Option<&'a str> {
    let path = Path::new(raw);
    if !path.is_absolute() {
        return None;
    }
    if let Ok(stripped) = path.strip_prefix(dir)
        && stripped
            .components()
            .all(|c| matches!(c, Component::Normal(_)))
    {
        return stripped.to_str();
    }
    let canon_dir = fs::canonicalize(dir).ok()?;
    let stripped = path.strip_prefix(&canon_dir).ok()?;
    stripped.to_str()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_file_paths_safely() {
        let dir = Path::new("/tmp/repo-work");
        assert_eq!(
            normalize_case_file("./tests\\a.py", Some(dir)),
            Some("tests/a.py".to_string())
        );
        assert_eq!(
            normalize_case_file("/tmp/repo-work/tests/b.rs", Some(dir)),
            Some("tests/b.rs".to_string())
        );
        assert_eq!(normalize_case_file("/etc/passwd", Some(dir)), None);
        assert_eq!(normalize_case_file("../escape.rs", Some(dir)), None);
        assert_eq!(normalize_case_file("C:\\abs\\x.rs", Some(dir)), None);
    }
}
