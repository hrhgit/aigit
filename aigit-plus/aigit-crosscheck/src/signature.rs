//! 签名版交叉检查和先扩后收的发现（`docs/plus/crosscheck.md` 的“签名”）。
//!
//! 一方改了某个定义的签名（名字还在、定义那一行变了，`aigit_graph::diff_signatures`），另一方新写的
//! 代码还按旧的用它（图里新写的行上有对它的引用，且它那棵树里这个定义还是旧签名）：
//! - 用的一方在途、改的一方也在途：用的一方记一条附注；改的一方在说话时另加一句警告：还有几个在途
//!   改动在用，先把旧的留着（`widen_notes_for_agent`）。
//! - 改的一方已经落地：用的一方要办（跟上主干按新的改）。
//! - 用的一方已经落地（主干上新写了按旧签名的调用）、改的一方还在途：改的一方要办（`deletes`）。
//!
//! 只看图知道的文件。名字在同一种语言里有不止一个文件定义时不报：不做类型推断，分不出用的是哪个。
//! 导入不算“用”：签名变了，导入照样成立。

use crate::Result;
use crate::aigit::OpenChange;
use crate::code;
use crate::diff::FileDiff;
use crate::git::Repo;
use crate::names::{Use, clip};
use crate::peer::{hit_main_label, hit_peer_label, target_peer_label};
use crate::resolve::{DefInfo, PackageMap, RefInfo, ref_matches_def};
use crate::short_id;
use crate::state::{Hit, Place};
use aigit_graph::{Graph, Lang, RefKind, SignatureChange};
use aigit_plugin_kit::aigit::MERGE_MAIN;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

/// 语言的大类：复用 `aigit_graph::Lang::family`（TS 和 TSX 归为一类）。
fn family(path: &str) -> Option<Lang> {
    Lang::from_path(path).map(Lang::family)
}

/// 在图 `g` 里，`sc` 说的那个定义还是旧签名、能对上这处引用（区分方法与自由函数、crate 路径与可见性），
/// 而且同一语言家族里只有一个可达文件定义了与之相容的这个名字。
fn still_old(pkgs: &PackageMap, g: &Graph, sc: &SignatureChange, usage: &RefInfo<'_>) -> bool {
    let fam = family(&sc.path);
    if fam.is_none() || family(usage.path) != fam {
        return false;
    }
    let sc_def = DefInfo {
        name: &sc.name,
        path: &sc.path,
        kind: sc.kind,
        signature: &sc.old_signature,
        container: sc.container.as_deref(),
    };
    if !ref_matches_def(pkgs, g, &sc_def, usage) {
        return false;
    }
    let defs: Vec<_> = g
        .defs_of(&sc.name)
        .into_iter()
        .filter(|d| {
            family(&d.path) == fam
                && ref_matches_def(
                    pkgs,
                    g,
                    &DefInfo {
                        name: &sc.name,
                        path: &d.path,
                        kind: d.kind,
                        signature: &d.signature,
                        container: d.container.as_deref(),
                    },
                    usage,
                )
        })
        .collect();
    let files: BTreeSet<&str> = defs.iter().map(|d| d.path.as_str()).collect();
    let lang = Lang::from_path(&sc.path);
    files.len() == 1
        && files.contains(sc.path.as_str())
        && defs.iter().any(|d| {
            d.kind == sc.kind
                && d.container == sc.container
                && (d.signature == sc.old_signature
                    || lang.is_some_and(|l| {
                        aigit_graph::same_caller_signature(
                            l,
                            sc.kind,
                            &d.signature,
                            &sc.old_signature,
                        )
                    }))
        })
}

/// 算“用”的引用：图里的引用（不是按文本切的），导入除外。
fn counts(kind: Option<RefKind>) -> bool {
    matches!(kind, Some(k) if k != RefKind::Import)
}

/// 改了签名的一方：在途的改动，或主干（`None`，从用的一方开始时的基线到现在）。
pub struct Changer<'a> {
    pub change: Option<&'a OpenChange>,
    pub sigs: &'a [SignatureChange],
}

/// 用的一方：在途的改动，它新写的行里用到的名字，和它最新一版的图。
pub struct User<'a> {
    pub change: &'a OpenChange,
    pub uses: &'a HashMap<String, Vec<Use>>,
    pub tip: &'a Graph,
}

/// 对一个用的一方，查所有改了签名的一方。
pub fn user_hits(
    repo: &Repo,
    pkgs: &PackageMap,
    main: &str,
    user: &User,
    changers: &[Changer],
) -> Result<Vec<Hit>> {
    let mut hits = Vec::new();
    for ch in changers {
        if ch.change.is_some_and(|c| c.id == user.change.id) {
            continue;
        }
        for sc in ch.sigs {
            let Some(list) = user.uses.get(&sc.name) else {
                continue;
            };
            let Some(u) = list.iter().find(|u| {
                counts(u.kind)
                    && still_old(
                        pkgs,
                        user.tip,
                        sc,
                        &RefInfo {
                            path: &u.place.file,
                            kind: u.kind,
                            form: u.form,
                            qualifier: u.qualifier.as_deref(),
                        },
                    )
            }) else {
                continue;
            };
            let (other, other_commit, other_landed) = match ch.change {
                Some(c) => (Some(c.id.clone()), None, false),
                None => {
                    let me = &user.change.id;
                    let origin = &user.change.origin;
                    // 先按旧签名那一行找是哪次落地改的，找不到再按文件找最近动过它的那次。
                    let Some(mut who) = repo.who_on_main_except(
                        origin,
                        main,
                        Some(&sc.old_signature),
                        Some(&sc.path),
                        me,
                    )?
                    else {
                        // 是这个改动自己早先落地的版本改的：不算别人的改动。
                        continue;
                    };
                    if who.commit.is_none() {
                        let Some(fallback) =
                            repo.who_on_main_except(origin, main, None, Some(&sc.path), me)?
                        else {
                            continue;
                        };
                        who = fallback;
                    }
                    let commit = who.commit.or_else(|| Some(main.to_string()));
                    (who.change, commit, true)
                }
            };
            hits.push(Hit {
                kind: "signature".into(),
                key: sc.name.clone(),
                change: user.change.id.clone(),
                other,
                other_commit,
                other_landed,
                at: u.place.clone(),
                other_at: def_place(sc),
                within: Some("code".into()),
                old_signature: Some(sc.old_signature.clone()),
                new_signature: Some(sc.new_signature.clone()),
                ..Hit::default()
            });
        }
    }
    Ok(hits)
}

fn def_place(sc: &SignatureChange) -> Place {
    Place {
        file: sc.path.clone(),
        line: sc.new_line,
        text: clip(&sc.new_signature),
    }
}

/// 改了签名的一方还在途，主干上从它开始时的基线到现在新写的行还按旧签名在用（主干里这个定义还是旧的）。
/// 这个改动一落地主干就坏，是它要办的事。
#[allow(clippy::too_many_arguments)]
pub fn main_user_hits(
    repo: &Repo,
    pkgs: &PackageMap,
    main: &str,
    main_graph: &Graph,
    change: &OpenChange,
    sigs: &[SignatureChange],
    diff: &[FileDiff],
    main_diff: &[FileDiff],
) -> Result<Vec<Hit>> {
    if sigs.is_empty() {
        return Ok(vec![]);
    }
    let mut by_name: HashMap<&str, Vec<&SignatureChange>> = HashMap::new();
    for s in sigs {
        by_name.entry(s.name.as_str()).or_default().push(s);
    }
    let removed_lines: HashSet<(&str, &str)> = diff
        .iter()
        .flat_map(|f| f.removed.iter().map(|t| (f.path.as_str(), t.as_str())))
        .collect();
    // 每个名字取主干上第一处还在用且与该定义相容的。
    let mut live: BTreeMap<&str, (&SignatureChange, &str, u32, &str)> = BTreeMap::new();
    for f in main_diff {
        for (line, text, names) in code::added_names(main_graph, f, false) {
            if removed_lines.contains(&(f.path.as_str(), text)) {
                continue;
            }
            for n in names.iter().filter(|n| counts(n.kind)) {
                let Some(cands) = by_name.get(n.name.as_str()) else {
                    continue;
                };
                let rinfo = RefInfo {
                    path: &f.path,
                    kind: n.kind,
                    form: n.form,
                    qualifier: n.qualifier.as_deref(),
                };
                if let Some(&sc) = cands
                    .iter()
                    .find(|sc| still_old(pkgs, main_graph, sc, &rinfo))
                {
                    live.entry(&sc.name).or_insert((sc, &f.path, line, text));
                }
            }
        }
    }
    let mut hits = Vec::new();
    for (name, (sc, path, line, text)) in live {
        // 主干上新写这一行的是这个改动自己早先落地的版本：不算。
        let Some(mut who) =
            repo.who_on_main_ident_except(&change.origin, main, name, Some(path), &change.id)?
        else {
            continue;
        };
        if who.commit.is_none()
            && let Some(fallback) =
                repo.who_on_main_except(&change.origin, main, None, Some(path), &change.id)?
        {
            who = fallback;
        }
        let other_commit = who.commit.or_else(|| Some(main.to_string()));
        hits.push(Hit {
            kind: "signature".into(),
            key: name.to_string(),
            change: change.id.clone(),
            other: who.change,
            other_commit,
            other_landed: true,
            at: def_place(sc),
            other_at: Place {
                file: path.to_string(),
                line,
                text: clip(text),
            },
            within: Some("code".into()),
            deletes: true,
            old_signature: Some(sc.old_signature.clone()),
            new_signature: Some(sc.new_signature.clone()),
            ..Hit::default()
        });
    }
    Ok(hits)
}

/// 给人和 agent 看的一句话。
pub fn describe(h: &Hit, all_dirs: &[&str]) -> String {
    let old = h.old_signature.as_deref().unwrap_or("");
    let new = h.new_signature.as_deref().unwrap_or("");
    if h.deletes {
        let who = if h.other_commit.is_some() {
            hit_main_label(h)
        } else if let Some(o) = &h.other {
            format!("已经落地的改动 {}", short_id(o))
        } else {
            "主干".to_string()
        };
        return format!(
            "这里改了 `{}` 的签名（在 {}）：`{old}` → `{new}`，{who}新写的地方还按旧的用：{}:{}；这样落地主干会坏，先把旧的留着，或者跟上主干把那里一起改掉",
            h.key, h.at.file, h.other_at.file, h.other_at.line
        );
    }
    let (who, then) = if h.other_landed {
        let w = if h.other_commit.is_some() {
            hit_main_label(h)
        } else if let Some(o) = &h.other {
            format!("改动 {} 已经落地", short_id(o))
        } else {
            "主干上".to_string()
        };
        (w, "跟上主干按新的改")
    } else {
        let w = if h.other_dir.is_some() {
            format!("{}还没落地", hit_peer_label(h, all_dirs))
        } else if let Some(o) = &h.other {
            format!("改动 {} 还没落地", short_id(o))
        } else {
            "另一个并行工作目录".to_string()
        };
        (w, "它落地后这里会坏")
    };
    format!(
        "{who}，把 `{}` 的签名改了（在 {}）：`{old}` → `{new}`；这里新写的地方还按旧的用：{}:{}，{then}",
        h.key, h.other_at.file, h.at.file, h.at.line
    )
}

/// 给正在干活的 agent 看的一句话（指明对方目录名与改动短号，或主干提交短号）。
pub fn describe_for_agent(h: &Hit, all_dirs: &[&str]) -> String {
    let old = h.old_signature.as_deref().unwrap_or("");
    let new = h.new_signature.as_deref().unwrap_or("");
    if h.deletes {
        return format!(
            "这里改了 `{}` 的签名（在 {}）：`{old}` → `{new}`，{}新写的代码还按旧签名在用：{}:{}；{MERGE_MAIN}",
            h.key,
            h.at.file,
            hit_main_label(h),
            h.other_at.file,
            h.other_at.line
        );
    }
    if h.other_landed {
        format!(
            "{}已经把 `{}` 的签名改了（在 {}）：`{old}` → `{new}`；这里新写的代码还按旧签名在用：{}:{}；{MERGE_MAIN}",
            hit_main_label(h),
            h.key,
            h.other_at.file,
            h.at.file,
            h.at.line
        )
    } else {
        format!(
            "{}正在改 `{}` 的签名（在 {}）：`{old}` → `{new}`；这里新写的代码还按旧签名在用：{}:{}，对方合入主干后这里会编不过",
            hit_peer_label(h, all_dirs),
            h.key,
            h.other_at.file,
            h.at.file,
            h.at.line
        )
    }
}

/// 先扩后收：给改了签名、尚未合入主干的工作目录的提醒，按改签名的文件分组，同时返回涉及的对方目录标签列表。
pub fn widen_notes_for_agent(
    hits: &[Hit],
    change: &str,
    all_dirs: &[&str],
) -> BTreeMap<String, Vec<(Vec<String>, String)>> {
    let mut by_name: BTreeMap<&str, (BTreeMap<String, String>, &Hit)> = BTreeMap::new();
    for h in hits {
        if h.active
            && h.kind == "signature"
            && !h.deletes
            && !h.other_landed
            && h.other.as_deref() == Some(change)
        {
            let label = target_peer_label(h, all_dirs);
            let place = format!("{}:{}", h.at.file, h.at.line);
            by_name
                .entry(&h.key)
                .or_insert_with(|| (BTreeMap::new(), h))
                .0
                .entry(label)
                .or_insert(place);
        }
    }
    let mut by_file: BTreeMap<String, Vec<(Vec<String>, String)>> = BTreeMap::new();
    for (name, (users, h)) in by_name {
        let labels: Vec<String> = users.keys().cloned().collect();
        let details: Vec<String> = users
            .into_iter()
            .map(|(label, place)| format!("{label}，{place}"))
            .collect();
        let line = format!(
            "这里改了 `{name}` 的签名（在 {}）：`{}` → `{}`，还有 {} 个并行工作目录按旧签名在用（{}）。先把旧的留着（新签名换个名字，或留一个按旧签名转调的），等对方改完再收",
            h.other_at.file,
            h.old_signature.as_deref().unwrap_or(""),
            h.new_signature.as_deref().unwrap_or(""),
            labels.len(),
            details.join("、"),
        );
        by_file
            .entry(h.other_at.file.clone())
            .or_default()
            .push((labels, line));
    }
    by_file
}
