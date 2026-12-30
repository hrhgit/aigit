//! 统一核对插件的每一处登记（内核插件点、git 配置、属性文件、公共目录文件）：
//! 缺哪处报哪处、给一条补齐命令，供各插件 `status` 共用。

use crate::Result;
use crate::aigit::Point;
use crate::git::{Git, RepoDirs, command_for, output};
use serde::Serialize;
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::fs;
use std::path::Path;

/// 单个需要核对的登记项。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RegistrationItem<'a> {
    /// 内核插件点（`aigit.preLand` / `aigit.onEvent` / `aigit.status`），要求配置值包含插件名。
    Point(Point),
    /// git 配置项存在且非空（如 `merge.aigit-mergedriver.driver`）。
    ConfigNonEmpty(&'a str),
    /// git 配置项最后一个生效值等于指定字符串（如 `merge.default = aigit-mergedriver`）。
    ConfigEquals { key: &'a str, value: &'a str },
    /// 仓库属性文件（`$GIT_COMMON_DIR/info/attributes`、主工作树 `.gitattributes`
    /// 或主干/`HEAD` 中的 `.gitattributes`）含指定属性记号（如 `merge=aigit-mergedriver`）。
    GitAttr(&'a str),
    /// `$GIT_COMMON_DIR/<rel_path>` 文件存在且包含指定片段（如 `info/exclude` 标记块）。
    CommonFileContains {
        label: &'a str,
        rel_path: &'a str,
        needle: &'a str,
    },
    /// 多选一：满足任一项即视为到位；全缺时用 `label` 报缺。
    AnyOf {
        label: &'a str,
        options: &'a [RegistrationItem<'a>],
    },
}

impl<'a> RegistrationItem<'a> {
    /// 给人看也给 JSON 用的登记项名。
    pub fn label(&self) -> String {
        match self {
            Self::Point(p) => p.config_key().to_string(),
            Self::ConfigNonEmpty(k) => (*k).to_string(),
            Self::ConfigEquals { key, .. } => (*key).to_string(),
            Self::GitAttr(attr) => format!(".gitattributes / info/attributes 中的 {attr}"),
            Self::CommonFileContains { label, .. } | Self::AnyOf { label, .. } => {
                (*label).to_string()
            }
        }
    }

    fn collect_config_keys(&self, out: &mut BTreeSet<String>) {
        match self {
            Self::Point(p) => {
                out.insert(p.config_key().to_ascii_lowercase());
            }
            Self::ConfigNonEmpty(k) | Self::ConfigEquals { key: k, .. } => {
                // Git 把节名和变量名转成小写，保留子节的大小写。
                out.insert((*k).to_owned());
                out.insert(k.to_ascii_lowercase());
            }
            Self::GitAttr(_) | Self::CommonFileContains { .. } => {}
            Self::AnyOf { options, .. } => {
                for opt in *options {
                    opt.collect_config_keys(out);
                }
            }
        }
    }
}

/// 一套插件登记清单的核对规则。
#[derive(Debug, Clone)]
pub struct RegistrationSpec<'a> {
    /// 插件名（如 `"bigfile"`、`"mergedriver"`），用于核对 [`Point`] 配置项。
    pub plugin: &'a str,
    /// 该插件应该具备的每一处登记。
    pub items: &'a [RegistrationItem<'a>],
    /// 缺登记时给用户的一条补齐命令（如 `"aigit mergedriver install"`）。
    pub fix: &'a str,
}

/// 统一登记核对结果（供各插件 `status --json` 与终端文本共用）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RegistrationReport {
    /// 全部要求项都到位（与顶层 `installed` 布尔字段一致）。
    pub complete: bool,
    /// 至少有一项登记存在（区分“登记不全/半卸载”与“完全没装”）。
    pub any: bool,
    /// 已到位的登记项。
    pub present: Vec<String>,
    /// 缺失的登记项。
    pub missing: Vec<String>,
    /// 缺登记时给用户的补齐命令。
    pub fix: String,
}

impl RegistrationReport {
    /// 是否处于“部分登记仍在、但缺了另几处”的半卸载状态。
    pub fn is_partial(&self) -> bool {
        !self.complete && self.any
    }

    /// 某一项登记标签是否已到位（大小写不敏感）。
    pub fn has_present(&self, label: &str) -> bool {
        self.present.iter().any(|p| p.eq_ignore_ascii_case(label))
    }

    /// 转成固定结构的 JSON 对象。
    pub fn to_json(&self) -> Value {
        json!(self)
    }

    /// 给人看的中文登记状态：全部到位给 `"已登记"`；缺部分或全缺时写明缺哪处及一条补齐命令。
    pub fn format_status(&self) -> String {
        if self.complete {
            return "已登记".to_string();
        }
        let missing: Vec<&str> = self.missing.iter().map(String::as_str).collect();
        format_missing_text(self.any, &missing, &self.fix)
    }
}

/// 从 `status --json` 里的 `registration` 字段渲染同一套中文登记状态串。
pub fn format_registration_from_json(reg: &Value) -> Option<String> {
    let complete = reg["complete"].as_bool()?;
    if complete {
        return Some("已登记".to_string());
    }
    let any = reg["any"].as_bool().unwrap_or(false);
    let missing: Vec<&str> = reg["missing"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    let fix = reg["fix"].as_str().unwrap_or("");
    Some(format_missing_text(any, &missing, fix))
}

fn format_missing_text(any: bool, missing: &[&str], fix: &str) -> String {
    let missing_part = if missing.is_empty() {
        String::new()
    } else {
        format!("缺少 {}", missing.join("、"))
    };
    if any {
        match (missing_part.is_empty(), fix.is_empty()) {
            (false, false) => format!("登记不全（{missing_part}；运行 {fix} 补齐）"),
            (false, true) => format!("登记不全（{missing_part}）"),
            (true, false) => format!("登记不全（运行 {fix} 补齐）"),
            (true, true) => "登记不全".to_string(),
        }
    } else {
        match (missing_part.is_empty(), fix.is_empty()) {
            (false, false) => format!("没登记（{missing_part}；运行 {fix}）"),
            (false, true) => format!("没登记（{missing_part}）"),
            (true, false) => format!("没登记（运行 {fix}）"),
            (true, true) => "没登记".to_string(),
        }
    }
}

/// 一次 `git config --get-regexp` 核对 `spec` 中的全部登记项（插件点、git 配置、属性文件等）。
pub fn check_registration(git: &Git, spec: &RegistrationSpec<'_>) -> Result<RegistrationReport> {
    let mut keys = BTreeSet::new();
    for item in spec.items {
        item.collect_config_keys(&mut keys);
    }
    let pairs = if keys.is_empty() {
        Vec::new()
    } else {
        let regex = keys_regex(&keys);
        git.config_regexp_opt(&regex)?
    };
    Ok(check_registration_from_pairs(git, spec, &pairs))
}

/// Evaluate registration using configuration already read by the caller.
pub fn check_registration_from_pairs(
    git: &Git,
    spec: &RegistrationSpec<'_>,
    pairs: &[(String, Option<String>)],
) -> RegistrationReport {
    evaluate_items(Some(git), spec, pairs)
}

/// 仅核对一组内核插件点（`REGISTER_POINTS`），只需一次 `git config` 调用。
pub fn check_points(
    git: &Git,
    plugin: &str,
    points: &[Point],
    fix: &str,
) -> Result<RegistrationReport> {
    let items: Vec<RegistrationItem<'_>> = points
        .iter()
        .copied()
        .map(RegistrationItem::Point)
        .collect();
    let spec = RegistrationSpec {
        plugin,
        items: &items,
        fix,
    };
    check_registration(git, &spec)
}

/// 用已经从 `git config --null --get-regexp` 读出的 `(键, 值)` 表在内存中核对一组插件点，
/// 不再起新的 `git` 子进程（供 `aigit-disk` 等合并单次配置读取的插件使用）。
pub fn check_points_from_pairs(
    plugin: &str,
    points: &[Point],
    fix: &str,
    pairs: &[(String, Option<String>)],
) -> RegistrationReport {
    let items: Vec<RegistrationItem<'_>> = points
        .iter()
        .copied()
        .map(RegistrationItem::Point)
        .collect();
    let spec = RegistrationSpec {
        plugin,
        items: &items,
        fix,
    };
    evaluate_items(None, &spec, pairs)
}

/// 在给定 `RepoDirs` 上用单次 `git config --null --get-regexp` 核对一组插件点
/// （供不用 `Git` 封装但有 `RepoDirs` 的插件如 `aigit-agent` 使用）。
pub fn check_points_in_dirs(
    dirs: &RepoDirs,
    plugin: &str,
    points: &[Point],
    fix: &str,
) -> Result<RegistrationReport> {
    let items: Vec<RegistrationItem<'_>> = points
        .iter()
        .copied()
        .map(RegistrationItem::Point)
        .collect();
    let mut keys = BTreeSet::new();
    for item in &items {
        item.collect_config_keys(&mut keys);
    }
    let pairs = if keys.is_empty() {
        Vec::new()
    } else {
        let regex = keys_regex(&keys);
        let mut cmd = command_for(dirs);
        cmd.args(["config", "--null", "--get-regexp", &regex]);
        let out = output(&mut cmd, None)?;
        if out.code != 0 && out.code != 1 {
            return crate::err("config", format!("读配置失败：{}", out.stderr.trim()));
        }
        out.records()
            .into_iter()
            .map(|rec| match rec.split_once('\n') {
                Some((k, v)) => (k.to_string(), Some(v.to_string())),
                None => (rec, None),
            })
            .collect()
    };
    let spec = RegistrationSpec {
        plugin,
        items: &items,
        fix,
    };
    Ok(evaluate_items(None, &spec, &pairs))
}

fn keys_regex(keys: &BTreeSet<String>) -> String {
    let escaped: Vec<String> = keys.iter().map(|k| escape_ere(k)).collect();
    format!("^({})$", escaped.join("|"))
}

fn escape_ere(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 4);
    for ch in s.chars() {
        if matches!(
            ch,
            '.' | '^' | '$' | '*' | '+' | '?' | '(' | ')' | '[' | ']' | '{' | '}' | '|' | '\\'
        ) {
            out.push('\\');
        }
        out.push(ch);
    }
    out
}

fn evaluate_items(
    git: Option<&Git>,
    spec: &RegistrationSpec<'_>,
    pairs: &[(String, Option<String>)],
) -> RegistrationReport {
    let mut present = Vec::new();
    let mut missing = Vec::new();
    for item in spec.items {
        if let Some(matched_label) = check_one(git, spec.plugin, item, pairs) {
            present.push(matched_label);
        } else {
            missing.push(item.label());
        }
    }
    RegistrationReport {
        complete: missing.is_empty(),
        any: !present.is_empty(),
        present,
        missing,
        fix: spec.fix.to_string(),
    }
}

fn check_one(
    git: Option<&Git>,
    plugin: &str,
    item: &RegistrationItem<'_>,
    pairs: &[(String, Option<String>)],
) -> Option<String> {
    match item {
        RegistrationItem::Point(point) => {
            let key = point.config_key();
            let hit = pairs.iter().any(|(k, v)| {
                k.eq_ignore_ascii_case(key) && v.as_deref().is_some_and(|s| s.trim() == plugin)
            });
            hit.then(|| key.to_string())
        }
        RegistrationItem::ConfigNonEmpty(key) => {
            let last = last_config_value(pairs, key);
            last.is_some_and(|v| !v.trim().is_empty())
                .then(|| (*key).to_string())
        }
        RegistrationItem::ConfigEquals { key, value } => {
            let last = last_config_value(pairs, key);
            last.is_some_and(|v| v.trim() == *value)
                .then(|| (*key).to_string())
        }
        RegistrationItem::GitAttr(attr) => {
            let g = git?;
            has_git_attr(g, attr).then(|| item.label())
        }
        RegistrationItem::CommonFileContains {
            label,
            rel_path,
            needle,
        } => {
            let g = git?;
            let path = g.common_dir.join(rel_path);
            let ok = fs::read_to_string(path)
                .ok()
                .is_some_and(|text| text.contains(needle));
            ok.then(|| (*label).to_string())
        }
        RegistrationItem::AnyOf { options, .. } => {
            for opt in *options {
                if let Some(lbl) = check_one(git, plugin, opt, pairs) {
                    return Some(lbl);
                }
            }
            None
        }
    }
}

fn last_config_value<'a>(pairs: &'a [(String, Option<String>)], key: &str) -> Option<&'a str> {
    pairs
        .iter()
        .rev()
        .find(|(k, _)| k.eq_ignore_ascii_case(key))
        .and_then(|(_, v)| v.as_deref())
}

/// 检查 `$GIT_COMMON_DIR/info/attributes`、主工作树 `.gitattributes` 或主干/`HEAD` 中的任意 `.gitattributes`
/// 是否包含指定的 git 属性记号（跳过注释行，精确按空白分词比对）。
fn has_git_attr(git: &Git, attr: &str) -> bool {
    if file_has_attr(&git.common_dir.join("info").join("attributes"), attr) {
        return true;
    }
    if git.common_dir.file_name().and_then(|n| n.to_str()) == Some(".git")
        && let Some(root) = git.common_dir.parent()
        && file_has_attr(&root.join(".gitattributes"), attr)
    {
        return true;
    }
    let target = git
        .main_commit()
        .ok()
        .flatten()
        .or_else(|| git.commit("HEAD").ok().flatten());
    let Some(commit) = target else {
        return false;
    };
    let Ok(out) = git.run(&[
        "grep",
        "-F",
        "-z",
        "--",
        attr,
        &commit,
        "--",
        ".gitattributes",
        ":(glob)**/.gitattributes",
    ]) else {
        return false;
    };
    if out.code != 0 {
        return false;
    }
    let stdout = String::from_utf8_lossy(&out.stdout);
    stdout.lines().any(|line| {
        line.split_once('\0')
            .is_some_and(|(_, content)| attr_line_has_token(content, attr))
    })
}

fn file_has_attr(path: &Path, attr: &str) -> bool {
    fs::read_to_string(path)
        .ok()
        .is_some_and(|text| text.lines().any(|line| attr_line_has_token(line, attr)))
}

/// 判断 `.gitattributes` 的一行是否在非注释属性段包含完整的 `token` 记号。
fn attr_line_has_token(line: &str, token: &str) -> bool {
    let trimmed = line.trim();
    if trimmed.is_empty() || trimmed.starts_with('#') {
        return false;
    }
    let rest = if let Some(after_quote) = trimmed.strip_prefix('"') {
        let mut escaped = false;
        let mut end = None;
        for (i, ch) in after_quote.char_indices() {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                end = Some(i + 1);
                break;
            }
        }
        match end {
            Some(idx) => &after_quote[idx..],
            None => return false,
        }
    } else {
        match trimmed.find(char::is_whitespace) {
            Some(idx) => &trimmed[idx..],
            None => return false,
        }
    };
    rest.split_whitespace().any(|t| t == token)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn attr_line_parser_handles_comments_quotes_and_exact_tokens() {
        assert!(attr_line_has_token(
            "special.txt merge=aigit-mergedriver",
            "merge=aigit-mergedriver"
        ));
        assert!(attr_line_has_token(
            "\"my file.txt\" text merge=aigit-mergedriver",
            "merge=aigit-mergedriver"
        ));
        assert!(!attr_line_has_token(
            "# special.txt merge=aigit-mergedriver",
            "merge=aigit-mergedriver"
        ));
        assert!(!attr_line_has_token(
            "merge=aigit-mergedriver",
            "merge=aigit-mergedriver"
        ));
        assert!(!attr_line_has_token(
            "special.txt merge=aigit-mergedriver2",
            "merge=aigit-mergedriver"
        ));
    }

    #[test]
    fn check_points_from_pairs_reports_complete_partial_and_absent() {
        let points = &[Point::OnEvent, Point::Status];

        let absent = check_points_from_pairs("bigfile", points, "aigit bigfile install", &[]);
        assert!(!absent.complete);
        assert!(!absent.any);
        assert_eq!(absent.missing, vec!["aigit.onEvent", "aigit.status"]);
        assert_eq!(
            absent.format_status(),
            "没登记（缺少 aigit.onEvent、aigit.status；运行 aigit bigfile install）"
        );

        let partial = check_points_from_pairs(
            "bigfile",
            points,
            "aigit bigfile install",
            &[("aigit.onevent".into(), Some("bigfile".into()))],
        );
        assert!(!partial.complete);
        assert!(partial.any);
        assert!(partial.is_partial());
        assert_eq!(partial.present, vec!["aigit.onEvent"]);
        assert_eq!(partial.missing, vec!["aigit.status"]);
        assert_eq!(
            partial.format_status(),
            "登记不全（缺少 aigit.status；运行 aigit bigfile install 补齐）"
        );
        assert_eq!(
            format_registration_from_json(&partial.to_json()).as_deref(),
            Some("登记不全（缺少 aigit.status；运行 aigit bigfile install 补齐）")
        );

        let complete = check_points_from_pairs(
            "bigfile",
            points,
            "aigit bigfile install",
            &[
                ("aigit.onevent".into(), Some("bigfile".into())),
                ("aigit.status".into(), Some("bigfile".into())),
            ],
        );
        assert!(complete.complete);
        assert!(complete.any);
        assert!(!complete.is_partial());
        assert!(complete.missing.is_empty());
        assert_eq!(complete.format_status(), "已登记");
    }
}
