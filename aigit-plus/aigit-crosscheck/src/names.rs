//! 名字交叉检查：一方把某个名字整个删掉了（整棵树里再也没有它），另一个改动新写的行里还在用它。
//!
//! 名字看依赖图（`aigit-graph`）：图知道的文件只算代码里的定义和引用，注释、字符串里碰巧同名的
//! 不算；图说“不知道”的文件照旧按文本切：字母或下划线开头，后面跟字母、数字、下划线，至少 3 个
//! 字符，注释和字符串里的也算（见 `code`）。

use crate::code::{self, Name};
use crate::diff::FileDiff;
use crate::git::Repo;
use crate::peer::{hit_main_label, hit_peer_label};
use crate::resolve::{DefInfo, LangKey, PackageMap, RefInfo, lang_key, ref_matches_def};
use crate::state::{Hit, Place};
use crate::{Result, short_id};
use aigit_graph::{DefKind, Graph, RefForm, RefKind};
use aigit_plugin_kit::aigit::MERGE_MAIN;
use regex::Regex;
use std::collections::{HashMap, HashSet};
use std::sync::OnceLock;

pub(crate) use crate::presence::is_still_present;
pub use crate::within::{within, within_at};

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

/// 一个改动里用到某个名字的记录：位置、所处上下文与图引用形态/限定路径。
#[derive(Debug, Clone)]
pub struct Use {
    pub place: Place,
    /// `code`、`comment` 或 `string`。
    pub within: &'static str,
    /// 图里的引用种类；按文本切出来的是 `None`。
    pub kind: Option<RefKind>,
    /// 调用形态（方法、自由函数、关联调用等）。
    pub form: Option<RefForm>,
    /// 源码里直接可见的限定路径前缀。
    pub qualifier: Option<String>,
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

/// 一组改动新写的行里用到的名字，按 `(语言分组, form, qualifier)` 分别保留优先级最高的一处，
/// 防止同一改动里不同语言或不同调用形态互相遮蔽。
pub fn uses_all(tip: &Graph, files: &[FileDiff]) -> HashMap<String, Vec<Use>> {
    type VariantKey = (LangKey, Option<RefForm>, Option<String>);
    let mut by_name: HashMap<String, Vec<(VariantKey, u8, Use)>> = HashMap::new();
    for f in files {
        let lang = lang_key(&f.path);
        for (line, text, names) in code::added_names(tip, f, false) {
            for Name {
                name,
                kind,
                form,
                qualifier,
                within,
            } in names
            {
                let rank = use_rank(&f.path, within, kind);
                let vkey = (lang.clone(), form, qualifier.clone());
                let entry = by_name.entry(name).or_default();
                let candidate = Use {
                    place: Place {
                        file: f.path.clone(),
                        line,
                        text: clip(text),
                    },
                    within,
                    kind,
                    form,
                    qualifier,
                };
                if let Some((_, old_rank, old_use)) = entry.iter_mut().find(|(k, _, _)| *k == vkey)
                {
                    if rank > *old_rank {
                        *old_rank = rank;
                        *old_use = candidate;
                    }
                } else {
                    entry.push((vkey, rank, candidate));
                }
            }
        }
    }
    by_name
        .into_iter()
        .map(|(name, mut items)| {
            items.sort_by_key(|a| std::cmp::Reverse(a.1));
            (name, items.into_iter().map(|(_, _, u)| u).collect())
        })
        .collect()
}

/// 一组改动新写的行里用到的名字（引用，不算定义），每个名字留优先级最高的那一处（同级留首次）。
/// `tip` 是改动之后那棵树的图。
pub fn uses(tip: &Graph, files: &[FileDiff]) -> HashMap<String, Use> {
    uses_all(tip, files)
        .into_iter()
        .filter_map(|(k, mut v)| (!v.is_empty()).then(|| (k, v.remove(0))))
        .collect()
}

/// 被删名字在改前图里的定义快照（用于区分方法与自由函数、跨 crate 与可见性）。
#[derive(Debug, Clone)]
pub struct DeletedDef {
    pub path: String,
    pub kind: DefKind,
    pub signature: String,
    pub container: Option<String>,
}

/// 被删名字的来源范围：图已解析的文件必须对应被删定义，图不知道的文件按同语言文本比对。
#[derive(Debug, Clone)]
pub enum DeletedScope {
    GraphDefs(Vec<DeletedDef>),
    TextOnly,
}

/// 一组改动按语言分组删掉的一个名字。
#[derive(Debug, Clone)]
pub struct RemovedName {
    pub lang: LangKey,
    pub file: String,
    pub text: String,
    pub scope: DeletedScope,
}

/// 一组改动删掉的行里有、且真正被移除的名字（图知道的文件须删掉定义，图不知道的文件按同语言文本比对）。
/// `base`、`tip` 是改动之前、之后那两棵树的图。
pub fn removed_names(
    base: &Graph,
    tip: &Graph,
    files: &[FileDiff],
) -> HashMap<(LangKey, String), RemovedName> {
    let added: HashSet<(LangKey, String)> = files
        .iter()
        .flat_map(|f| {
            let lang = lang_key(&f.path);
            code::added_names(tip, f, true)
                .into_iter()
                .flat_map(|(_, _, ns)| ns.into_iter())
                .map(move |n| (lang.clone(), n.name))
        })
        .collect();
    let mut raw: HashMap<(LangKey, String), (Place, bool)> = HashMap::new();
    let mut touched_by_lang: HashMap<LangKey, HashSet<&str>> = HashMap::new();
    for f in files {
        let lang = lang_key(&f.path);
        let is_unknown = code::known(base, &f.path).is_none();
        touched_by_lang
            .entry(lang.clone())
            .or_default()
            .insert(f.path.as_str());
        for (line, text, names) in code::removed_names(base, f, true) {
            for n in names {
                let key = (lang.clone(), n.name);
                let entry = raw.entry(key).or_insert_with(|| {
                    (
                        Place {
                            file: f.path.clone(),
                            line,
                            text: text.to_string(),
                        },
                        false,
                    )
                });
                entry.1 |= is_unknown;
            }
        }
    }
    let mut res = HashMap::new();
    for ((lang, name), (at, had_unknown)) in raw {
        let touched = &touched_by_lang[&lang];
        let defs = deleted_defs_in(base, tip, touched, &lang, &name);
        let (file, scope) = if !defs.is_empty() {
            let file = if defs.iter().any(|d| d.path == at.file) {
                at.file
            } else {
                defs[0].path.clone()
            };
            (file, DeletedScope::GraphDefs(defs))
        } else if had_unknown && !added.contains(&(lang.clone(), name.clone())) {
            (at.file, DeletedScope::TextOnly)
        } else {
            continue;
        };
        res.insert(
            (lang.clone(), name),
            RemovedName {
                lang,
                file,
                text: at.text,
                scope,
            },
        );
    }
    res
}

/// 从 `base` 图中提取 `touched` 同语言文件集合里、在 `tip` 对应位置不再存在的定义。
pub(crate) fn deleted_defs_in(
    base: &Graph,
    tip: &Graph,
    touched: &HashSet<&str>,
    lang: &LangKey,
    name: &str,
) -> Vec<DeletedDef> {
    let live = tip.defs_of(name);
    base.defs_of(name)
        .into_iter()
        .filter(|d| {
            touched.contains(d.path.as_str())
                && lang_key(&d.path) == *lang
                && !live
                    .iter()
                    .any(|t| t.path == d.path && t.kind == d.kind && t.container == d.container)
        })
        .map(|d| DeletedDef {
            path: d.path,
            kind: d.kind,
            signature: d.signature,
            container: d.container,
        })
        .collect()
}

/// 判断一处引用是否能对上被删名字（必须同语言；图定义还须通过调用形态、可见性与限定路径校验）。
pub(crate) fn matches_removed(
    pkgs: &PackageMap,
    graph: &Graph,
    name: &str,
    removed: &RemovedName,
    usage: &RefInfo<'_>,
) -> bool {
    if lang_key(usage.path) != removed.lang {
        return false;
    }
    match &removed.scope {
        DeletedScope::TextOnly => true,
        DeletedScope::GraphDefs(defs) => defs.iter().any(|d| {
            let info = DefInfo {
                name,
                path: &d.path,
                kind: d.kind,
                signature: &d.signature,
                container: d.container.as_deref(),
            };
            ref_matches_def(pkgs, graph, &info, usage)
        }),
    }
}

/// 被删的一方。
pub struct Deleter<'a> {
    /// 改动号；主干是 `None`，到命中时再从主干的历史里找是哪次落地。
    pub change: Option<&'a str>,
    /// 主干这一方时，从哪个提交（用的一方开始时的基线）看到哪个提交（主干）。
    pub main_range: Option<(&'a str, &'a str)>,
    pub base_graph: &'a Graph,
    pub tip_graph: &'a Graph,
    pub tip_commit: &'a str,
    pub removed: &'a HashMap<(LangKey, String), RemovedName>,
}

/// 用的一方。
pub struct User<'a> {
    pub change: &'a str,
    /// 改动开始时的基线，和它的图。
    pub origin: &'a str,
    pub origin_graph: &'a Graph,
    pub uses: &'a HashMap<String, Vec<Use>>,
}

/// 对一个用的一方，查所有删的一方，给出命中。
/// 只算改动开始时的基线里同语言原本就有的名字：这个改动自己新起的名字不算“还在用”。
/// 用开始时的基线，不用最新一版的：工作目录跟上主干以后，基线里已经没有被删的名字了。
pub fn check(
    repo: &Repo,
    pkgs: &PackageMap,
    user: &User,
    deleters: &[Deleter],
) -> Result<Vec<Hit>> {
    let mut pairs: Vec<(&Deleter, &str, &Use, &RemovedName)> = Vec::new();
    for d in deleters {
        for (n, list) in user.uses {
            let mut matched_use = None;
            for u in list {
                let lang = lang_key(&u.place.file);
                let Some(rem) = d.removed.get(&(lang, n.clone())) else {
                    continue;
                };
                let rinfo = RefInfo {
                    path: &u.place.file,
                    kind: u.kind,
                    form: u.form,
                    qualifier: u.qualifier.as_deref(),
                };
                if !matches_removed(pkgs, d.base_graph, n, rem, &rinfo) {
                    continue;
                }
                if !is_still_present(
                    repo,
                    pkgs,
                    d.base_graph,
                    d.tip_graph,
                    d.tip_commit,
                    rem,
                    n,
                    &rinfo,
                    None,
                )? {
                    matched_use = Some((u, rem));
                    break;
                }
            }
            if let Some((u, rem)) = matched_use {
                pairs.push((d, n, u, rem));
            }
        }
    }
    if pairs.is_empty() {
        return Ok(vec![]);
    }
    let queries: Vec<(LangKey, &str)> = pairs
        .iter()
        .map(|(_, n, _, rem)| (rem.lang.clone(), *n))
        .collect();
    let in_base = code::present_in_lang(repo, user.origin_graph, user.origin, &queries)?;
    let mut hits = Vec::new();
    for (d, n, u, rem) in pairs {
        if !in_base.contains(&(rem.lang.clone(), n.to_string())) {
            continue;
        }
        let (other, other_commit, other_landed) = match (d.change, d.main_range) {
            (Some(c), _) => (Some(c.to_string()), None, false),
            (None, Some((from, to))) => {
                // 是这个改动自己早先落地的版本删的：不算别人的改动。
                let Some(mut who) =
                    repo.who_on_main_ident_except(from, to, n, None, user.change)?
                else {
                    continue;
                };
                if who.commit.is_none()
                    && let Some(fallback) =
                        repo.who_on_main_except(from, to, None, Some(&rem.file), user.change)?
                {
                    who = fallback;
                }
                let commit = who.commit.or_else(|| Some(to.to_string()));
                (who.change, commit, true)
            }
            (None, None) => (None, Some(d.tip_commit.to_string()), true),
        };
        hits.push(Hit {
            kind: "name".into(),
            key: n.to_string(),
            change: user.change.to_string(),
            other,
            other_commit,
            other_landed,
            at: u.place.clone(),
            other_at: Place {
                file: rem.file.clone(),
                ..Place::default()
            },
            within: Some(u.within.to_string()),
            ..Hit::default()
        });
    }
    Ok(hits)
}

/// 给人看的一句话。
pub fn describe(h: &Hit, all_dirs: &[&str]) -> String {
    if h.deletes {
        let who = if h.other_commit.is_some() {
            hit_main_label(h)
        } else if let Some(o) = &h.other {
            format!("已经落地的改动 {}", short_id(o))
        } else {
            "主干".to_string()
        };
        return format!(
            "这里把 `{}` 整个删掉了（在 {}），{}新写的地方还在用：{}:{}；这样落地主干会坏，跟上主干把那里一起改掉",
            h.key, h.at.file, who, h.other_at.file, h.other_at.line
        );
    }
    let who = if h.other_landed {
        if h.other_commit.is_some() {
            hit_main_label(h)
        } else if let Some(o) = &h.other {
            format!("改动 {} 已经落地", short_id(o))
        } else {
            "主干上".to_string()
        }
    } else if h.other_dir.is_some() {
        format!("{}还没落地", hit_peer_label(h, all_dirs))
    } else if let Some(o) = &h.other {
        format!("改动 {} 还没落地", short_id(o))
    } else {
        "另一个并行工作目录".to_string()
    };
    format!(
        "{who}，把 `{}` 整个删掉了（在 {}），这里还在用：{}:{}",
        h.key, h.other_at.file, h.at.file, h.at.line
    )
}

/// 给正在干活的 agent 看的一句话（指明对方目录名与改动短号，或主干提交短号）。
pub fn describe_for_agent(h: &Hit, all_dirs: &[&str]) -> String {
    if h.deletes {
        return format!(
            "这里把 `{}` 整个删掉了（在 {}），但{}新写的代码还在用：{}:{}；{MERGE_MAIN}",
            h.key,
            h.at.file,
            hit_main_label(h),
            h.other_at.file,
            h.other_at.line
        );
    }
    if h.other_landed {
        format!(
            "{}已经把 `{}` 整个删掉了（在 {}），这里还在用：{}:{}；{MERGE_MAIN}",
            hit_main_label(h),
            h.key,
            h.other_at.file,
            h.at.file,
            h.at.line
        )
    } else {
        format!(
            "{}正在把 `{}` 整个删掉（在 {}），这里还在用：{}:{}；若对方先合入主干，这里会编不过",
            hit_peer_label(h, all_dirs),
            h.key,
            h.other_at.file,
            h.at.file,
            h.at.line
        )
    }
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
#[path = "names_tests.rs"]
mod tests;
