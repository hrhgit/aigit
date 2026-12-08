//! JUnit XML report discovery and strict streaming parser.
//!
//! Recognizes `<testsuites>`, `<testsuite>`, `<testcase>` (with `classname`,
//! `name`, `file`), and `<failure>`, `<error>`, `<skipped>` child elements.
//! Any malformed XML, unexpected root element, or unreadable/missing report
//! returns an explicit error so callers fall back to exit-code-only mode
//! instead of silently treating the run as having zero tests.

use crate::{Result, glob};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Component, Path};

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
    pub status: CaseStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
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

/// Locate all files matching `patterns` under `root` and parse them as JUnit XML.
/// Returns `Err(reason)` if no files match or any matched file fails to read/parse.
pub fn read_reports(
    root: &Path,
    patterns: &[String],
) -> std::result::Result<Vec<TestCase>, String> {
    let files =
        find_reports(root, patterns).map_err(|e| format!("查找测试报告失败：{}", e.message))?;
    if files.is_empty() {
        return Err(format!("找不到匹配的测试报告（{}）", patterns.join(", ")));
    }
    let mut merged: BTreeMap<String, TestCase> = BTreeMap::new();
    for rel in files {
        let content = fs::read_to_string(root.join(&rel))
            .map_err(|e| format!("读取测试报告 {rel} 失败：{e}"))?;
        let cases =
            parse_xml(&content, Some(root)).map_err(|e| format!("解析测试报告 {rel} 失败：{e}"))?;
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
            walk_dir(root, &start, &prefix, patterns, &mut found)?;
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
    root: &Path,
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
            walk_dir(root, &entry.path(), &rel, patterns, out)?;
        } else if ft.is_file() && glob::matches_any(patterns, &rel) {
            out.insert(rel);
        }
    }
    Ok(())
}

fn merge_case(map: &mut BTreeMap<String, TestCase>, case: TestCase) {
    match map.get_mut(&case.name) {
        Some(existing) => {
            if case.status.rank() > existing.status.rank() {
                existing.status = case.status;
            }
            if existing.file.is_none() {
                existing.file = case.file;
            }
        }
        None => {
            map.insert(case.name.clone(), case);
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

/// Parse one JUnit XML document into deduplicated `TestCase` records.
pub fn parse_xml(xml: &str, test_dir: Option<&Path>) -> std::result::Result<Vec<TestCase>, String> {
    let src = xml.strip_prefix('\u{feff}').unwrap_or(xml);
    let mut p = XmlParser::new(src, test_dir);
    p.parse()?;
    Ok(p.cases.into_values().collect())
}

struct ActiveCase {
    depth: usize,
    name: String,
    status: CaseStatus,
    file: Option<String>,
}

struct XmlParser<'a> {
    bytes: &'a [u8],
    src: &'a str,
    pos: usize,
    test_dir: Option<&'a Path>,
    stack: Vec<String>,
    suite_files: Vec<Option<String>>,
    saw_root: bool,
    current_case: Option<ActiveCase>,
    cases: BTreeMap<String, TestCase>,
}

impl<'a> XmlParser<'a> {
    fn new(src: &'a str, test_dir: Option<&'a Path>) -> Self {
        Self {
            bytes: src.as_bytes(),
            src,
            pos: 0,
            test_dir,
            stack: Vec::new(),
            suite_files: Vec::new(),
            saw_root: false,
            current_case: None,
            cases: BTreeMap::new(),
        }
    }

    fn parse(&mut self) -> std::result::Result<(), String> {
        while self.pos < self.bytes.len() {
            if self.bytes[self.pos] == b'<' {
                self.parse_markup()?;
            } else {
                self.parse_text()?;
            }
        }
        if let Some(unclosed) = self.stack.last() {
            return Err(format!("存在未闭合的标签：<{unclosed}>"));
        }
        if !self.saw_root {
            return Err("文件为空，没有 XML 根元素".to_string());
        }
        Ok(())
    }

    fn parse_text(&mut self) -> std::result::Result<(), String> {
        let start = self.pos;
        while self.pos < self.bytes.len() && self.bytes[self.pos] != b'<' {
            self.pos += 1;
        }
        let text = &self.src[start..self.pos];
        if text.contains("]]>") {
            return Err("文本中出现非法的 ]]>".to_string());
        }
        if self.stack.is_empty() && !text.trim().is_empty() {
            return Err("XML 根元素之外存在非空白文本".to_string());
        }
        Ok(())
    }

    fn parse_markup(&mut self) -> std::result::Result<(), String> {
        let rest = &self.src[self.pos..];
        if rest.starts_with("<!--") {
            self.skip_until("-->", "未闭合的 XML 注释")
        } else if rest.starts_with("<![CDATA[") {
            if self.stack.is_empty() {
                return Err("XML 根元素之外不能出现 CDATA".to_string());
            }
            self.skip_until("]]>", "未闭合的 CDATA 段")
        } else if rest.starts_with("<?") {
            self.skip_until("?>", "未闭合的 XML 处理指令")
        } else if rest.starts_with("<!DOCTYPE") || rest.starts_with("<!doctype") {
            self.skip_doctype()
        } else if rest.starts_with("<!") {
            Err("不支持或损坏的 XML 声明".to_string())
        } else if rest.starts_with("</") {
            self.parse_end_tag()
        } else {
            self.parse_start_tag()
        }
    }

    fn skip_until(&mut self, end: &str, err_msg: &str) -> std::result::Result<(), String> {
        let rest = &self.src[self.pos..];
        let Some(idx) = rest.find(end) else {
            return Err(err_msg.to_string());
        };
        self.pos += idx + end.len();
        Ok(())
    }

    fn skip_doctype(&mut self) -> std::result::Result<(), String> {
        self.pos += 2;
        let mut bracket_depth = 0usize;
        let mut quote: Option<u8> = None;
        while self.pos < self.bytes.len() {
            let b = self.bytes[self.pos];
            self.pos += 1;
            if let Some(q) = quote {
                if b == q {
                    quote = None;
                }
                continue;
            }
            match b {
                b'"' | b'\'' => quote = Some(b),
                b'[' => bracket_depth += 1,
                b']' => bracket_depth = bracket_depth.saturating_sub(1),
                b'>' if bracket_depth == 0 => return Ok(()),
                _ => {}
            }
        }
        Err("未闭合的 DOCTYPE 声明".to_string())
    }

    fn parse_start_tag(&mut self) -> std::result::Result<(), String> {
        self.pos += 1; // consume '<'
        let tag = self.read_name("标签名无效")?;
        let mut attrs = Vec::new();
        let mut seen_attr = BTreeSet::new();
        let self_closing = loop {
            self.skip_ws();
            if self.pos >= self.bytes.len() {
                return Err(format!("标签 <{tag}> 未闭合"));
            }
            match self.bytes[self.pos] {
                b'>' => {
                    self.pos += 1;
                    break false;
                }
                b'/' => {
                    if self.bytes.get(self.pos + 1) != Some(&b'>') {
                        return Err(format!("标签 <{tag}> 语法错误：'/' 后必须是 '>'"));
                    }
                    self.pos += 2;
                    break true;
                }
                _ => {
                    let key = self.read_name("属性名无效")?;
                    if !seen_attr.insert(key.clone()) {
                        return Err(format!("标签 <{tag}> 存在重复属性 {key}"));
                    }
                    self.skip_ws();
                    if self.bytes.get(self.pos) != Some(&b'=') {
                        return Err(format!("属性 {key} 缺少 '='"));
                    }
                    self.pos += 1;
                    self.skip_ws();
                    let val = self.read_attr_value(&key)?;
                    attrs.push((key, val));
                }
            }
        };

        let local = local_name(&tag);
        if self.stack.is_empty() {
            if self.saw_root {
                return Err("存在多个 XML 根元素".to_string());
            }
            if local != "testsuite" && local != "testsuites" {
                return Err(format!(
                    "根节点不是 testsuite 或 testsuites（实际：<{tag}>）"
                ));
            }
            self.saw_root = true;
        }

        let depth = self.stack.len();
        self.on_start(local, depth, &attrs)?;
        if self_closing {
            self.on_end(local, depth);
        } else {
            self.stack.push(tag);
        }
        Ok(())
    }

    fn parse_end_tag(&mut self) -> std::result::Result<(), String> {
        self.pos += 2; // consume '</'
        let tag = self.read_name("结束标签名无效")?;
        self.skip_ws();
        if self.bytes.get(self.pos) != Some(&b'>') {
            return Err(format!("结束标签 </{tag}> 缺少 '>'"));
        }
        self.pos += 1;
        let Some(expected) = self.stack.pop() else {
            return Err(format!("多余的结束标签：</{tag}>"));
        };
        if expected != tag {
            return Err(format!("标签不匹配：期望 </{expected}>，实际 </{tag}>"));
        }
        let depth = self.stack.len();
        self.on_end(local_name(&tag), depth);
        Ok(())
    }

    fn on_start(
        &mut self,
        local: &str,
        depth: usize,
        attrs: &[(String, String)],
    ) -> std::result::Result<(), String> {
        match local {
            "testsuite" => {
                let suite_file = find_attr(attrs, "file")
                    .and_then(|f| normalize_case_file(f, self.test_dir))
                    .or_else(|| self.suite_files.last().cloned().flatten());
                self.suite_files.push(suite_file);
            }
            "testcase" => {
                let name_attr = find_attr(attrs, "name").unwrap_or("").trim();
                let class_attr = find_attr(attrs, "classname").unwrap_or("").trim();
                if name_attr.is_empty() {
                    return Err("testcase 缺少 name 属性".to_string());
                }
                let full_name = if class_attr.is_empty() {
                    name_attr.to_string()
                } else {
                    format!("{class_attr}::{name_attr}")
                };
                let file = find_attr(attrs, "file")
                    .and_then(|f| normalize_case_file(f, self.test_dir))
                    .or_else(|| self.suite_files.last().cloned().flatten());
                self.current_case = Some(ActiveCase {
                    depth,
                    name: full_name,
                    status: CaseStatus::Pass,
                    file,
                });
            }
            "failure" | "error" => {
                if let Some(case) = &mut self.current_case
                    && depth == case.depth + 1
                {
                    case.status = CaseStatus::Fail;
                }
            }
            "skipped" => {
                if let Some(case) = &mut self.current_case
                    && depth == case.depth + 1
                    && case.status == CaseStatus::Pass
                {
                    case.status = CaseStatus::Skip;
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn on_end(&mut self, local: &str, depth: usize) {
        if local == "testsuite" {
            self.suite_files.pop();
        } else if local == "testcase"
            && self.current_case.as_ref().is_some_and(|c| c.depth == depth)
            && let Some(active) = self.current_case.take()
        {
            merge_case(
                &mut self.cases,
                TestCase {
                    name: active.name,
                    status: active.status,
                    file: active.file,
                },
            );
        }
    }

    fn skip_ws(&mut self) {
        while self.pos < self.bytes.len() && self.bytes[self.pos].is_ascii_whitespace() {
            self.pos += 1;
        }
    }

    fn read_name(&mut self, err_msg: &str) -> std::result::Result<String, String> {
        let start = self.pos;
        while self.pos < self.bytes.len() {
            let b = self.bytes[self.pos];
            if b.is_ascii_whitespace() || matches!(b, b'<' | b'>' | b'/' | b'=' | b'"' | b'\'') {
                break;
            }
            self.pos += 1;
        }
        if self.pos == start {
            return Err(err_msg.to_string());
        }
        Ok(self.src[start..self.pos].to_string())
    }

    fn read_attr_value(&mut self, attr: &str) -> std::result::Result<String, String> {
        let Some(&quote) = self.bytes.get(self.pos) else {
            return Err(format!("属性 {attr} 缺少属性值"));
        };
        if quote != b'"' && quote != b'\'' {
            return Err(format!("属性 {attr} 的值必须用引号包起来"));
        }
        self.pos += 1;
        let start = self.pos;
        while self.pos < self.bytes.len() {
            let b = self.bytes[self.pos];
            if b == quote {
                let raw = &self.src[start..self.pos];
                self.pos += 1;
                return unescape_entities(raw);
            }
            if b == b'<' {
                return Err(format!("属性 {attr} 的值里不能直接包含 '<'"));
            }
            self.pos += 1;
        }
        Err(format!("属性 {attr} 的引号未闭合"))
    }
}

fn find_attr<'a>(attrs: &'a [(String, String)], name: &str) -> Option<&'a str> {
    attrs
        .iter()
        .find(|(k, _)| local_name(k) == name)
        .map(|(_, v)| v.as_str())
}

fn local_name(name: &str) -> &str {
    name.rsplit_once(':').map_or(name, |(_, local)| local)
}

fn unescape_entities(raw: &str) -> std::result::Result<String, String> {
    if !raw.contains('&') {
        return Ok(raw.to_string());
    }
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        let after = &rest[amp + 1..];
        let Some(semi) = after.find(';') else {
            return Err("XML 实体引用缺少 ';'".to_string());
        };
        let entity = &after[..semi];
        match entity {
            "lt" => out.push('<'),
            "gt" => out.push('>'),
            "amp" => out.push('&'),
            "quot" => out.push('"'),
            "apos" => out.push('\''),
            num if num.starts_with('#') => {
                let code =
                    if let Some(hex) = num.strip_prefix("#x").or_else(|| num.strip_prefix("#X")) {
                        u32::from_str_radix(hex, 16)
                    } else {
                        num[1..].parse::<u32>()
                    }
                    .map_err(|_| format!("无效的数字实体：&{entity};"))?;
                let ch =
                    char::from_u32(code).ok_or_else(|| format!("无效的字符码位：&{entity};"))?;
                out.push(ch);
            }
            _ => return Err(format!("未知的 XML 实体：&{entity};")),
        }
        rest = &after[semi + 1..];
    }
    out.push_str(rest);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_pass_fail_error_skipped_and_files() {
        let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
        <testsuites>
          <testsuite name="math" file="tests/math.py">
            <testcase classname="tests.math" name="test_add" />
            <testcase classname="tests.math" name="test_sub" file="./tests/sub.py">
              <failure message="1 != 2"><![CDATA[<expected> 2]]></failure>
            </testcase>
            <testcase classname="tests.math" name="test_err">
              <error type="Boom">panic</error>
            </testcase>
            <testcase classname="tests.math" name="test_skip">
              <!-- <failure/> inside comment must be ignored -->
              <skipped message="wip" />
            </testcase>
            <testcase name="bare_test">
              <system-out><![CDATA[<failure/> in output]]></system-out>
            </testcase>
          </testsuite>
        </testsuites>"#;

        let cases = parse_xml(xml, None).unwrap();
        assert_eq!(
            cases,
            vec![
                TestCase {
                    name: "bare_test".to_string(),
                    status: CaseStatus::Pass,
                    file: Some("tests/math.py".to_string()),
                },
                TestCase {
                    name: "tests.math::test_add".to_string(),
                    status: CaseStatus::Pass,
                    file: Some("tests/math.py".to_string()),
                },
                TestCase {
                    name: "tests.math::test_err".to_string(),
                    status: CaseStatus::Fail,
                    file: Some("tests/math.py".to_string()),
                },
                TestCase {
                    name: "tests.math::test_skip".to_string(),
                    status: CaseStatus::Skip,
                    file: Some("tests/math.py".to_string()),
                },
                TestCase {
                    name: "tests.math::test_sub".to_string(),
                    status: CaseStatus::Fail,
                    file: Some("tests/sub.py".to_string()),
                },
            ]
        );
    }

    #[test]
    fn parses_entities_bom_and_empty_suite() {
        let xml = "\u{feff}<testsuite name=\"empty\"></testsuite>";
        assert!(parse_xml(xml, None).unwrap().is_empty());

        let xml2 =
            r#"<testsuite><testcase classname="a&amp;b" name="x&lt;1&gt;&#x21;"/></testsuite>"#;
        let cases = parse_xml(xml2, None).unwrap();
        assert_eq!(cases[0].name, "a&b::x<1>!");
    }

    #[test]
    fn rejects_malformed_or_non_junit_xml() {
        for bad in [
            "",
            "   ",
            "plain text",
            "<html/>",
            "<testsuite><testcase name=\"a\"></testsuite>",
            "<testsuite><testcase name=\"a\"",
            "<testsuite><testcase name=unquoted/></testsuite>",
            "<testsuite><testcase classname=\"only_class\"/></testsuite>",
            "<testsuite><!-- unclosed comment",
            "<testsuite><![CDATA[unclosed",
            "<testsuite/><testsuite/>",
        ] {
            assert!(parse_xml(bad, None).is_err(), "expected error for: {bad:?}");
        }
    }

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
