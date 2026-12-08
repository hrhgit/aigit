//! 名字交叉检查：一方把某个名字整个删掉了（整棵树里再也没有它），另一个改动新写的行里还在用它。
//!
//! 名字看依赖图（`aigit-graph`）：图知道的文件只算代码里的定义和引用，注释、字符串里碰巧同名的
//! 不算；图说“不知道”的文件照旧按文本切：字母或下划线开头，后面跟字母、数字、下划线，至少 3 个
//! 字符，注释和字符串里的也算（见 `code`）。

use crate::code::{self, Name};
use crate::diff::FileDiff;
use crate::git::Repo;
use crate::state::{Hit, Place};
use crate::{Result, short_id};
use aigit_graph::{Graph, RefKind};
use regex::Regex;
use std::collections::{HashMap, HashSet};
use std::sync::OnceLock;

/// 名字至少几个字符：太短的（`i`、`id`）到处都是，删不干净，算了也没用。
pub const MIN_NAME: usize = 3;

fn ident_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"[A-Za-z_][A-Za-z0-9_]*").expect("ident regex"))
}

/// 一行文本里的名字和它们在这一行里的字节位置。
pub fn names_at(line: &str) -> impl Iterator<Item = (usize, &str)> {
    ident_re()
        .find_iter(line)
        .map(|m| (m.start(), m.as_str()))
        .filter(|(_, n)| n.len() >= MIN_NAME)
}

/// 一行文本里的名字。
pub fn names_in(line: &str) -> impl Iterator<Item = &str> {
    names_at(line).map(|(_, n)| n)
}

/// 一个改动里用到某个名字的记录：第一次出现的位置和所处上下文。
#[derive(Debug, Clone)]
pub struct Use {
    pub place: Place,
    /// `code`、`comment` 或 `string`。
    pub within: &'static str,
    /// 图里的引用种类；按文本切出来的是 `None`。
    pub kind: Option<RefKind>,
}

/// 一处名字出现的优先级：非导入的图引用 > 图导入 > 非文档代码行 > 非文档注释/字符串 > 文档路径。
/// 保证文档、注释或字符串里的早先提及不会遮蔽同一改动（或主干）里真实的代码调用。
pub(crate) fn use_rank(path: &str, within: &str, kind: Option<RefKind>) -> u8 {
    match kind {
        Some(RefKind::Import) => 3,
        Some(_) => 4,
        None if crate::check::is_doc_path(path) => 0,
        None if within == "code" => 2,
        None => 1,
    }
}

/// 一组改动新写的行里用到的名字（引用，不算定义），每个名字留优先级最高的那一处（同级留首次）。
/// `tip` 是改动之后那棵树的图。
pub fn uses(tip: &Graph, files: &[FileDiff]) -> HashMap<String, Use> {
    let mut res: HashMap<String, (u8, Use)> = HashMap::new();
    for f in files {
        for (line, text, names) in code::added_names(tip, f, false) {
            for Name { name, kind, within } in names {
                let rank = use_rank(&f.path, within, kind);
                let replace = res.get(&name).is_none_or(|(old, _)| rank > *old);
                if replace {
                    res.insert(
                        name,
                        (
                            rank,
                            Use {
                                place: Place {
                                    file: f.path.clone(),
                                    line,
                                    text: clip(text),
                                },
                                within,
                                kind,
                            },
                        ),
                    );
                }
            }
        }
    }
    res.into_iter().map(|(k, (_, v))| (k, v)).collect()
}

/// 判断 `line` 里第一次出现的名字 `name` 是在 `code`、`comment` 还是 `string` 里。
pub fn within(line: &str, name: &str) -> &'static str {
    let Some(m) = ident_re().find_iter(line).find(|m| m.as_str() == name) else {
        return "code";
    };
    within_at(line, m.start())
}

/// 判断 `line` 里位于字节偏移 `pos` 处的名字是在 `code`、`comment` 还是 `string` 里。
///
/// 不分语言、不解析语法，只看这一行从开头到 `pos`：
/// - 去掉开头空白后以 `*` 开头（块注释的中间行）算 `comment`。
/// - 在字符串外遇到 `//`、`#`、`--`（后跟空白或行尾）算 `comment`；遇到 `/*` 或 `<!--` 进入块注释，
///   同行遇到 `*/` 或 `-->` 结束，未结束前算 `comment`。
///   唯一例外：`#` 后面紧跟 ASCII 字母、`[`、`!`（如 `#include`、`#define`、`#[...]`、`#!`）不当成注释。
/// - 在字符串外遇到 `"`、`'`、`` ` `` 进入字符串，内部处理 `\` 转义，遇到同种引号结束，未结束前算 `string`。
/// - 其余算 `code`。
///
/// 已知偏差（不为它们加特例）：
/// - 跨行块注释里不以 `*` 开头的行、跨行字符串的续行会判错（只看当前这一行）。
/// - 把 `#` 或 `'` 用于非注释/非字符串的写法（如 Rust 生命周期 `'a`、原始字符串 `r#"..."#`、
///   某些语言里的 `#` 或 `-- `）会判错。
/// - 行首解引用 `*p = ...` 会被当成块注释中间行。
pub fn within_at(line: &str, pos: usize) -> &'static str {
    if line.trim_start().starts_with('*') {
        return "comment";
    }
    enum Mode {
        Code,
        Str(u8),
        Block,
        Html,
    }
    let bytes = line.as_bytes();
    let end = pos.min(bytes.len());
    let mut mode = Mode::Code;
    let mut i = 0;
    while i < end {
        match mode {
            Mode::Code => {
                if bytes[i] == b'/' && bytes.get(i + 1) == Some(&b'/') {
                    return "comment";
                }
                if bytes[i] == b'/' && bytes.get(i + 1) == Some(&b'*') {
                    mode = Mode::Block;
                    i += 2;
                    continue;
                }
                if bytes[i] == b'#' {
                    let keep = matches!(
                        bytes.get(i + 1),
                        Some(b) if b.is_ascii_alphabetic() || *b == b'[' || *b == b'!'
                    );
                    if !keep {
                        return "comment";
                    }
                }
                if bytes[i] == b'-'
                    && bytes.get(i + 1) == Some(&b'-')
                    && bytes.get(i + 2).is_none_or(|b| b.is_ascii_whitespace())
                {
                    return "comment";
                }
                if bytes[i..].starts_with(b"<!--") {
                    mode = Mode::Html;
                    i += 4;
                    continue;
                }
                if matches!(bytes[i], b'"' | b'\'' | b'`') {
                    mode = Mode::Str(bytes[i]);
                }
                i += 1;
            }
            Mode::Str(q) => {
                if bytes[i] == b'\\' {
                    i += 2;
                    continue;
                }
                if bytes[i] == q {
                    mode = Mode::Code;
                }
                i += 1;
            }
            Mode::Block => {
                if bytes[i] == b'*' && bytes.get(i + 1) == Some(&b'/') {
                    mode = Mode::Code;
                    i += 2;
                    continue;
                }
                i += 1;
            }
            Mode::Html => {
                if bytes[i..].starts_with(b"-->") {
                    mode = Mode::Code;
                    i += 3;
                    continue;
                }
                i += 1;
            }
        }
    }
    match mode {
        Mode::Code => "code",
        Mode::Str(_) => "string",
        Mode::Block | Mode::Html => "comment",
    }
}

/// 一组改动删掉的行里有、加的行里没有的名字（定义和引用都算），各记第一次删在哪个文件、哪一行。
/// `base`、`tip` 是改动之前、之后那两棵树的图。
pub fn removed_names(base: &Graph, tip: &Graph, files: &[FileDiff]) -> HashMap<String, Place> {
    let added: HashSet<String> = files
        .iter()
        .flat_map(|f| code::added_names(tip, f, true))
        .flat_map(|(_, _, ns)| ns.into_iter().map(|n| n.name))
        .collect();
    let mut res = HashMap::new();
    for f in files {
        for (line, text, names) in code::removed_names(base, f, true) {
            for n in names.into_iter().filter(|n| !added.contains(&n.name)) {
                res.entry(n.name).or_insert_with(|| Place {
                    file: f.path.clone(),
                    line,
                    text: text.to_string(),
                });
            }
        }
    }
    res
}

/// 一组改动把哪些名字整个删掉了：删掉的行里有、加的行里没有、`tip` 整棵树的代码里也没有。
/// 值是删掉它的那个文件。
pub fn gone(
    repo: &Repo,
    base: &Graph,
    tip: &Graph,
    files: &[FileDiff],
    tip_commit: &str,
) -> Result<HashMap<String, String>> {
    let mut cand: HashMap<String, String> = removed_names(base, tip, files)
        .into_iter()
        .map(|(n, at)| (n, at.file))
        .collect();
    let list: Vec<&str> = cand.keys().map(String::as_str).collect();
    let present = code::present(repo, tip, tip_commit, &list)?;
    cand.retain(|n, _| !present.contains(n));
    Ok(cand)
}

/// 被删的一方。
pub struct Deleter<'a> {
    /// 改动号；主干是 `None`，到命中时再从主干的历史里找是哪次落地。
    pub change: Option<&'a str>,
    /// 主干这一方时，从哪个提交（用的一方开始时的基线）看到哪个提交（主干）。
    pub main_range: Option<(&'a str, &'a str)>,
    pub gone: &'a HashMap<String, String>,
}

/// 用的一方。
pub struct User<'a> {
    pub change: &'a str,
    /// 改动开始时的基线，和它的图。
    pub origin: &'a str,
    pub origin_graph: &'a Graph,
    pub uses: &'a HashMap<String, Use>,
}

/// 对一个用的一方，查所有删的一方，给出命中。
/// 只算改动开始时的基线里原本就有的名字：这个改动自己新起的名字不算“还在用”。
/// 用开始时的基线，不用最新一版的：工作目录跟上主干以后，基线里已经没有被删的名字了。
pub fn check(repo: &Repo, user: &User, deleters: &[Deleter]) -> Result<Vec<Hit>> {
    let mut pairs: Vec<(&Deleter, &str)> = Vec::new();
    for d in deleters {
        for n in user.uses.keys() {
            if d.gone.contains_key(n) {
                pairs.push((d, n));
            }
        }
    }
    if pairs.is_empty() {
        return Ok(vec![]);
    }
    let names: Vec<&str> = pairs.iter().map(|(_, n)| *n).collect();
    let in_base = code::present(repo, user.origin_graph, user.origin, &names)?;
    let mut hits = Vec::new();
    for (d, n) in pairs {
        if !in_base.contains(n) {
            continue;
        }
        let (other, other_landed) = match (d.change, d.main_range) {
            (Some(c), _) => (Some(c.to_string()), false),
            (None, Some((from, to))) => {
                // 是这个改动自己早先落地的版本删的：不算别人的改动。
                match repo.who_on_main_except(from, to, Some(n), None, user.change)? {
                    Some(who) => (who, true),
                    None => continue,
                }
            }
            (None, None) => (None, true),
        };
        let u = &user.uses[n];
        hits.push(Hit {
            kind: "name".into(),
            key: n.to_string(),
            change: user.change.to_string(),
            other,
            other_landed,
            at: u.place.clone(),
            other_at: Place {
                file: d.gone[n].clone(),
                ..Place::default()
            },
            within: Some(u.within.to_string()),
            ..Hit::default()
        });
    }
    Ok(hits)
}

/// 给人看的一句话。
pub fn describe(h: &Hit) -> String {
    if h.deletes {
        let who = match &h.other {
            Some(o) => format!("已经落地的改动 {}", short_id(o)),
            None => "主干".to_string(),
        };
        return format!(
            "这里把 `{}` 整个删掉了（在 {}），{}新写的地方还在用：{}:{}；这样落地主干会坏，跟上主干把那里一起改掉",
            h.key, h.at.file, who, h.other_at.file, h.other_at.line
        );
    }
    let who = match (&h.other, h.other_landed) {
        (Some(o), true) => format!("改动 {} 已经落地", short_id(o)),
        (Some(o), false) => format!("改动 {} 还没落地", short_id(o)),
        (None, _) => "主干上".to_string(),
    };
    format!(
        "{who}，把 `{}` 整个删掉了（在 {}），这里还在用：{}:{}",
        h.key, h.other_at.file, h.at.file, h.at.line
    )
}

/// 一行太长时截短，记录里不放整段。
pub fn clip(text: &str) -> String {
    let t = text.trim();
    if t.chars().count() <= 160 {
        return t.to_string();
    }
    t.chars().take(160).collect::<String>() + "…"
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_skip_short_and_digits() {
        let v: Vec<&str> = names_in("let id = old_helper(x, 42) + Foo2;").collect();
        assert_eq!(v, vec!["let", "old_helper", "Foo2"]);
    }

    #[test]
    fn within_classifies_code_comments_and_strings() {
        assert_eq!(within("    old_helper();", "old_helper"), "code");
        assert_eq!(within("    // call old_helper()", "old_helper"), "comment");
        assert_eq!(within("x(); // old_helper", "old_helper"), "comment");
        assert_eq!(within("# old_helper", "old_helper"), "comment");
        assert_eq!(within("x = 1 # old_helper", "old_helper"), "comment");
        assert_eq!(within("#说明 old_helper", "old_helper"), "comment");

        // `#` 后紧跟 ASCII 字母、`[`、`!` 不当成注释。
        assert_eq!(within("#[derive(old_helper)]", "old_helper"), "code");
        assert_eq!(within("#![allow(old_helper)]", "old_helper"), "code");
        assert_eq!(within("#define FOO old_helper", "old_helper"), "code");
        assert_eq!(within(r#"#include "old_helper.h""#, "old_helper"), "string");

        // `--` 后跟空白才算注释，自减不算。
        assert_eq!(within("-- old_helper", "old_helper"), "comment");
        assert_eq!(within("SELECT 1 --\told_helper", "old_helper"), "comment");
        assert_eq!(within("--old_helper;", "old_helper"), "code");

        // 块注释、HTML 注释及块注释中间行。
        assert_eq!(within("/* old_helper */", "old_helper"), "comment");
        assert_eq!(within("/* note */ old_helper()", "old_helper"), "code");
        assert_eq!(within("<!-- old_helper -->", "old_helper"), "comment");
        assert_eq!(within("<!-- note --> old_helper", "old_helper"), "code");
        assert_eq!(within(" * old_helper", "old_helper"), "comment");
        assert_eq!(within("* old_helper", "old_helper"), "comment");

        // 字符串与转义。
        assert_eq!(within(r#"let s = "old_helper";"#, "old_helper"), "string");
        assert_eq!(
            within(r#"let s = "say \"old_helper\"";"#, "old_helper"),
            "string"
        );
        assert_eq!(
            within(r#"let s = "escaped \\"; old_helper();"#, "old_helper"),
            "code"
        );
        assert_eq!(within("let s = 'old_helper';", "old_helper"), "string");
        assert_eq!(
            within(r"let s = 'it\'s old_helper';", "old_helper"),
            "string"
        );
        assert_eq!(within("let s = `old_helper`;", "old_helper"), "string");

        // 字符串里的注释符号不算注释；注释里的引号不算字符串。
        assert_eq!(
            within(r#"let u = "http://old_helper";"#, "old_helper"),
            "string"
        );
        assert_eq!(
            within(r#"let s = "a // b"; old_helper();"#, "old_helper"),
            "code"
        );
        assert_eq!(
            within(r#"let s = "a # b"; old_helper();"#, "old_helper"),
            "code"
        );
        assert_eq!(within(r#"// "old_helper""#, "old_helper"), "comment");
        assert_eq!(within(r#"/* "old_helper" */"#, "old_helper"), "comment");

        // 只看第一次出现的完整标识符。
        assert_eq!(
            within(r#"let old_helper_v2 = "old_helper";"#, "old_helper"),
            "string"
        );
        assert_eq!(within("old_helper(); // old_helper", "old_helper"), "code");
        assert_eq!(
            within(r#"let s = "old_helper"; old_helper();"#, "old_helper"),
            "string"
        );
    }

    #[test]
    fn uses_classifies_unclipped_long_line() {
        let padding = "x".repeat(180);
        let line = format!("let _ = \"{padding}\"; // old_helper");
        // 按文本切的名字判断位置时看的是整行，不是截短后的。
        let pos = line.find("old_helper").unwrap();
        assert_eq!(within_at(&line, pos), "comment");
        assert!(clip(&line).len() < line.len());
    }
}
