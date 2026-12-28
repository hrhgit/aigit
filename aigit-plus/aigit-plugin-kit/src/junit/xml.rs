//! Strict streaming XML 1.0 parser specialized for JUnit XML reports.
//!
//! Recognizes `<testsuites>`, `<testsuite>`, `<testcase>` (with `classname`,
//! `name`, `file`), and `<failure>`, `<error>`, `<skipped>` child elements.
//! Any malformed markup, unclosed/mismatched tags, invalid entities, or
//! non-JUnit root element returns an explicit Chinese error message.

use super::{CaseStatus, TestCase, merge_case, normalize_case_file};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

/// Parse one JUnit XML document into deduplicated `TestCase` records.
pub fn parse_junit_xml(
    xml: &str,
    test_dir: Option<&Path>,
) -> std::result::Result<Vec<TestCase>, String> {
    let src = xml.strip_prefix('\u{feff}').unwrap_or(xml);
    let mut p = XmlParser::new(src, test_dir);
    p.parse()?;
    Ok(p.cases.into_values().collect())
}

struct ActiveCase {
    depth: usize,
    classname: String,
    case_name: String,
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
    cases: BTreeMap<(String, String), TestCase>,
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
        let (attrs, self_closing) = self.read_attrs(&tag)?;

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

    fn read_attrs(
        &mut self,
        tag: &str,
    ) -> std::result::Result<(Vec<(String, String)>, bool), String> {
        let mut attrs = Vec::new();
        let mut seen = BTreeSet::new();
        loop {
            self.skip_ws();
            if self.pos >= self.bytes.len() {
                return Err(format!("标签 <{tag}> 未闭合"));
            }
            match self.bytes[self.pos] {
                b'>' => {
                    self.pos += 1;
                    return Ok((attrs, false));
                }
                b'/' => {
                    if self.bytes.get(self.pos + 1) != Some(&b'>') {
                        return Err(format!("标签 <{tag}> 语法错误：'/' 后必须是 '>'"));
                    }
                    self.pos += 2;
                    return Ok((attrs, true));
                }
                _ => {
                    let key = self.read_name("属性名无效")?;
                    if !seen.insert(key.clone()) {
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
        }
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
                let file = find_attr(attrs, "file")
                    .and_then(|f| normalize_case_file(f, self.test_dir))
                    .or_else(|| self.suite_files.last().cloned().flatten());
                self.current_case = Some(ActiveCase {
                    depth,
                    classname: class_attr.to_string(),
                    case_name: name_attr.to_string(),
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
                TestCase::new(
                    active.classname,
                    active.case_name,
                    active.status,
                    active.file,
                ),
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
                if !is_xml10_char(code) {
                    return Err(format!("非法的 XML 1.0 字符码位：&{entity};"));
                }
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

/// XML 1.0 §2.2 `Char` production: rejects NUL (`&#0;`), other illegal C0
/// controls, surrogates, and noncharacters `0xFFFE`/`0xFFFF`.
fn is_xml10_char(code: u32) -> bool {
    matches!(
        code,
        0x09 | 0x0A | 0x0D | 0x20..=0xD7FF | 0xE000..=0xFFFD | 0x10000..=0x10FFFF
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn equal_display_names_do_not_merge_distinct_identities() {
        let cases = parse_junit_xml(
            r#"<testsuite>
            <testcase classname="a::b" name="c"><failure/></testcase>
            <testcase classname="a" name="b::c"/>
        </testsuite>"#,
            None,
        )
        .unwrap();
        assert_eq!(
            cases,
            vec![
                TestCase::new("a", "b::c", CaseStatus::Pass, None),
                TestCase::new("a::b", "c", CaseStatus::Fail, None),
            ]
        );
    }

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

        let cases = parse_junit_xml(xml, None).unwrap();
        assert_eq!(
            cases,
            vec![
                TestCase::new(
                    "",
                    "bare_test",
                    CaseStatus::Pass,
                    Some("tests/math.py".into())
                ),
                TestCase::new(
                    "tests.math",
                    "test_add",
                    CaseStatus::Pass,
                    Some("tests/math.py".into()),
                ),
                TestCase::new(
                    "tests.math",
                    "test_err",
                    CaseStatus::Fail,
                    Some("tests/math.py".into()),
                ),
                TestCase::new(
                    "tests.math",
                    "test_skip",
                    CaseStatus::Skip,
                    Some("tests/math.py".into()),
                ),
                TestCase::new(
                    "tests.math",
                    "test_sub",
                    CaseStatus::Fail,
                    Some("tests/sub.py".into()),
                ),
            ]
        );
    }

    #[test]
    fn parses_entities_bom_and_empty_suite() {
        let xml = "\u{feff}<testsuite name=\"empty\"></testsuite>";
        assert!(parse_junit_xml(xml, None).unwrap().is_empty());

        let xml2 = r#"<testsuite><testcase classname="a&amp;b" name="x&lt;1&gt;&#x21;&#9;y&#10;z"/></testsuite>"#;
        let cases = parse_junit_xml(xml2, None).unwrap();
        assert_eq!(cases[0].name, "a&b::x<1>!\ty\nz");
    }

    #[test]
    fn rejects_illegal_xml10_char_refs() {
        for bad in [
            r#"<testsuite><testcase name="nul&#0;char"/></testsuite>"#,
            r#"<testsuite><testcase name="nul&#x0;char"/></testsuite>"#,
            r#"<testsuite><testcase name="ctrl&#x0b;char"/></testsuite>"#,
            r#"<testsuite><testcase name="nonchar&#xFFFF;"/></testsuite>"#,
        ] {
            assert!(
                parse_junit_xml(bad, None).is_err(),
                "expected XML 1.0 rejection for: {bad}"
            );
        }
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
            assert!(
                parse_junit_xml(bad, None).is_err(),
                "expected error for: {bad:?}"
            );
        }
    }
}
