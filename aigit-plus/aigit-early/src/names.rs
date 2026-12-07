//! 名字交叉检查：一方把某个名字整个删掉了（整棵树里再也没有它），另一个改动新写的行里还在用它。
//!
//! 名字就是文本里的标识符：字母或下划线开头，后面跟字母、数字、下划线，至少 3 个字符。
//! 不分语言，注释和字符串里的也算。

use crate::diff::FileDiff;
use crate::git::Repo;
use crate::state::{Hit, Place};
use crate::{Result, short_id};
use regex::Regex;
use std::collections::{HashMap, HashSet};
use std::sync::OnceLock;

/// 名字至少几个字符：太短的（`i`、`id`）到处都是，删不干净，算了也没用。
pub const MIN_NAME: usize = 3;

fn ident_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"[A-Za-z_][A-Za-z0-9_]*").expect("ident regex"))
}

/// 一行文本里的名字。
pub fn names_in(line: &str) -> impl Iterator<Item = &str> {
    ident_re()
        .find_iter(line)
        .map(|m| m.as_str())
        .filter(|n| n.len() >= MIN_NAME)
}

/// 一组改动新写的行里用到的名字，每个名字记第一次出现的地方。
pub fn uses(files: &[FileDiff]) -> HashMap<String, Place> {
    let mut res = HashMap::new();
    for f in files {
        for (line, text) in &f.added {
            for n in names_in(text) {
                res.entry(n.to_string()).or_insert_with(|| Place {
                    file: f.path.clone(),
                    line: *line,
                    text: clip(text),
                });
            }
        }
    }
    res
}

/// 一组改动把哪些名字整个删掉了：删掉的行里有、加的行里没有、`tip` 整棵树里也没有。
/// 值是删掉它的那个文件。
pub fn gone(repo: &Repo, files: &[FileDiff], tip: &str) -> Result<HashMap<String, String>> {
    let mut added = HashSet::new();
    for f in files {
        for (_, t) in &f.added {
            added.extend(names_in(t));
        }
    }
    let mut cand: HashMap<String, String> = HashMap::new();
    for f in files {
        for t in &f.removed {
            for n in names_in(t) {
                if !added.contains(n) {
                    cand.entry(n.to_string()).or_insert_with(|| f.path.clone());
                }
            }
        }
    }
    let list: Vec<&str> = cand.keys().map(String::as_str).collect();
    let present = repo.names_present(tip, &list)?;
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
    /// 改动开始时的基线。
    pub origin: &'a str,
    pub uses: &'a HashMap<String, Place>,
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
    let in_base = repo.names_present(user.origin, &names)?;
    let mut hits = Vec::new();
    for (d, n) in pairs {
        if !in_base.contains(n) {
            continue;
        }
        let (other, other_landed) = match (d.change, d.main_range) {
            (Some(c), _) => (Some(c.to_string()), false),
            (None, Some((from, to))) => {
                let who = repo.who_on_main(from, to, Some(n), None)?;
                (who.and_then(|(_, c)| c), true)
            }
            (None, None) => (None, true),
        };
        hits.push(Hit {
            kind: "name".into(),
            rule: None,
            key: n.to_string(),
            change: user.change.to_string(),
            other,
            other_landed,
            at: user.uses[n].clone(),
            other_at: Place {
                file: d.gone[n].clone(),
                line: 0,
                text: String::new(),
            },
            first_seen: 0,
            last_seen: 0,
            active: true,
        });
    }
    Ok(hits)
}

/// 给人看的一句话。
pub fn describe(h: &Hit) -> String {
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
}
