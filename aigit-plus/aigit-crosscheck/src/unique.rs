//! 唯一编号：仓库在配置里写明哪些东西必须唯一，查主干和所有还开着的改动里有没有重号。
//!
//! 一条规则三项（`<规则>` 自己起名）：
//!
//! - `aigit-crosscheck.unique.<规则>.paths`：路径通配（git 的 glob 写法，可以写多个）。
//! - `aigit-crosscheck.unique.<规则>.pattern`：正则。有第一个括号就取括号里的，没有就取整个匹配。
//! - `aigit-crosscheck.unique.<规则>.in`：`line`（默认，对文件里的每一行）或 `path`（对文件路径）。

use crate::diff::FileDiff;
use crate::git::Repo;
use crate::names::clip;
use crate::peer::{hit_main_label, hit_peer_label};
use crate::state::{Hit, Place};
use crate::{Result, short_id};
use aigit_plugin_kit::aigit::MERGE_MAIN;
use aigit_plugin_kit::settings::{Kind, Scope, Setting};
use regex::Regex;
use std::collections::{BTreeMap, HashMap, HashSet};

/// 一条规则。
#[derive(Debug, Clone)]
pub struct Rule {
    pub name: String,
    /// 给 git 的路径：每个通配前面加 `:(glob)`。
    pub specs: Vec<String>,
    pub re: Regex,
    pub by_path: bool,
}

/// 编号 → 出现的地方。
pub type Keys = HashMap<String, Vec<Place>>;

/// 配置里一条规则的原样：paths、pattern、in。
type RawRule = (Vec<String>, Option<String>, Option<String>);

/// 一个改动里加了、删了哪些编号。
#[derive(Debug, Default)]
pub struct ChangeKeys {
    pub added: Keys,
    pub removed: HashMap<String, usize>,
}

impl ChangeKeys {
    /// 这个改动净加了几个这个编号。
    pub fn net(&self, key: &str) -> isize {
        let a = self.added.get(key).map_or(0, Vec::len) as isize;
        a - *self.removed.get(key).unwrap_or(&0) as isize
    }
}

/// 可以设置的项：编号规则和提醒开关。
pub fn settings() -> Vec<Setting> {
    let of = |kind, key, title| Setting::new(Scope::Repo, kind, key, "交叉检查", title);
    vec![
        Setting::enabled("crosscheck", true, "提前发现不碰同一个文件的冲突"),
        of(Kind::Switch, "aigit-crosscheck.tell", "会撞时提醒 agent").default("true"),
        of(
            Kind::List,
            "aigit-crosscheck.unique.*.paths",
            "编号规则看哪些文件",
        ),
        of(
            Kind::Text,
            "aigit-crosscheck.unique.*.pattern",
            "编号怎么认（正则）",
        ),
        of(
            Kind::Choice,
            "aigit-crosscheck.unique.*.in",
            "编号在行里还是路径里",
        )
        .choices(&["line", "path"])
        .default("line"),
    ]
}

/// 读配置里的规则。写错的规则不用，原因放进第二个返回值，`status` 里看得到。
pub fn load_rules(repo: &Repo) -> Result<(Vec<Rule>, Vec<String>)> {
    let pairs = repo.config_regexp(r"^aigit-crosscheck\.unique\.")?;
    Ok(parse_rules(&pairs))
}

/// 分析只解析取样时的配置。复核时比较原始键值即可，无需再次编译正则。
pub(crate) fn parse_rules(config: &[(String, String)]) -> (Vec<Rule>, Vec<String>) {
    let mut raw: BTreeMap<String, RawRule> = BTreeMap::new();
    for (k, v) in config {
        let Some(rest) = k.strip_prefix("aigit-crosscheck.unique.") else {
            continue;
        };
        let Some((name, field)) = rest.rsplit_once('.') else {
            continue;
        };
        let e = raw.entry(name.to_string()).or_default();
        match field {
            "paths" => e.0.push(v.clone()),
            "pattern" => e.1 = Some(v.clone()),
            "in" => e.2 = Some(v.clone()),
            _ => {}
        }
    }
    let mut rules = Vec::new();
    let mut problems = Vec::new();
    for (name, (paths, pattern, inn)) in raw {
        if paths.is_empty() {
            problems.push(format!("规则 {name} 没有写 paths，不用"));
            continue;
        }
        let Some(pattern) = pattern else {
            problems.push(format!("规则 {name} 没有写 pattern，不用"));
            continue;
        };
        let re = match Regex::new(&pattern) {
            Ok(r) => r,
            Err(e) => {
                problems.push(format!("规则 {name} 的 pattern 写错了，不用：{e}"));
                continue;
            }
        };
        let by_path = match inn.as_deref() {
            None | Some("line") => false,
            Some("path") => true,
            Some(o) => {
                problems.push(format!(
                    "规则 {name} 的 in 只能是 line 或 path，不是 {o}，不用"
                ));
                continue;
            }
        };
        rules.push(Rule {
            name,
            specs: paths.iter().map(|p| format!(":(glob){p}")).collect(),
            re,
            by_path,
        });
    }
    (rules, problems)
}

impl Rule {
    /// 一段文本里的编号。
    pub fn keys_in<'t>(&self, text: &'t str) -> Vec<&'t str> {
        self.re
            .captures_iter(text)
            .filter_map(|c| c.get(1).or_else(|| c.get(0)))
            .map(|m| m.as_str())
            .filter(|s| !s.is_empty())
            .collect()
    }

    fn add_path(&self, keys: &mut Keys, path: &str) {
        for k in self.keys_in(path) {
            keys.entry(k.to_string()).or_default().push(Place {
                file: path.to_string(),
                line: 0,
                text: path.to_string(),
            });
        }
    }

    fn add_line(&self, keys: &mut Keys, path: &str, line: u32, text: &str) {
        for k in self.keys_in(text) {
            keys.entry(k.to_string()).or_default().push(Place {
                file: path.to_string(),
                line,
                text: clip(text),
            });
        }
    }
}

/// 一个提交整棵树里的编号。
pub fn keys_in_tree(repo: &Repo, commit: &str, rule: &Rule) -> Result<Keys> {
    let files = repo.ls_files(commit, &rule.specs)?;
    let mut keys = Keys::new();
    if rule.by_path {
        for p in &files {
            rule.add_path(&mut keys, p);
        }
        return Ok(keys);
    }
    for (p, body) in repo.read_files(commit, &files)? {
        for (i, line) in body.lines().enumerate() {
            rule.add_line(&mut keys, &p, i as u32 + 1, line);
        }
    }
    Ok(keys)
}

/// 一个改动（`base..tip`）加了、删了哪些编号。
pub fn keys_in_change(
    repo: &Repo,
    files: &[FileDiff],
    base: &str,
    tip: &str,
    rule: &Rule,
) -> Result<ChangeKeys> {
    if files.is_empty() {
        return Ok(ChangeKeys::default());
    }
    let covered: HashSet<String> = repo
        .changed_files(base, tip, &rule.specs)?
        .into_iter()
        .collect();
    let mut ck = ChangeKeys::default();
    for f in files.iter().filter(|f| covered.contains(&f.path)) {
        if rule.by_path {
            if f.added_file {
                rule.add_path(&mut ck.added, &f.path);
            }
            if f.deleted_file {
                for k in rule.keys_in(&f.path) {
                    *ck.removed.entry(k.to_string()).or_default() += 1;
                }
            }
            continue;
        }
        for (line, text) in &f.added {
            rule.add_line(&mut ck.added, &f.path, *line, text);
        }
        for text in &f.removed {
            for k in rule.keys_in(text) {
                *ck.removed.entry(k.to_string()).or_default() += 1;
            }
        }
    }
    Ok(ck)
}

/// 一个还开着的改动在这条规则下的情况。
pub struct Side<'a> {
    pub change: &'a str,
    /// 改动开始时的基线：从这里往后在主干上找是哪次落地先加的。
    pub origin: &'a str,
    /// 最新一版什么时候记下的：比先后用。
    pub created: i64,
    pub keys: ChangeKeys,
}

/// 查一条规则：每个改动净加的编号，和主干重了、或和另一个改动净加的重了。
/// 记在后加的一方：和主干比是改动这一方；两个改动之间是最新一版记得晚的一方。
///
/// 一个改动和它自己落地到主干上的不算重号；按路径查时同一个文件（同一路径）不算重号。
pub fn check(
    repo: &Repo,
    rule: &Rule,
    main: &str,
    main_keys: &Keys,
    sides: &[Side],
) -> Result<Vec<Hit>> {
    let mut hits = Vec::new();
    for s in sides {
        for (k, places) in &s.keys.added {
            let net = s.keys.net(k);
            if net <= 0 {
                continue;
            }
            let mk = main_keys.get(k).map_or(&[][..], Vec::as_slice);
            if let Some(m) = main_collision(repo, rule, main, s, k, places, mk)? {
                hits.push(hit(
                    rule,
                    k,
                    s.change,
                    m.other,
                    Some(m.commit),
                    true,
                    m.at,
                    m.other_at,
                ));
            }
            for o in sides {
                if o.change == s.change || o.keys.net(k) <= 0 {
                    continue;
                }
                if (o.created, o.change) > (s.created, s.change) {
                    continue;
                }
                let Some((at, op)) = pair_places(rule.by_path, places, &o.keys.added[k]) else {
                    continue;
                };
                hits.push(hit(
                    rule,
                    k,
                    s.change,
                    Some(o.change.into()),
                    None,
                    false,
                    at,
                    op,
                ));
            }
        }
    }
    Ok(hits)
}

/// 从两边出现这个编号的位置里挑一对：按路径查时排除同一路径（同一个文件不算重号）。
fn pair_places<'a>(
    by_path: bool,
    mine: &'a [Place],
    theirs: &'a [Place],
) -> Option<(&'a Place, &'a Place)> {
    if !by_path {
        return Some((mine.first()?, theirs.first()?));
    }
    for m in theirs {
        if let Some(p) = mine.iter().find(|p| p.file != m.file) {
            return Some((p, m));
        }
    }
    None
}

struct MainCollision<'a> {
    at: &'a Place,
    other: Option<String>,
    commit: String,
    other_at: &'a Place,
}

/// 改动 `s` 净加（`net > 0`）的编号 `k` 是否和主干上的 `mk` 真正重号。
/// 排除同一路径（按路径查时）和 `s` 自己落地到主干上的条目。
fn main_collision<'a>(
    repo: &Repo,
    rule: &Rule,
    main: &str,
    s: &Side,
    k: &str,
    places: &'a [Place],
    mk: &'a [Place],
) -> Result<Option<MainCollision<'a>>> {
    if mk.is_empty() || places.is_empty() {
        return Ok(None);
    }
    if rule.by_path {
        for m in mk {
            let Some(at) = places.iter().find(|p| p.file != m.file) else {
                continue;
            };
            let found = repo.who_added_on_main(s.origin, main, &m.file)?;
            let other = found.as_ref().and_then(|w| w.1.clone());
            if other.as_deref() == Some(s.change) {
                continue;
            }
            let commit = found.map_or_else(|| main.to_string(), |(c, _)| c);
            return Ok(Some(MainCollision {
                at,
                other,
                commit,
                other_at: m,
            }));
        }
        return Ok(None);
    }
    for m in mk {
        let Some(who) =
            repo.who_on_main_except(s.origin, main, Some(k), Some(&m.file), s.change)?
        else {
            continue;
        };
        let commit = who.commit.unwrap_or_else(|| main.to_string());
        return Ok(Some(MainCollision {
            at: &places[0],
            other: who.change,
            commit,
            other_at: m,
        }));
    }
    Ok(None)
}

#[allow(clippy::too_many_arguments)]
fn hit(
    rule: &Rule,
    key: &str,
    change: &str,
    other: Option<String>,
    other_commit: Option<String>,
    other_landed: bool,
    at: &Place,
    other_at: &Place,
) -> Hit {
    Hit {
        kind: "unique".into(),
        rule: Some(rule.name.clone()),
        key: key.to_string(),
        change: change.to_string(),
        other,
        other_commit,
        other_landed,
        at: at.clone(),
        other_at: other_at.clone(),
        ..Hit::default()
    }
}

/// 给人看的一句话。
pub fn describe(h: &Hit, all_dirs: &[&str]) -> String {
    let who = if h.other_landed {
        if h.other_commit.is_some() {
            hit_main_label(h)
        } else if let Some(o) = &h.other {
            format!("已经落地的改动 {}", short_id(o))
        } else {
            "主干".to_string()
        }
    } else if h.other_dir.is_some() {
        hit_peer_label(h, all_dirs)
    } else if let Some(o) = &h.other {
        format!("还没落地的改动 {}", short_id(o))
    } else {
        "另一个并行工作目录".to_string()
    };
    let at = |p: &Place| {
        if p.line == 0 {
            p.file.clone()
        } else {
            format!("{}:{}", p.file, p.line)
        }
    };
    format!(
        "编号 `{}`（规则 {}）和{}重了：这里 {}，那边 {}",
        h.key,
        h.rule.as_deref().unwrap_or(""),
        who,
        at(&h.at),
        at(&h.other_at)
    )
}

/// 给正在干活的 agent 看的一句话（指明对方目录名与改动短号，或主干提交短号）。
pub fn describe_for_agent(h: &Hit, all_dirs: &[&str]) -> String {
    let at = |p: &Place| {
        if p.line == 0 {
            p.file.clone()
        } else {
            format!("{}:{}", p.file, p.line)
        }
    };
    let rule = h.rule.as_deref().unwrap_or("");
    if h.other_landed {
        format!(
            "编号 `{}`（规则 {rule}）和{}重了：这里 {}，那边 {}；{MERGE_MAIN}",
            h.key,
            hit_main_label(h),
            at(&h.at),
            at(&h.other_at)
        )
    } else {
        format!(
            "编号 `{}`（规则 {rule}）和{}重了：这里 {}，那边 {}；若对方先合入主干，这里需要换号",
            h.key,
            hit_peer_label(h, all_dirs),
            at(&h.at),
            at(&h.other_at)
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn group_or_whole_match() {
        let r = Rule {
            name: "m".into(),
            specs: vec![],
            re: Regex::new(r"^migrations/(\d+)_").unwrap(),
            by_path: true,
        };
        assert_eq!(r.keys_in("migrations/0007_add.sql"), vec!["0007"]);
        let r = Rule {
            re: Regex::new(r"E\d{3}").unwrap(),
            ..r
        };
        assert_eq!(r.keys_in("E100, E200"), vec!["E100", "E200"]);
    }
}
